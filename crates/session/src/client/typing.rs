use std::time::{Duration, Instant};

use super::detach::{DetachKey, Scanned, Scanner};

/// How long a held byte that may start the detach key waits for the rest of
/// it, which is also how long a lone Esc is held back. Esc must feel immediate
/// in the program it is typed into, so this can't grow to suit slower input.
pub(super) const HELD_KEY_WAIT: Duration = Duration::from_millis(50);

/// The longest a bracketed paste is taken for one without its end, in
/// time. Past it the detach key works again, and nothing is said.
pub(super) const PASTE_WINDOW: Duration = Duration::from_secs(10);

/// What is typed, scanned for the detach key, and when to give up on the
/// rest of a key or a paste. Only typing moves those times, so output that
/// keeps coming can't put them off.
pub(super) struct Typing {
    scanner: Scanner,
    holding_since: Option<Instant>,
    paste_since: Option<Instant>,
}

impl Typing {
    pub(super) fn new(detach: Option<DetachKey>) -> Self {
        Self {
            scanner: Scanner::new(detach),
            holding_since: None,
            paste_since: None,
        }
    }

    /// `at` is when `bytes` were read, not when they are handled.
    pub(super) fn feed(&mut self, bytes: &[u8], at: Instant) -> Scanned {
        let scanned = self.scanner.feed(bytes);
        self.holding_since = self.scanner.holding().then_some(at);
        self.paste_since = self
            .scanner
            .pasting()
            .then(|| self.paste_since.unwrap_or(at));
        scanned
    }

    fn held_until(&self) -> Option<Instant> {
        self.holding_since.map(|since| since + HELD_KEY_WAIT)
    }

    fn paste_until(&self) -> Option<Instant> {
        self.paste_since.map(|since| since + PASTE_WINDOW)
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        [self.held_until(), self.paste_until()]
            .into_iter()
            .flatten()
            .min()
    }

    /// The held bytes to type because their deadline has passed by `now`. No
    /// deadline is at or before `now` afterwards.
    pub(super) fn take_due(&mut self, now: Instant) -> Vec<u8> {
        let mut due = Vec::new();
        if self.held_until().is_some_and(|until| now >= until) {
            self.holding_since = None;
            due.extend(self.scanner.flush());
        }
        if self.paste_until().is_some_and(|until| now >= until) {
            self.holding_since = None;
            self.paste_since = None;
            due.extend(self.scanner.abandon_paste());
        }
        due
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INSTANT: Duration = Duration::from_nanos(1);

    fn typing() -> Typing {
        Typing::new(Some(DetachKey::standard()))
    }

    #[test]
    fn a_held_key_is_due_once_its_wait_has_passed_and_not_before() {
        let t0 = Instant::now();
        let mut typing = typing();
        assert_eq!(typing.feed(b"\x1b", t0), Scanned::default());
        assert_eq!(typing.deadline(), Some(t0 + HELD_KEY_WAIT));
        assert_eq!(
            typing.take_due(t0 + HELD_KEY_WAIT.saturating_sub(INSTANT)),
            b""
        );
        assert_eq!(typing.take_due(t0 + HELD_KEY_WAIT), b"\x1b");
        assert_eq!(typing.deadline(), None);
    }

    #[test]
    fn a_key_completed_before_its_deadline_leaves_nothing_due() {
        let t0 = Instant::now();
        let mut typing = typing();
        typing.feed(b"\x1b", t0);
        let scanned = typing.feed(b"x", t0 + INSTANT);
        assert_eq!(scanned.forward, b"\x1bx");
        assert_eq!(typing.deadline(), None);
    }

    #[test]
    fn a_paste_is_given_up_a_window_after_it_began_however_much_of_it_keeps_coming() {
        let t0 = Instant::now();
        let mut typing = typing();
        typing.feed(b"\x1b[200~one", t0);
        typing.feed(b"two", t0 + PASTE_WINDOW / 2);
        assert_eq!(typing.deadline(), Some(t0 + PASTE_WINDOW));

        typing.take_due(t0 + PASTE_WINDOW.saturating_sub(INSTANT));
        assert!(
            !typing
                .feed(b"\x1c", t0 + PASTE_WINDOW.saturating_sub(INSTANT))
                .detach
        );

        typing.take_due(t0 + PASTE_WINDOW);
        assert_eq!(typing.deadline(), None);
        assert!(typing.feed(b"\x1c", t0 + PASTE_WINDOW).detach);
    }

    #[test]
    fn what_may_be_the_end_of_a_paste_is_kept_until_the_paste_is_given_up() {
        let t0 = Instant::now();
        let mut typing = typing();
        typing.feed(b"\x1b[200~text\x1b[20", t0);
        assert_eq!(typing.take_due(t0 + HELD_KEY_WAIT), b"");
        assert_eq!(typing.deadline(), Some(t0 + PASTE_WINDOW));
        assert_eq!(typing.take_due(t0 + PASTE_WINDOW), b"\x1b[20");
    }

    #[test]
    fn a_paste_that_ends_has_no_deadline() {
        let t0 = Instant::now();
        let mut typing = typing();
        typing.feed(b"\x1b[200~text", t0);
        typing.feed(b"\x1b[201~", t0 + INSTANT);
        assert_eq!(typing.deadline(), None);
    }
}
