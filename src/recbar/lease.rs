// The selector needs a bar before SESSION exists, and the session is briefly
// absent between pressing Record and starting the recorder. Track the whole
// use, not just SESSION. Never reuse a handle that is on its way out.
pub(super) struct Lease {
    generation: u64,
    wanted: bool,
    closing: bool,
}

impl Lease {
    pub(super) const fn new() -> Self {
        Self {
            generation: 0,
            wanted: false,
            closing: false,
        }
    }

    // A close already sent to the event loop cannot be revoked. Its callback
    // will request a replacement if this selection still needs one.
    pub(super) fn acquire(&mut self) -> bool {
        self.generation = self.generation.wrapping_add(1);
        self.wanted = true;
        !self.closing
    }

    pub(super) fn idle(&mut self) -> u64 {
        self.wanted = false;
        self.generation
    }

    pub(super) fn retire(&mut self, ticket: u64) -> bool {
        if self.closing || self.wanted || self.generation != ticket {
            return false;
        }
        self.closing = true;
        true
    }

    pub(super) fn closed(&mut self) -> bool {
        let reopen = self.closing && self.wanted;
        self.closing = false;
        reopen
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_timeout_cannot_close_a_selector_or_shorten_the_next_grace_period() {
        let mut bar = Lease::new();
        assert!(bar.acquire());
        let old = bar.idle();
        assert!(bar.acquire());
        assert!(!bar.retire(old));
        let current = bar.idle();
        assert!(!bar.retire(old));
        assert!(bar.retire(current));
        assert!(!bar.retire(current));
        assert!(!bar.closed());
        assert!(bar.acquire());
    }

    #[test]
    fn racing_selection_reopens_only_after_retirement() {
        let mut bar = Lease::new();
        assert!(bar.acquire());
        let old = bar.idle();
        assert!(bar.retire(old));
        assert!(!bar.acquire());
        assert!(bar.closed());
        assert!(!bar.closed());
        assert!(!bar.retire(old));
    }

    #[test]
    fn cancelled_selection_does_not_resurrect_a_retiring_bar() {
        let mut bar = Lease::new();
        assert!(bar.acquire());
        let old = bar.idle();
        assert!(bar.retire(old));
        assert!(!bar.acquire());
        bar.idle();
        assert!(!bar.closed());
        assert!(bar.acquire());
    }
}
