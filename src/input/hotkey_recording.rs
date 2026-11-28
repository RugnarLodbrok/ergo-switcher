use std::time::{Duration, Instant};

use evdev::KeyCode;

use crate::hotkeys::{Hotkey, HotkeyField, Modifiers, RecordingRequest};

const INACTIVITY_TIMEOUT: Duration = Duration::from_secs(8);

pub(super) enum Capture {
    Preview(Hotkey),
    ModifiersOnly,
    AwaitingModifiers,
    Accept(Hotkey),
    Cancel,
}

pub(super) struct Recording {
    pub(super) request: RecordingRequest,
    pub(super) deadline: Instant,
    last_modifiers: Option<Modifiers>,
    is_waiting_for_release: bool,
}

impl Recording {
    pub(super) fn new(request: RecordingRequest, now: Instant) -> Self {
        Self {
            request,
            deadline: now + INACTIVITY_TIMEOUT,
            last_modifiers: None,
            is_waiting_for_release: false,
        }
    }

    pub(super) fn event(
        &mut self,
        key: KeyCode,
        value: i32,
        is_fresh: bool,
        held: Modifiers,
        is_all_released: bool,
        now: Instant,
    ) -> Option<Capture> {
        if is_fresh {
            self.deadline = self.deadline.max(now + INACTIVITY_TIMEOUT);
            if key == KeyCode::KEY_ESC {
                return Some(Capture::Cancel);
            }
        }
        if self.is_waiting_for_release {
            if value == 0 && is_all_released {
                self.is_waiting_for_release = false;
                return Some(Capture::AwaitingModifiers);
            }
            return None;
        }
        if !Modifiers::for_key(key).is_empty() {
            if is_fresh && self.last_modifiers.replace(held) != Some(held) {
                return Some(Capture::Preview(Hotkey::new(held, None)));
            }
            if value == 0 && held.is_empty() {
                return self
                    .last_modifiers
                    .map(|mods| Capture::Accept(Hotkey::new(mods, None)));
            }
        } else if is_fresh {
            if self.request.field == HotkeyField::Teach {
                self.last_modifiers = None;
                self.is_waiting_for_release = true;
                return Some(Capture::ModifiersOnly);
            } else if Hotkey::is_ordinary_key(key) {
                return Some(Capture::Accept(Hotkey::new(held, Some(key))));
            }
        }
        None
    }
}
