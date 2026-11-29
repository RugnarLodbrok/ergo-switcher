use std::collections::HashMap;
use std::fs;
use std::path::Path;

use serde::Deserialize;

use super::{SAMPLE_RATE, Signal, sample_count};

pub(crate) const FILE: &str = "sounds.toml";
pub(crate) const DEFAULTS: &str = include_str!("defaults.toml");
const MAX_DURATION_MS: f64 = 2000.0;

pub(super) type Tones = HashMap<Signal, Tone>;

#[derive(Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Tone {
    pub(super) volume: f64,
    #[serde(default)]
    pub(super) pause_ms: f64,
    pub(super) notes: Vec<Note>,
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Note {
    pub(super) frequency_hz: f64,
    pub(super) duration_ms: f64,
    pub(super) fade_in_ms: f64,
    pub(super) fade_out_ms: f64,
}

pub(super) fn load(path: &Path) -> Tones {
    let mut tones = parse(DEFAULTS).expect("embedded sounds must be valid");
    match read(path) {
        Ok(custom) => tones.extend(custom),
        Err(error) => log::warn!("Cannot load {}: {error}", path.display()),
    }
    tones
}

fn read(path: &Path) -> Result<Tones, String> {
    crate::config::initialize_file(path, DEFAULTS).map_err(|error| error.to_string())?;
    let contents = fs::read_to_string(path).map_err(|error| error.to_string())?;
    parse(&contents)
}

fn parse(contents: &str) -> Result<Tones, String> {
    let tones: Tones = toml::from_str(contents).map_err(|error| error.to_string())?;
    for (signal, tone) in &tones {
        tone.validate()
            .map_err(|error| format!("{signal:?}: {error}"))?;
    }
    Ok(tones)
}

impl Tone {
    fn validate(&self) -> Result<(), String> {
        if !(0.0..=1.0).contains(&self.volume) {
            return Err("volume must be between 0 and 1".into());
        }
        if !self.pause_ms.is_finite() || self.pause_ms < 0.0 {
            return Err("pause_ms must be finite and nonnegative".into());
        }
        if self.notes.is_empty() {
            return Err("notes must not be empty".into());
        }
        for (index, note) in self.notes.iter().enumerate() {
            note.validate()
                .map_err(|error| format!("notes[{}]: {error}", index + 1))?;
        }
        let pauses = (self.notes.len() - 1) as f64 * self.pause_ms;
        let notes: f64 = self.notes.iter().map(|note| note.duration_ms).sum();
        if notes + pauses > MAX_DURATION_MS {
            return Err(format!(
                "total duration must not exceed {MAX_DURATION_MS} ms"
            ));
        }
        Ok(())
    }
}

impl Note {
    fn validate(&self) -> Result<(), &'static str> {
        if !self.frequency_hz.is_finite()
            || self.frequency_hz <= 0.0
            || self.frequency_hz >= f64::from(SAMPLE_RATE) / 2.0
        {
            return Err("frequency_hz must be positive and below half the sample rate");
        }
        if !self.duration_ms.is_finite() || sample_count(self.duration_ms) == 0 {
            return Err("duration_ms must be finite and produce at least one sample");
        }
        if !(0.0..=self.duration_ms).contains(&self.fade_in_ms) {
            return Err("fade_in_ms must fit within duration_ms");
        }
        if !(0.0..=self.duration_ms).contains(&self.fade_out_ms) {
            return Err("fade_out_ms must fit within duration_ms");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CUSTOM: &str = "[manual_switch]\nvolume = 0.4\nnotes = [{ frequency_hz = 440, duration_ms = 100, fade_in_ms = 0, fade_out_ms = 5 }]\n";

    #[test]
    fn embedded_signals_have_the_specified_parameters() {
        let tones = parse(DEFAULTS).unwrap();
        let expected = [
            (Signal::ManualSwitch, 0.0, 90.0, vec![880.0]),
            (Signal::AutoSwitch, 0.0, 90.0, vec![880.0]),
            (Signal::AutoSwitchDisabled, 8.0, 60.0, vec![880.0, 660.0]),
            (Signal::AutoSwitchEnabled, 8.0, 60.0, vec![660.0, 880.0]),
        ];
        assert_eq!(tones.len(), expected.len());
        for (signal, pause_ms, duration_ms, frequencies) in expected {
            let notes = frequencies
                .into_iter()
                .map(|frequency_hz| Note {
                    frequency_hz,
                    duration_ms,
                    fade_in_ms: 10.0,
                    fade_out_ms: 25.0,
                })
                .collect();
            assert_eq!(
                tones[&signal],
                Tone {
                    volume: 0.2,
                    pause_ms,
                    notes
                }
            );
        }
    }

    #[test]
    fn startup_and_restart_create_and_read_the_sound_file_without_overwriting_it() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(FILE);
        let defaults = load(&path);
        assert_eq!(fs::read_to_string(&path).unwrap(), DEFAULTS);
        fs::write(&path, CUSTOM).unwrap();

        let mut expected = defaults;
        expected.extend(parse(CUSTOM).unwrap());
        assert_eq!(load(&path), expected);
        assert_eq!(fs::read_to_string(path).unwrap(), CUSTOM);
    }

