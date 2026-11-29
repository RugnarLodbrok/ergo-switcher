use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Deserializer, de};
use toml_edit::{ArrayOfTables, DocumentMut, InlineTable, Item, Table, TableLike, Value};

use crate::hotkeys::{Hotkey, HotkeyField, Hotkeys, Modifiers};

const CONFIG_DIRECTORY: &str = "ergo-switcher";
const CONFIG_FILE: &str = "config.toml";
pub(crate) const DICT_SOURCES_FILE: &str = "dict-sources.toml";
pub(crate) const DEFAULT_CONFIG: &str = include_str!("config/defaults.toml");
pub(crate) const DEFAULT_DICT_SOURCES: &str = include_str!("config/dict-sources.defaults.toml");
const GENERAL_SECTION: &str = "general";
const LOG_LEVEL_KEY: &str = "log_level";
const HOTKEYS_SECTION: &str = "hotkeys";
const HEURISTICS_SECTION: &str = "heuristics";
const THRESHOLD_KEY: &str = "threshold";
const DEFAULT_DICTIONARY_THRESHOLD: f64 = 15.0;
const DEFAULT_SPLIT_SCORE_PENALTY: f64 = 6.0;
pub(crate) const DEFAULT_MOUSE_MOTION_PAUSE_MS: u64 = 500;
pub(crate) const DEFAULT_PUNCTUATION: &str = r"[`~<>\p{P}]";
pub(crate) const LOG_LEVELS: [(&str, log::LevelFilter); 6] = [
    ("off", log::LevelFilter::Off),
    ("error", log::LevelFilter::Error),
    ("warn", log::LevelFilter::Warn),
    ("info", log::LevelFilter::Info),
    ("debug", log::LevelFilter::Debug),
    ("trace", log::LevelFilter::Trace),
];

#[derive(Deserialize)]
pub struct Configuration {
    #[serde(default)]
    pub general: GeneralConfiguration,
    hotkeys: HotkeyConfiguration,
    #[serde(default)]
    pub heuristics: HeuristicsConfiguration,
    #[serde(default)]
    pub switch_rules: Vec<SwitchRule>,
    #[serde(default)]
    pub dict: Vec<DictionaryEntry>,
}

#[derive(Deserialize)]
#[serde(default)]
pub struct GeneralConfiguration {
    #[serde(deserialize_with = "deserialize_log_level")]
    pub log_level: log::LevelFilter,
    pub manual_switch_sound: bool,
    pub auto_switch: bool,
    pub pattern_switch: bool,
    pub mouse_motion_pause_ms: u64,
    pub auto_switch_sound: bool,
    pub auto_switch_toggle_sound: bool,
}

impl Default for GeneralConfiguration {
    fn default() -> Self {
        Self {
            log_level: log::LevelFilter::Info,
            manual_switch_sound: false,
            auto_switch: false,
            pattern_switch: false,
            mouse_motion_pause_ms: DEFAULT_MOUSE_MOTION_PAUSE_MS,
            auto_switch_sound: true,
            auto_switch_toggle_sound: true,
        }
    }
}

#[derive(Deserialize)]
#[serde(default)]
pub struct HeuristicsConfiguration {
    #[serde(deserialize_with = "deserialize_threshold")]
    pub threshold: f64,
    pub dict_skip_pattern: String,
    pub punctuation: String,
    pub punctuation_split_scoring: bool,
    #[serde(deserialize_with = "deserialize_split_score_penalty")]
    pub split_score_penalty: f64,
    #[serde(deserialize_with = "deserialize_ambiguity_score_floor")]
    pub ambiguity_score_floor: Option<f64>,
}

impl Default for HeuristicsConfiguration {
    fn default() -> Self {
        Self {
            threshold: DEFAULT_DICTIONARY_THRESHOLD,
            dict_skip_pattern: String::new(),
            punctuation: DEFAULT_PUNCTUATION.to_owned(),
            punctuation_split_scoring: false,
            split_score_penalty: DEFAULT_SPLIT_SCORE_PENALTY,
            ambiguity_score_floor: None,
        }
    }
}

impl Configuration {
    pub(crate) fn hotkeys(&self) -> Hotkeys {
        self.hotkeys.0
    }
}

#[derive(Deserialize)]
#[serde(try_from = "HotkeyFields")]
struct HotkeyConfiguration(Hotkeys);

#[derive(Deserialize)]
struct HotkeyFields {
    #[serde(deserialize_with = "deserialize_switch_key")]
    switch_key: Hotkey,
    #[serde(
        default = "default_teach_modifiers",
        deserialize_with = "deserialize_teach_modifiers"
    )]
    teach_modifiers: Modifiers,
    #[serde(
        default = "default_auto_switch_hotkey",
        deserialize_with = "deserialize_auto_switch_hotkey"
    )]
    auto_switch_hotkey: Hotkey,
}

impl TryFrom<HotkeyFields> for HotkeyConfiguration {
    type Error = String;

