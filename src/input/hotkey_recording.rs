use std::time::{Duration, Instant};

use evdev::KeyCode;

use crate::hotkeys::{Hotkey, HotkeyField, Modifiers, RecordingRequest};

const INACTIVITY_TIMEOUT: Duration = Duration::from_secs(8);
const RELEASE_TIMEOUT: Duration = Duration::from_secs(8);

pub(super) enum Phase {
    Waiting,
    Grabbing,
    Active(Instant),
}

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
    pub(super) phase: Phase,
    last_modifiers: Option<Modifiers>,
    is_waiting_for_release: bool,
}

impl Recording {
    pub(super) fn new(request: RecordingRequest) -> Self {
        Self {
            request,
            deadline: request.started_at + RELEASE_TIMEOUT,
            phase: Phase::Waiting,
            last_modifiers: None,
            is_waiting_for_release: false,
        }
    }

    pub(super) fn activate(&mut self, now: Instant) {
        self.phase = Phase::Active(now);
        self.deadline = now + INACTIVITY_TIMEOUT;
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