    #[test]
    fn duration_limit_includes_only_pauses_between_notes() {
        let tone = |pause| {
            format!(
                "[manual_switch]\nvolume = 0.3\npause_ms = {pause}\nnotes = [
                    {{ frequency_hz = 440, duration_ms = 990, fade_in_ms = 0, fade_out_ms = 0 }},
                    {{ frequency_hz = 880, duration_ms = 990, fade_in_ms = 0, fade_out_ms = 0 }},
                ]"
            )
        };
        assert!(parse(&tone(20)).is_ok());
        assert!(parse(&tone(21)).unwrap_err().contains("total duration"));
    }

    #[test]
    fn invalid_sections_and_parameters_discard_all_custom_sounds() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(FILE);
        let defaults = parse(DEFAULTS).unwrap();
        let second_tone = "[auto_switch]\nvolume = 0.4\nnotes = [{ frequency_hz = 440, duration_ms = 100, fade_in_ms = 0, fade_out_ms = 0 }]\n";
        for invalid in [
            "[".to_string(),
            second_tone.replace("auto_switch", "unknown"),
            format!("{second_tone}unknown = true"),
            second_tone.replace("fade_out_ms = 0", "fade_out_ms = 0, unknown = true"),
            second_tone.replace("duration_ms = 100", "duration_ms = 2001"),
            second_tone.replace("duration_ms = 100", "duration_ms = 0.01"),
            second_tone.replace("frequency_hz = 440", "frequency_hz = 24000"),
            second_tone.replace("frequency_hz = 440", "frequency_hz = nan"),
            second_tone.replace("volume = 0.4", "volume = 1.1"),
            format!("{second_tone}pause_ms = -1"),
            "[auto_switch]\nvolume = 0.4\nnotes = []\n".into(),
        ] {
            let contents = format!("{CUSTOM}{invalid}");
            fs::write(&path, &contents).unwrap();
            let (tones, logs) = crate::test_logging::capture(|| load(&path));
            assert_eq!(tones, defaults, "{contents}");
            assert!(logs[0].contains(&path.display().to_string()));
            assert_eq!(fs::read_to_string(&path).unwrap(), contents);
        }
    }

    #[test]
    fn creation_or_read_error_uses_defaults() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(FILE);
        fs::create_dir(&path).unwrap();
        let (tones, logs) = crate::test_logging::capture(|| load(&path));
        assert_eq!(tones, parse(DEFAULTS).unwrap());
        assert!(logs[0].contains(&path.display().to_string()));
        assert!(path.is_dir());

        fs::remove_dir(&path).unwrap();
        std::os::unix::fs::symlink(directory.path().join("missing"), &path).unwrap();
        let (tones, logs) = crate::test_logging::capture(|| load(&path));
        assert_eq!(tones, parse(DEFAULTS).unwrap());
        assert!(logs[0].contains(&path.display().to_string()));
        assert!(path.is_symlink());
    }
}