    fn try_from(fields: HotkeyFields) -> Result<Self, Self::Error> {
        let hotkeys = Hotkeys {
            switch: fields.switch_key,
            teach_modifiers: fields.teach_modifiers,
            auto_switch: fields.auto_switch_hotkey,
        };
        hotkeys.validate()?;
        Ok(Self(hotkeys))
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RuntimeSettings {
    pub(crate) is_auto_switch: bool,
    pub(crate) is_pattern_switch: bool,
    pub(crate) is_manual_switch_sound: bool,
    pub(crate) is_auto_switch_sound: bool,
    pub(crate) is_auto_switch_toggle_sound: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum RuntimeSetting {
    AutoSwitch,
    PatternSwitch,
    ManualSwitchSound,
    AutoSwitchSound,
    AutoSwitchToggleSound,
}

impl RuntimeSettings {
    fn value_mut(&mut self, setting: RuntimeSetting) -> &mut bool {
        match setting {
            RuntimeSetting::AutoSwitch => &mut self.is_auto_switch,
            RuntimeSetting::PatternSwitch => &mut self.is_pattern_switch,
            RuntimeSetting::ManualSwitchSound => &mut self.is_manual_switch_sound,
            RuntimeSetting::AutoSwitchSound => &mut self.is_auto_switch_sound,
            RuntimeSetting::AutoSwitchToggleSound => &mut self.is_auto_switch_toggle_sound,
        }
    }

    pub(crate) fn toggle(&mut self, setting: RuntimeSetting) -> bool {
        let value = self.value_mut(setting);
        *value = !*value;
        *value
    }
}

impl RuntimeSetting {
    pub(crate) fn is_automatic_switch(self) -> bool {
        matches!(self, Self::AutoSwitch | Self::PatternSwitch)
    }

    fn key(self) -> &'static str {
        match self {
            Self::AutoSwitch => "auto_switch",
            Self::PatternSwitch => "pattern_switch",
            Self::ManualSwitchSound => "manual_switch_sound",
            Self::AutoSwitchSound => "auto_switch_sound",
            Self::AutoSwitchToggleSound => "auto_switch_toggle_sound",
        }
    }
}

impl From<&Configuration> for RuntimeSettings {
    fn from(config: &Configuration) -> Self {
        Self {
            is_auto_switch: config.general.auto_switch,
            is_pattern_switch: config.general.pattern_switch,
            is_manual_switch_sound: config.general.manual_switch_sound,
            is_auto_switch_sound: config.general.auto_switch_sound,
            is_auto_switch_toggle_sound: config.general.auto_switch_toggle_sound,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SwitchRule {
    pub target: String,
    pub patterns: Vec<String>,
}

#[derive(Deserialize)]
pub struct DictionaryEntry {
    pub target: String,
    #[serde(flatten)]
    fields: toml::Table,
}

impl DictionaryEntry {
    pub(crate) fn settings(&self) -> io::Result<DictionarySettings> {
        if self.fields.contains_key(THRESHOLD_KEY) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "dict {:?}: move threshold to heuristics.threshold",
                    self.target
                ),
            ));
        }
        toml::Value::Table(self.fields.clone())
            .try_into()
            .map_err(|error| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("dict {:?}: {error}", self.target),
                )
            })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DictionarySettings {
    pub file: PathBuf,
}

fn deserialize_threshold<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
    const INVALID_THRESHOLD: &str = "heuristics.threshold must be a finite positive number";
    let value = f64::deserialize(deserializer).map_err(|_| de::Error::custom(INVALID_THRESHOLD))?;
    if value.is_finite() && value > 0.0 {
        Ok(value)
    } else {
        Err(de::Error::custom(INVALID_THRESHOLD))
    }
}

fn deserialize_split_score_penalty<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<f64, D::Error> {
    let value = f64::deserialize(deserializer)?;
    if value.is_finite() && value >= 0.0 {
        Ok(value)
    } else {
        Err(de::Error::custom(
            "split_score_penalty must be finite and nonnegative",
        ))
    }
}

fn deserialize_ambiguity_score_floor<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<f64>, D::Error> {
    let value = f64::deserialize(deserializer)?;
    if value.is_finite() && value <= 0.0 {
        Ok(Some(value))
    } else {
        Err(de::Error::custom(
            "ambiguity_score_floor must be finite and nonpositive",
        ))
    }
}

fn deserialize_log_level<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<log::LevelFilter, D::Error> {
    let value = String::deserialize(deserializer)?;
    LOG_LEVELS
        .iter()
        .find(|(name, _)| *name == value)
        .map(|(_, level)| *level)
        .ok_or_else(|| de::Error::custom(format!("Invalid log_level: {value:?}")))
}

fn deserialize_hotkey<'de, D: Deserializer<'de>>(
    deserializer: D,
    field: HotkeyField,
) -> Result<Hotkey, D::Error> {
    let value = String::deserialize(deserializer)?;
    value
        .parse::<Hotkey>()
        .ok()
        .filter(|hotkey| field != HotkeyField::Teach || hotkey.key.is_none())
        .ok_or_else(|| de::Error::custom(format!("Invalid {}: {value:?}", field.key())))
}

fn deserialize_switch_key<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Hotkey, D::Error> {
    deserialize_hotkey(deserializer, HotkeyField::Switch)
}

fn deserialize_teach_modifiers<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Modifiers, D::Error> {
    deserialize_hotkey(deserializer, HotkeyField::Teach).map(|hotkey| hotkey.modifiers)
}

fn deserialize_auto_switch_hotkey<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Hotkey, D::Error> {
    deserialize_hotkey(deserializer, HotkeyField::AutoSwitch)
}

fn default_teach_modifiers() -> Modifiers {
    Hotkeys::default().teach_modifiers
}

fn default_auto_switch_hotkey() -> Hotkey {
    Hotkeys::default().auto_switch
}

pub(crate) struct ConfigurationFile {
    path: PathBuf,
    snapshot: Mutex<DocumentMut>,
}

