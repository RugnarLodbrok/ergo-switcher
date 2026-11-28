use std::sync::Arc;
use std::time::Instant;

use evdev::KeyCode;

use crate::layout::Layout;
use crate::switch_rules::AutoSwitchKind;

#[derive(Default)]
pub(super) enum PendingSwitch {
    #[default]
    Idle,
    Manual {
        source: usize,
        original_key: Option<KeyCode>,
        is_learning: bool,
    },
    Auto {
        source: usize,
        target: Arc<Layout>,
        kind: AutoSwitchKind,
        triggered_at: Instant,
    },
}

impl PendingSwitch {
    pub(super) fn manual(source: usize, original_key: Option<KeyCode>, is_learning: bool) -> Self {
        Self::Manual {
            source,
            original_key,
            is_learning,
        }
    }

    pub(super) fn source(&self) -> Option<usize> {
        match self {
            Self::Idle => None,
            Self::Manual { source, .. } | Self::Auto { source, .. } => Some(*source),
        }
    }

    pub(super) fn is_none(&self) -> bool {
        self.source().is_none()
    }
    pub(super) fn is_some(&self) -> bool {
        self.source().is_some()
    }
    pub(super) fn is_auto(&self) -> bool {
        matches!(self, Self::Auto { .. })
    }
    #[cfg(test)]
    pub(super) fn is_dictionary(&self) -> bool {
        matches!(
            self,
            Self::Auto {
                kind: AutoSwitchKind::Dictionary,
                ..
            }
        )
    }
    pub(super) fn original_key(&self) -> Option<KeyCode> {
        match self {
            Self::Manual { original_key, .. } => *original_key,
            _ => None,
        }
    }

    pub(super) fn target(&self) -> Option<Arc<Layout>> {
        match self {
            Self::Auto { target, .. } => Some(target.clone()),
            _ => None,
        }
    }

    pub(super) fn cancel_auto(&mut self) {
        if self.is_auto() {
            self.cancel();
        }
    }

    pub(super) fn cancel_auto_kind(&mut self, kind: AutoSwitchKind) {
        if matches!(self, Self::Auto { kind: pending, .. } if *pending == kind) {
            self.cancel();
        }
    }

    pub(super) fn update_auto(
        &mut self,
        source: usize,
        target: Option<(Arc<Layout>, AutoSwitchKind)>,
        triggered_at: Instant,
    ) {
        if let Some((target, kind)) = target {
            *self = Self::Auto {
                source,
                target,
                kind,
                triggered_at,
            };
        } else {
            self.cancel_auto();
        }
    }

    pub(super) fn release_original_key(&mut self) {
        if let Self::Manual { original_key, .. } = self {
            *original_key = None;
        }
    }

    pub(super) fn cancel(&mut self) {
        *self = Self::Idle;
    }
}
