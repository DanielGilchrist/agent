use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_secs(10);

/// The terminal's bell, rung at most once every [`EVERY`].
#[derive(Debug, Default)]
pub struct Bell {
    last: Option<Instant>,
    due: Option<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ring;

impl Bell {
    pub fn queue(&mut self, now: Instant) {
        self.due = self
            .due
            .or_else(|| Some(self.last.map_or(now, |at| at + EVERY)));
    }

    pub fn take_due(&mut self, now: Instant) -> Option<Ring> {
        self.due.take_if(|due| now >= *due)?;
        self.last = Some(now);
        Some(Ring)
    }
}