impl ConfigurationFile {
    pub(crate) fn directory(&self) -> &Path {
        self.path
            .parent()
            .expect("config path includes a directory")
    }

    pub(crate) fn learned_rules_path(&self) -> PathBuf {
        self.path.with_file_name(crate::learned_rules::FILE_NAME)
    }

    pub(crate) fn save_setting(
        &self,
        setting: RuntimeSetting,
        mut settings: RuntimeSettings,
    ) -> io::Result<()> {
        self.update(|document| {
            set_section_value(
                document,
                GENERAL_SECTION,
                setting.key(),
                (*settings.value_mut(setting)).into(),
            )
        })
    }

    pub(crate) fn save_log_level(&self, level: log::LevelFilter) -> io::Result<()> {
        self.update(|document| {
            set_section_value(
                document,
                GENERAL_SECTION,
                LOG_LEVEL_KEY,
                level.as_str().to_ascii_lowercase().into(),
            )
        })
    }

    pub(crate) fn save_hotkey(&self, field: HotkeyField, hotkey: Hotkey) -> io::Result<()> {
        self.update(|document| {
            set_section_value(
                document,
                HOTKEYS_SECTION,
                field.key(),
                hotkey.config_value().into(),
            )?;
            let mut values =
                toml::from_str::<toml::Table>(&document.to_string()).map_err(io::Error::other)?;
            let hotkeys = values
                .remove(HOTKEYS_SECTION)
                .ok_or_else(|| io::Error::other("Missing [hotkeys] section"))?;
            HotkeyConfiguration::deserialize(hotkeys).map_err(io::Error::other)?;
            Ok(())
        })
    }

    pub(crate) fn dictionary_skip_pattern(&self) -> io::Result<String> {
        let snapshot = self.snapshot.lock().unwrap();
        let document = self.current_document(&snapshot)?;
        Ok(deserialize_configuration(&document.to_string(), &document)
            .map_err(io::Error::other)?
            .heuristics
            .dict_skip_pattern)
    }

    pub(crate) fn connect_dictionaries<'a>(
        &self,
        dictionaries: impl IntoIterator<Item = (&'a str, &'a Path)>,
        skip_pattern: &str,
    ) -> io::Result<()> {
        self.update(|document| {
            let current = deserialize_configuration(&document.to_string(), document)
                .map_err(io::Error::other)?;
            if current.heuristics.dict_skip_pattern != skip_pattern {
                return Err(io::Error::other(
                    "dict_skip_pattern changed during dictionary download",
                ));
            }
            let records = document
                .entry("dict")
                .or_insert(Item::ArrayOfTables(ArrayOfTables::new()));
            for (target, path) in dictionaries {
                let path = path
                    .to_str()
                    .ok_or_else(|| io::Error::other("Dictionary path is not UTF-8"))?;
                update_dictionary(records, target, path)?;
            }
            set_section_value(
                document,
                GENERAL_SECTION,
                RuntimeSetting::AutoSwitch.key(),
                false.into(),
            )
        })
    }

    fn current_document(&self, snapshot: &DocumentMut) -> io::Result<DocumentMut> {
        match fs::read_to_string(&self.path) {
            Ok(contents) => contents.parse().map_err(io::Error::other),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(snapshot.clone()),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn update(
        &self,
        edit: impl FnOnce(&mut DocumentMut) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut snapshot = self.snapshot.lock().unwrap();
        let mut document = self.current_document(&snapshot)?;
        validate_config_paths(&document).map_err(io::Error::other)?;
        edit(&mut document)?;
        fs::create_dir_all(self.directory())?;
        let mut temporary = tempfile::NamedTempFile::new_in(self.directory())?;
        temporary.write_all(document.to_string().as_bytes())?;
        temporary.persist(&self.path).map_err(|error| error.error)?;
        *snapshot = document;
        Ok(())
    }
}

fn set_section_value(
    document: &mut DocumentMut,
    section: &str,
    key: &str,
    value: Value,
) -> io::Result<()> {
    let table = document.entry(section).or_insert(Item::Table(Table::new()));
    let table = table
        .as_table_like_mut()
        .ok_or_else(|| io::Error::other(format!("Expected a table for [{section}]")))?;
    set_value(table, key, value);
    Ok(())
}

fn set_value(table: &mut dyn TableLike, key: &str, mut value: Value) {
    if let Some(old) = table.get(key).and_then(Item::as_value) {
        *value.decor_mut() = old.decor().clone();
        *table.get_mut(key).expect("existing TOML field") = Item::Value(value);
    } else {
        table.insert(key, Item::Value(value));
    }
}

fn update_dictionary(records: &mut Item, target: &str, path: &str) -> io::Result<()> {
    let is_target =
        |table: &dyn TableLike| table.get("target").and_then(Item::as_str) == Some(target);
    match records {
        Item::ArrayOfTables(tables) => {
            if let Some(table) = tables.iter_mut().find(|table| is_target(*table)) {
                set_value(table, "file", path.into());
            } else {
                let mut table = Table::new();
                set_new_dictionary(&mut table, target, path);
                tables.push(table);
            }
        }
        Item::Value(Value::Array(tables)) => {
            let existing = tables
                .iter_mut()
                .filter_map(Value::as_inline_table_mut)
                .find(|table| is_target(*table));
            if let Some(table) = existing {
                set_value(table, "file", path.into());
            } else {
                let mut table = InlineTable::new();
                set_new_dictionary(&mut table, target, path);
                tables.push(Value::InlineTable(table));
            }
        }
        _ => return Err(io::Error::other("Expected a list of dictionaries")),
    }
    Ok(())
}

fn set_new_dictionary(table: &mut dyn TableLike, target: &str, path: &str) {
    set_value(table, "target", target.into());
    set_value(table, "file", path.into());
}

pub fn load() -> Result<(Configuration, ConfigurationFile), String> {
    load_from(&config_path()?)
}

pub(crate) fn load_for_startup()
-> Result<(Configuration, ConfigurationFile, crate::sound::Sound), String> {
    load_for_startup_from(&config_path()?)
}

fn load_for_startup_from(
    path: &Path,
) -> Result<(Configuration, ConfigurationFile, crate::sound::Sound), String> {
    let config_result = initialize_file(path, DEFAULT_CONFIG);
    let sources_path = path.with_file_name(DICT_SOURCES_FILE);
    if let Err(error) = initialize_file(&sources_path, DEFAULT_DICT_SOURCES) {
        log::warn!("Cannot initialize {}: {error}", sources_path.display());
    }
    let sound = crate::sound::Sound::load(
        path.parent()
            .expect("configuration path includes a directory"),
    );
    config_result.map_err(|error| format!("Cannot initialize {}: {error}", path.display()))?;
    let (config, file) = load_from(path)?;
    Ok((config, file, sound))
}

pub(crate) fn initialize_file(path: &Path, contents: &str) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => return Err(io::ErrorKind::IsADirectory.into()),
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }

    let directory = path
        .parent()
        .expect("configuration path includes a directory");
    fs::create_dir_all(directory)?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(contents.as_bytes())?;
    match temporary.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error.error),
    }
}

