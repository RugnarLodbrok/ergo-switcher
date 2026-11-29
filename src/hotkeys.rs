use std::fmt;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use evdev::KeyCode;

const MODIFIERS: [(u8, &str, KeyCode, KeyCode); 4] = [
    (1, "Ctrl", KeyCode::KEY_LEFTCTRL, KeyCode::KEY_RIGHTCTRL),
    (2, "Alt", KeyCode::KEY_LEFTALT, KeyCode::KEY_RIGHTALT),
    (4, "Shift", KeyCode::KEY_LEFTSHIFT, KeyCode::KEY_RIGHTSHIFT),
    (8, "Meta", KeyCode::KEY_LEFTMETA, KeyCode::KEY_RIGHTMETA),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Modifiers(u8);

impl Modifiers {
    pub(crate) const ALT: Self = Self(2);
    pub(crate) const SHIFT: Self = Self(4);

    pub(crate) fn for_key(key: KeyCode) -> Self {
        Self(
            MODIFIERS
                .iter()
                .find_map(|&(bit, _, left, right)| (key == left || key == right).then_some(bit))
                .unwrap_or_default(),
        )
    }

    pub(crate) fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub(crate) fn is_empty(self) -> bool {
        self.0 == 0
    }

    fn names(self) -> impl Iterator<Item = &'static str> {
        MODIFIERS
            .into_iter()
            .filter_map(move |(bit, name, _, _)| (self.0 & bit != 0).then_some(name))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Hotkey {
    pub(crate) modifiers: Modifiers,
    pub(crate) key: Option<KeyCode>,
}

impl Hotkey {
    pub(crate) const fn new(modifiers: Modifiers, key: Option<KeyCode>) -> Self {
        Self { modifiers, key }
    }

    pub(crate) const fn plain(key: KeyCode) -> Self {
        Self::new(Modifiers(0), Some(key))
    }

    pub(crate) fn is_ordinary_key(key: KeyCode) -> bool {
        key != KeyCode::KEY_RESERVED
            && Modifiers::for_key(key).is_empty()
            && format!("{key:?}").starts_with("KEY_")
    }

    pub(crate) fn config_value(self) -> String {
        self.format_with(|key| format!("{key:?}"))
    }

    fn format_with(self, key_name: impl FnOnce(KeyCode) -> String) -> String {
        self.modifiers
            .names()
            .map(str::to_owned)
            .chain(self.key.map(key_name))
            .collect::<Vec<_>>()
            .join("+")
    }
}

impl FromStr for Hotkey {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let mut result = Self::default();
        for part in value.split('+') {
            if result.key.is_some() {
                return Err(());
            }
            if let Some((bit, ..)) = MODIFIERS.into_iter().find(|(_, name, ..)| *name == part) {
                if result.modifiers.0 & bit != 0 {
                    return Err(());
                }
                result.modifiers.0 |= bit;
                continue;
            }
            let key = KeyCode::from_str(part).map_err(|_| ())?;
            if !part.starts_with("KEY_") || !Self::is_ordinary_key(key) {
                return Err(());
            }
            result.key = Some(key);
        }
        Ok(result)
    }
}

impl fmt::Display for Hotkey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.format_with(|key| {
            let name = format!("{key:?}");
            name.trim_start_matches("KEY_")
                .split('_')
                .map(|part| {
                    if part.len() <= 2 {
                        return part.to_owned();
                    }
                    let mut chars = part.chars();
                    chars
                        .next()
                        .into_iter()
                        .chain(chars.flat_map(char::to_lowercase))
                        .collect()
                })
                .collect::<Vec<_>>()
                .join(" ")
        }))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HotkeyField {
    Switch,
    Teach,
    AutoSwitch,
}

impl HotkeyField {
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Switch => "switch_key",
            Self::Teach => "teach_modifiers",
            Self::AutoSwitch => "auto_switch_hotkey",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RecordingRequest {
    pub(crate) field: HotkeyField,
    pub(crate) started_at: Instant,
    id: u64,
}

impl RecordingRequest {
    pub(crate) fn new(field: HotkeyField, started_at: Instant) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        Self {
            field,
            started_at,
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        }
    }
}

#[derive(Debug)]
pub(crate) enum RecordingUpdate {
    ReleaseKeys,
    Started,
    GrabFailed,
    Preview(Hotkey),
    ModifiersOnly,
    AwaitingModifiers,
    Applied(Hotkey),
    Cancelled,
    CancelledByUser,
    TimedOut,
    Conflict(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Hotkeys {
    pub(crate) switch: Hotkey,
    pub(crate) teach_modifiers: Modifiers,
    pub(crate) auto_switch: Hotkey,
}

impl Default for Hotkeys {
    fn default() -> Self {
        Self {
            switch: Hotkey::plain(KeyCode::KEY_PAUSE),
            teach_modifiers: Modifiers::SHIFT,
            auto_switch: Hotkey::new(Modifiers::ALT, Some(KeyCode::KEY_PAUSE)),
        }
    }
}

impl Hotkeys {
    pub(crate) fn teach(self) -> Hotkey {
        Hotkey::new(
            self.switch.modifiers.union(self.teach_modifiers),
            self.switch.key,
        )
    }

    pub(crate) fn get(self, field: HotkeyField) -> Hotkey {
        match field {
            HotkeyField::Switch => self.switch,
            HotkeyField::Teach => Hotkey::new(self.teach_modifiers, None),
            HotkeyField::AutoSwitch => self.auto_switch,
        }
    }

    pub(crate) fn with(self, field: HotkeyField, hotkey: Hotkey) -> Result<Self, String> {
        let mut result = self;
        match field {
            HotkeyField::Switch => result.switch = hotkey,
            HotkeyField::Teach => result.teach_modifiers = hotkey.modifiers,
            HotkeyField::AutoSwitch => result.auto_switch = hotkey,
        }
        result.validate()?;
        Ok(result)
    }

    pub(crate) fn validate(self) -> Result<(), String> {
        if self.switch == self.teach() {
            return Err(format!(
                "{} conflicts with {}",
                HotkeyField::Teach.key(),
                HotkeyField::Switch.key()
            ));
        }
        if self.auto_switch == self.switch || self.auto_switch == self.teach() {
            return Err(format!(
                "{} conflicts with Switch or Teach",
                HotkeyField::AutoSwitch.key()
            ));
        }
        Ok(())
    }
}
