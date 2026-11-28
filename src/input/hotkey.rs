use evdev::KeyCode;

use crate::hotkeys::{Hotkey, Modifiers};

#[derive(Default)]
pub(super) struct HotkeyMatcher {
    seen: Modifiers,
    is_complete: bool,
    is_interrupted: bool,
}

impl HotkeyMatcher {
    pub(super) fn event(
        &mut self,
        key: KeyCode,
        value: i32,
        is_fresh: bool,
        before: Modifiers,
        held: Modifiers,
    ) -> Option<Hotkey> {
        let modifier = Modifiers::for_key(key);
        if modifier.is_empty() {
            if matches!(value, 1 | 2) && !held.is_empty() {
                self.is_interrupted = true;
            }
            return is_fresh.then_some(Hotkey::new(held, Some(key)));
        }
        if is_fresh {
            if before.is_empty() {
                *self = Self::default();
            } else if self.seen.is_empty() {
                // The gesture began before observation or was interrupted by a reset.
                self.is_interrupted = true;
            }
            let seen = self.seen.union(held);
            self.is_complete = held == seen || (seen == self.seen && self.is_complete);
            self.seen = seen;
        }
        if value != 0 || before.is_empty() || !held.is_empty() {
            return None;
        }
        let gesture = std::mem::take(self);
        (gesture.is_complete && !gesture.is_interrupted).then_some(Hotkey::new(gesture.seen, None))
    }
}