pub(crate) fn load_from(path: &Path) -> Result<(Configuration, ConfigurationFile), String> {
    let contents = fs::read_to_string(path)
        .map_err(|error| format!("Cannot read {}: {error}", path.display()))?;
    let (config, document) =
        parse_configuration(&contents).map_err(|error| format!("{}: {error}", path.display()))?;
    crate::punctuation::Punctuation::new(&config.heuristics.punctuation)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    Ok((
        config,
        ConfigurationFile {
            path: path.to_path_buf(),
            snapshot: Mutex::new(document),
        },
    ))
}

#[cfg(test)]
pub(crate) fn from_contents(contents: &str) -> Result<Configuration, String> {
    parse_configuration(contents).map(|(config, _)| config)
}

fn parse_configuration(contents: &str) -> Result<(Configuration, DocumentMut), String> {
    let document = contents
        .parse::<DocumentMut>()
        .map_err(|error| format!("Invalid configuration: {error}"))?;
    let config = deserialize_configuration(contents, &document)?;
    Ok((config, document))
}

fn deserialize_configuration(
    contents: &str,
    document: &DocumentMut,
) -> Result<Configuration, String> {
    validate_config_paths(document)?;
    toml::from_str(contents).map_err(|error| format!("Invalid configuration: {error}"))
}

fn validate_config_paths(document: &DocumentMut) -> Result<(), String> {
    let sections: [(&str, &[&str]); 3] = [
        (
            GENERAL_SECTION,
            &[
                LOG_LEVEL_KEY,
                "manual_switch_sound",
                "auto_switch",
                "pattern_switch",
                "mouse_motion_pause_ms",
                "auto_switch_sound",
                RuntimeSetting::AutoSwitchToggleSound.key(),
            ],
        ),
        (
            HOTKEYS_SECTION,
            &[
                HotkeyField::Switch.key(),
                HotkeyField::Teach.key(),
                HotkeyField::AutoSwitch.key(),
            ],
        ),
        (
            HEURISTICS_SECTION,
            &[
                "dict_skip_pattern",
                "punctuation",
                "punctuation_split_scoring",
                "split_score_penalty",
                "ambiguity_score_floor",
            ],
        ),
    ];
    for (section, keys) in sections {
        for key in keys {
            if document.contains_key(key) {
                return Err(format!(
                    "Invalid configuration: move root key `{key}` to `{section}.{key}`"
                ));
            }
        }
    }
    Ok(())
}

