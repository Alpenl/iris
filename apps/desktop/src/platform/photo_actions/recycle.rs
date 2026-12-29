//! A single Shell operation may never use an earlier approval for a
//! different item, a retry, or a fallback after an error.
use std::cell::Cell;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Fresh,
    Checking,
    Allowed,
    Recycled,
    Refused,
}

#[derive(Default)]
pub(super) struct Recycle {
    phase: Cell<Phase>,
}

impl Recycle {
    pub(super) fn refuse(&self) {
        self.phase.set(Phase::Refused);
    }

    pub(super) fn begin(&self, recycling: bool, current: impl FnOnce() -> bool) -> bool {
        // Looking up an IShellItem can reenter the STA. Accept the result
        // only if no callback invalidated it while it was being checked.
        if self.phase.replace(Phase::Checking) != Phase::Fresh
            || !recycling
            || !current()
            || self.phase.get() != Phase::Checking
        {
            self.refuse();
            return false;
        }
        self.phase.set(Phase::Allowed);
        true
    }

    pub(super) fn result(&self, successful: bool, has_recycled_item: bool) {
        if self.phase.get() == Phase::Allowed && successful && has_recycled_item {
            self.phase.set(Phase::Recycled);
        } else {
            self.refuse();
        }
    }

    pub(super) fn confirmed(&self) -> bool {
        self.phase.get() == Phase::Recycled
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_downgrade_after_unsupported_volume_wrong_item_or_shell_error() {
        let unsupported = Recycle::default();
        assert!(!unsupported.begin(false, || panic!("no recycle flag")));
        for guard in [unsupported, Recycle::default()] {
            assert!(!guard.begin(true, || false));
            assert!(!guard.begin(true, || true));
            guard.result(true, true);
            assert!(!guard.confirmed());
        }
        for (ok, item) in [(false, true), (true, false), (false, false)] {
            let guard = Recycle::default();
            assert!(guard.begin(true, || true));
            guard.result(ok, item);
            assert!(!guard.confirmed());
            assert!(!guard.begin(true, || true));
        }
    }

    #[test]
    fn a_second_or_reentrant_callback_cannot_reuse_an_approval() {
        let guard = Recycle::default();
        assert!(!guard.begin(true, || {
            assert!(!guard.begin(true, || true));
            true
        }));
        let guard = Recycle::default();
        assert!(guard.begin(true, || true));
        assert!(!guard.confirmed());
        guard.result(true, true);
        assert!(guard.confirmed());
        assert!(!guard.begin(true, || true));
        assert!(!guard.confirmed());
    }
}