fn config_path() -> Result<PathBuf, String> {
    crate::xdg::get()
        .config
        .as_ref()
        .map(|path| path.join(CONFIG_DIRECTORY).join(CONFIG_FILE))
        .ok_or_else(|| {
            "Cannot find user configuration: XDG_CONFIG_HOME and HOME have no absolute path"
                .to_owned()
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use evdev::KeyCode;

    #[test]
    fn startup_creates_config_directory_and_loads_embedded_defaults() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(CONFIG_DIRECTORY).join(CONFIG_FILE);
        let sources = path.with_file_name(DICT_SOURCES_FILE);

        assert!(load_from(&path).is_err());
        assert!(!path.parent().unwrap().exists());

        let (config, _, _) = load_for_startup_from(&path).unwrap();
        assert_eq!(config.hotkeys(), Hotkeys::default());
        assert!(!config.general.auto_switch);
        assert_eq!(fs::read_to_string(path).unwrap(), DEFAULT_CONFIG);
        assert_eq!(fs::read_to_string(sources).unwrap(), DEFAULT_DICT_SOURCES);
        assert!(
            home.path()
                .join(CONFIG_DIRECTORY)
                .join("sounds.toml")
                .is_file()
        );
    }

    #[test]
    fn startup_fills_partial_config_directory_and_preserves_existing_files() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(CONFIG_FILE);
        let sources = path.with_file_name(DICT_SOURCES_FILE);
        let custom_sources = "# Custom sources\n";
        fs::write(&sources, custom_sources).unwrap();

        load_for_startup_from(&path).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), DEFAULT_CONFIG);
        assert_eq!(fs::read_to_string(&sources).unwrap(), custom_sources);

        let custom_config = "hotkeys.switch_key = 'KEY_F12'\n";
        fs::write(&path, custom_config).unwrap();
        load_for_startup_from(&path).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), custom_config);
        assert_eq!(fs::read_to_string(&sources).unwrap(), custom_sources);

        fs::remove_file(&sources).unwrap();
        let (config, _, _) = load_for_startup_from(&path).unwrap();
        assert_eq!(config.hotkeys().switch, Hotkey::plain(KeyCode::KEY_F12));
        assert_eq!(fs::read_to_string(path).unwrap(), custom_config);
        assert_eq!(fs::read_to_string(sources).unwrap(), DEFAULT_DICT_SOURCES);
    }

    #[test]
    fn startup_creates_sources_even_when_main_config_is_invalid() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(CONFIG_FILE);
        let invalid = "[";
        fs::write(&path, invalid).unwrap();

        let error = load_for_startup_from(&path).err().unwrap();
        assert!(error.contains(&path.display().to_string()), "{error}");
        assert!(error.contains("Invalid configuration"), "{error}");
        assert_eq!(fs::read_to_string(&path).unwrap(), invalid);
        assert_eq!(
            fs::read_to_string(path.with_file_name(DICT_SOURCES_FILE)).unwrap(),
            DEFAULT_DICT_SOURCES
        );
    }

    #[test]
    fn startup_reports_main_config_initialization_error() {
        let home = tempfile::tempdir().unwrap();
        let blocked = home.path().join(CONFIG_DIRECTORY);
        fs::create_dir_all(blocked.parent().unwrap()).unwrap();
        fs::write(&blocked, "blocks config directory").unwrap();
        let path = blocked.join(CONFIG_FILE);

        let cause = fs::symlink_metadata(&path).unwrap_err();
        assert_eq!(cause.kind(), io::ErrorKind::NotADirectory);
        let error = load_for_startup_from(&path).err().unwrap();
        assert_eq!(
            error,
            format!("Cannot initialize {}: {cause}", path.display())
        );
    }

    #[test]
    fn startup_logs_sources_initialization_error_and_loads_main_config() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(CONFIG_FILE);
        let sources = path.with_file_name(DICT_SOURCES_FILE);
        fs::create_dir(&sources).unwrap();

        let (result, logs) = crate::test_logging::capture(|| load_for_startup_from(&path));
        assert!(result.is_ok());
        assert_eq!(
            logs,
            [format!(
                "Cannot initialize {}: {}",
                sources.display(),
                io::ErrorKind::IsADirectory
            )]
        );
        assert!(sources.is_dir());
    }

    #[test]
    fn embedded_template_matches_config_defaults() {
        let config = from_contents(DEFAULT_CONFIG).unwrap();
        let general = GeneralConfiguration::default();
        let heuristics = HeuristicsConfiguration::default();

        assert_eq!(config.hotkeys(), Hotkeys::default());
        assert_eq!(config.heuristics.threshold, heuristics.threshold);
        assert_eq!(config.general.log_level, general.log_level);
        assert_eq!(
            config.general.manual_switch_sound,
            general.manual_switch_sound
        );
        assert_eq!(config.general.auto_switch_sound, general.auto_switch_sound);
        assert_eq!(config.general.auto_switch, general.auto_switch);
        assert_eq!(config.general.pattern_switch, general.pattern_switch);
        assert_eq!(
            config.general.mouse_motion_pause_ms,
            general.mouse_motion_pause_ms
        );
        assert_eq!(
            config.heuristics.dict_skip_pattern,
            heuristics.dict_skip_pattern
        );
        assert_eq!(config.heuristics.punctuation, heuristics.punctuation);
        assert_eq!(
            config.heuristics.split_score_penalty,
            heuristics.split_score_penalty
        );
        assert_eq!(
            config.heuristics.ambiguity_score_floor,
            heuristics.ambiguity_score_floor
        );
        assert!(config.dict.is_empty());
        assert!(config.switch_rules.is_empty());
    }

    #[test]
    fn reads_and_validates_the_shared_threshold() {
        const BASE: &str = "hotkeys.switch_key = 'KEY_PAUSE'";
        let config = from_contents(BASE).unwrap();
        assert_eq!(config.heuristics.threshold, DEFAULT_DICTIONARY_THRESHOLD);

        for (value, expected) in [("4", 4.0), ("7.5", 7.5)] {
            let config =
                from_contents(&format!("{BASE}\n[heuristics]\nthreshold = {value}")).unwrap();
            assert_eq!(config.heuristics.threshold, expected);
        }

        for value in ["0", "-0.01", "nan", "inf", "-inf", "'high'"] {
            let contents = format!("{BASE}\n[heuristics]\nthreshold = {value}");
            let error = from_contents(&contents).err().expect(value);
            assert!(error.contains("heuristics.threshold"), "{error}");
        }
    }

    #[test]
    fn loads_default_and_custom_hotkeys() {
        let minimal = from_contents("hotkeys.switch_key = 'KEY_PAUSE'").unwrap();
        assert_eq!(minimal.hotkeys(), Hotkeys::default());
        let custom = from_contents(
            "hotkeys.switch_key = 'Ctrl+KEY_ESC'\nhotkeys.teach_modifiers = 'Alt+Shift'\nhotkeys.auto_switch_hotkey = 'Meta+Ctrl'",
        )
        .unwrap()
        .hotkeys();
        assert_eq!(custom.switch.to_string(), "Ctrl+Esc");
        assert_eq!(custom.teach().to_string(), "Ctrl+Alt+Shift+Esc");
        assert_eq!(custom.auto_switch.to_string(), "Ctrl+Meta");
        let plain = from_contents("hotkeys.switch_key = 'KEY_ESC'").unwrap();
        assert_eq!(plain.hotkeys().switch.key, Some(KeyCode::KEY_ESC));
    }

    #[test]
    fn rejects_root_keys_with_their_new_paths() {
        let error = from_contents("switch_key = 'KEY_PAUSE'").err().unwrap();
        assert!(error.contains("root key `switch_key`"));
        assert!(error.contains("`hotkeys.switch_key`"));

        for (key, path, value) in [
            ("auto_switch", "general.auto_switch", "true"),
            ("switch_key", "hotkeys.switch_key", "'KEY_PAUSE'"),
            ("punctuation", "heuristics.punctuation", "'!'"),
        ] {
            let contents = format!(
                "{key} = {value}\n[general]\nauto_switch = false\n\
                 [hotkeys]\nswitch_key = 'KEY_F9'\n[heuristics]\npunctuation = '?'\n"
            );
            let error = from_contents(&contents).err().unwrap();
            assert!(error.contains(&format!("root key `{key}`")), "{error}");
            assert!(error.contains(&format!("`{path}`")), "{error}");
        }
    }

    #[test]
    fn rejects_invalid_and_conflicting_hotkeys() {
        let base = "hotkeys.switch_key = 'Ctrl+KEY_F9'";
        for (field, value) in [
            ("teach_modifiers", "KEY_F9"),
            ("teach_modifiers", "Ctrl"),
            ("auto_switch_hotkey", "Ctrl+KEY_F9"),
            ("auto_switch_hotkey", "Shift+Ctrl+KEY_F9"),
            ("auto_switch_hotkey", "Alt+KEY_F99"),
            ("auto_switch_hotkey", "KEY_F9+KEY_F10"),
            ("auto_switch_hotkey", "Alt+Alt"),
        ] {
            let error = from_contents(&format!("{base}\nhotkeys.{field} = '{value}'"))
                .err()
                .expect("expected configuration error");
            assert!(error.contains(field), "{error}");
        }
    }

    #[test]
    fn saves_only_the_selected_hotkey_and_updates_snapshot() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(CONFIG_FILE);
        let contents = "hotkeys.switch_key = 'KEY_PAUSE'\nhotkeys.auto_switch_hotkey  =  'Alt+KEY_PAUSE' # Keep\n";
        fs::write(&path, contents).unwrap();
        let (_, file) = load_from(&path).unwrap();
        fs::write(&path, format!("{contents}general.pattern_switch = true\n")).unwrap();
        file.save_hotkey(HotkeyField::AutoSwitch, "Ctrl+KEY_ESC".parse().unwrap())
            .unwrap();
        let expected = "hotkeys.switch_key = 'KEY_PAUSE'\nhotkeys.auto_switch_hotkey  =  \"Ctrl+KEY_ESC\" # Keep\ngeneral.pattern_switch = true\n";
        assert_eq!(fs::read_to_string(&path).unwrap(), expected);
        assert_eq!(file.snapshot.lock().unwrap().to_string(), expected);
        let (config, _) = load_from(&path).unwrap();
        assert_eq!(config.hotkeys().auto_switch.to_string(), "Ctrl+Esc");
        assert!(config.general.pattern_switch);
    }

    #[test]
    fn rejects_punctuation_that_is_not_a_set_of_single_characters() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(CONFIG_FILE);
        for pattern in ["[", "[!?]+", ";;|жж", ";?", "^;", ";|"] {
            fs::write(
                &path,
                format!("hotkeys.switch_key = 'KEY_PAUSE'\nheuristics.punctuation = '{pattern}'"),
            )
            .unwrap();
            let error = load_from(&path).err().expect(pattern);
            assert!(error.contains("Invalid punctuation"), "{pattern}: {error}");
        }
    }

    #[test]
    fn embedded_template_explicitly_disables_punctuation_split_scoring() {
        let contents = DEFAULT_CONFIG;
        let (config, document) = parse_configuration(contents).unwrap();
        assert_eq!(
            document[HEURISTICS_SECTION]["punctuation_split_scoring"].as_bool(),
            Some(false)
        );
        assert!(!config.heuristics.punctuation_split_scoring);
    }

    #[test]
    fn reads_and_validates_punctuation_split_scoring() {
        const BASE: &str = "hotkeys.switch_key = 'KEY_PAUSE'";
        for (section, expected) in [
            ("", false),
            ("\n[heuristics]", false),
            ("\n[heuristics]\npunctuation_split_scoring = false", false),
            ("\n[heuristics]\npunctuation_split_scoring = true", true),
        ] {
            let config = from_contents(&format!("{BASE}{section}")).unwrap();
            assert_eq!(config.heuristics.punctuation_split_scoring, expected);
        }

        let contents = format!("{BASE}\nheuristics.punctuation_split_scoring = 'false'");
        let error = from_contents(&contents)
            .err()
            .expect("expected a type error");
        assert!(error.contains("punctuation_split_scoring"), "{error}");
    }

    #[test]
    fn reads_and_validates_split_score_penalty() {
        const BASE: &str = "hotkeys.switch_key = 'KEY_PAUSE'";
        assert_eq!(
            from_contents(BASE).unwrap().heuristics.split_score_penalty,
            6.0
        );
        for (value, expected) in [("0", 0.0), ("2.5", 2.5)] {
            let contents = format!("{BASE}\nheuristics.split_score_penalty = {value}");
            assert_eq!(
                from_contents(&contents)
                    .unwrap()
                    .heuristics
                    .split_score_penalty,
                expected
            );
        }
        for value in ["-1", "inf", "-inf", "nan"] {
            let contents = format!("{BASE}\nheuristics.split_score_penalty = {value}");
            let error = from_contents(&contents).err().expect(value);
            assert!(error.contains("split_score_penalty"), "{error}");
        }
    }

    #[test]
    fn reads_and_validates_ambiguity_score_floor() {
        const BASE: &str = "hotkeys.switch_key = 'KEY_PAUSE'";
        assert_eq!(
            from_contents(BASE)
                .unwrap()
                .heuristics
                .ambiguity_score_floor,
            None
        );
        for (value, expected) in [("-12.5", -12.5), ("0", 0.0)] {
            let contents = format!("{BASE}\nheuristics.ambiguity_score_floor = {value}");
            assert_eq!(
                from_contents(&contents)
                    .unwrap()
                    .heuristics
                    .ambiguity_score_floor,
                Some(expected)
            );
        }
        for value in ["'low'", "true", "1", "inf", "-inf", "nan"] {
            let contents = format!("{BASE}\nheuristics.ambiguity_score_floor = {value}");
            let error = from_contents(&contents).err().expect(value);
            assert!(
                error.to_string().contains("ambiguity_score_floor"),
                "{error}"
            );
        }
    }

    #[test]
    fn saves_only_the_selected_field_and_restores_the_last_successful_snapshot() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(CONFIG_FILE);
        let original = "hotkeys.switch_key = 'KEY_PAUSE'\ngeneral.auto_switch = true\n";
        fs::write(&path, original).unwrap();
        let (_, file) = load_from(&path).unwrap();
        let edited = format!("{original}general.'manual_switch_sound'  =  false   # Inline\n");
        fs::write(&path, &edited).unwrap();

        let mut settings = RuntimeSettings::default();
        settings.toggle(RuntimeSetting::ManualSwitchSound);
        file.save_setting(RuntimeSetting::ManualSwitchSound, settings)
            .unwrap();
        let saved = edited.replace("=  false", "=  true");
        assert_eq!(fs::read_to_string(&path).unwrap(), saved);

        fs::write(&path, "invalid TOML").unwrap();
        assert!(file.save_log_level(log::LevelFilter::Debug).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "invalid TOML");

        fs::remove_file(&path).unwrap();
        file.save_log_level(log::LevelFilter::Trace).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!("{saved}general.log_level = \"trace\"\n")
        );
        let (config, _) = load_from(&path).unwrap();
        assert!(config.general.auto_switch);
        assert!(config.general.manual_switch_sound);
        assert_eq!(config.general.log_level, log::LevelFilter::Trace);
    }

    #[test]
    fn save_preserves_log_level_comment() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(CONFIG_FILE);
        fs::write(
            &path,
            "[hotkeys]\nswitch_key = 'KEY_PAUSE'\n\n[general]\nlog_level  =  'info'   # Logging\n",
        )
        .unwrap();
        let (_, file) = load_from(&path).unwrap();
        file.save_log_level(log::LevelFilter::Trace).unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert!(saved.contains("[general]\nlog_level  =  \"trace\"   # Logging\n"));
        assert_eq!(
            load_from(&path).unwrap().0.general.log_level,
            log::LevelFilter::Trace
        );
    }

    #[test]
    fn saves_a_setting_when_the_general_section_is_omitted() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(CONFIG_FILE);
        let original = "[hotkeys]\nswitch_key = 'KEY_PAUSE' # Keep\n";
        fs::write(&path, original).unwrap();
        let (_, file) = load_from(&path).unwrap();

        file.save_log_level(log::LevelFilter::Debug).unwrap();

        let saved = fs::read_to_string(&path).unwrap();
        assert!(saved.starts_with(original));
        assert!(saved.contains("[general]\nlog_level = \"debug\"\n"));
        assert_eq!(
            load_from(&path).unwrap().0.general.log_level,
            log::LevelFilter::Debug
        );
    }

    #[test]
    fn rejects_saving_a_hotkey_that_conflicts_with_a_manual_edit() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(CONFIG_FILE);
        fs::write(&path, "[hotkeys]\nswitch_key = 'KEY_PAUSE'\n").unwrap();
        let (_, file) = load_from(&path).unwrap();
        let edited = "[hotkeys]\nswitch_key = 'KEY_F9'\n";
        fs::write(&path, edited).unwrap();

        assert!(
            file.save_hotkey(HotkeyField::AutoSwitch, "KEY_F9".parse().unwrap())
                .is_err()
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), edited);
    }

    #[test]
    fn connects_dictionaries_in_existing_inline_arrays() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(CONFIG_FILE);
        for array in ["[]", "[{ target = 'us', file = 'old.txt' }]"] {
            fs::write(
                &path,
                format!("hotkeys.switch_key = 'KEY_PAUSE'\ndict = {array} # Keep\nheuristics.threshold = 5.0\n"),
            )
            .unwrap();
            let (_, file) = load_from(&path).unwrap();
            file.connect_dictionaries(
                [
                    ("us", Path::new("dicts/en.txt")),
                    ("ru", Path::new("dicts/ru.txt")),
                ],
                "",
            )
            .unwrap();
            let saved = fs::read_to_string(&path).unwrap();
            assert!(saved.contains("dict = ["));
            assert!(saved.contains("] # Keep"));
            assert!(saved.contains("dicts/en.txt"));
            assert!(saved.contains("dicts/ru.txt"));
            let (config, _) = load_from(&path).unwrap();
            assert_eq!(config.heuristics.threshold, 5.0);
            assert_eq!(config.dict.len(), 2);
            assert!(config.dict.iter().all(|entry| entry.settings().is_ok()));
        }
    }

    #[test]
    fn validates_switch_key_and_sound() {
        let config = from_contents("hotkeys.switch_key = 'KEY_F12'").unwrap();
        assert_eq!(config.hotkeys().switch, Hotkey::plain(KeyCode::KEY_F12));
        assert!(!config.general.manual_switch_sound);
        assert!(!config.general.auto_switch);
        assert!(!config.general.pattern_switch);
        assert!(config.general.auto_switch_sound);
        assert!(config.general.auto_switch_toggle_sound);
        assert!(config.switch_rules.is_empty());
        assert!(
            from_contents("hotkeys.switch_key = 'KEY_F12'\ngeneral.manual_switch_sound = true")
                .unwrap()
                .general
                .manual_switch_sound
        );
        for text in [
            "",
            "hotkeys.switch_key = 'invalid'",
            "hotkeys.switch_key = 'KEY_RESERVED'",
            "hotkeys.switch_key = KEY_F12",
            "hotkeys.switch_key = 'KEY_F12'\nhotkeys.switch_key = 'KEY_PAUSE'",
            "hotkeys.switch_key = 'KEY_F12'\ngeneral.manual_switch_sound = 'true'",
            "hotkeys.switch_key = 'KEY_F12'\ngeneral.auto_switch = 'true'",
            "hotkeys.switch_key = 'KEY_F12'\ngeneral.pattern_switch = 'true'",
            "hotkeys.switch_key = 'KEY_F12'\nswitch_rules = [1]",
            "hotkeys.switch_key = 'KEY_F12'\n[[switch_rules]]\ntarget = ['us']\npatterns = []",
            "hotkeys.switch_key = 'KEY_F12'\n[[switch_rules]]\ntarget = 'ru'\npatterns = []\nvariant = 'phonetic'",
        ] {
            assert!(from_contents(text).is_err(), "{text}");
        }
    }

    #[test]
    fn auto_switch_toggle_sound_accepts_only_booleans() {
        let config = from_contents(
            "hotkeys.switch_key = 'KEY_F12'\ngeneral.auto_switch_toggle_sound = false",
        )
        .unwrap();
        assert!(!config.general.auto_switch_toggle_sound);
        let error = from_contents(
            "hotkeys.switch_key = 'KEY_F12'\ngeneral.auto_switch_toggle_sound = 'true'",
        )
        .err()
        .unwrap();
        assert!(error.contains("auto_switch_toggle_sound"), "{error}");
    }

    #[test]
    fn reads_mouse_motion_pause() {
        for (setting, expected) in [
            ("", 500),
            ("general.mouse_motion_pause_ms = 0", 0),
            ("general.mouse_motion_pause_ms = 1200", 1200),
        ] {
            let contents = format!("hotkeys.switch_key = 'KEY_F12'\n{setting}");
            assert_eq!(
                from_contents(&contents)
                    .unwrap()
                    .general
                    .mouse_motion_pause_ms,
                expected
            );
        }
        assert!(
            from_contents("hotkeys.switch_key = 'KEY_F12'\ngeneral.mouse_motion_pause_ms = -1")
                .is_err()
        );
    }

    #[test]
    fn reads_dictionary_skip_pattern() {
        for (setting, expected) in [
            ("", ""),
            ("heuristics.dict_skip_pattern = ''", ""),
            (
                r"heuristics.dict_skip_pattern = '.*\p{Lu}.*'",
                r".*\p{Lu}.*",
            ),
        ] {
            let contents = format!("hotkeys.switch_key = 'KEY_F12'\n{setting}");
            assert_eq!(
                from_contents(&contents)
                    .unwrap()
                    .heuristics
                    .dict_skip_pattern,
                expected
            );
        }
        assert!(
            from_contents("hotkeys.switch_key = 'KEY_F12'\nheuristics.dict_skip_pattern = true")
                .is_err()
        );
    }

    #[test]
    fn validates_log_level() {
        assert_eq!(
            from_contents("hotkeys.switch_key = 'KEY_F12'")
                .unwrap()
                .general
                .log_level,
            log::LevelFilter::Info
        );
        for (name, expected) in [
            ("off", log::LevelFilter::Off),
            ("error", log::LevelFilter::Error),
            ("warn", log::LevelFilter::Warn),
            ("info", log::LevelFilter::Info),
            ("debug", log::LevelFilter::Debug),
            ("trace", log::LevelFilter::Trace),
        ] {
            let contents = format!("hotkeys.switch_key = 'KEY_F12'\ngeneral.log_level = '{name}'");
            assert_eq!(
                from_contents(&contents).unwrap().general.log_level,
                expected
            );
        }
        for value in ["'invalid'", "'INFO'", "true", "1"] {
            let contents = format!("hotkeys.switch_key = 'KEY_F12'\ngeneral.log_level = {value}");
            assert!(from_contents(&contents).is_err(), "{contents}");
        }
    }
}
