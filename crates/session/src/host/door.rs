use std::time::{Duration, Instant};

/// A client kept at the door, with what it sent since.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Waiting<T, C> {
    pub client: T,
    /// Oldest first, to be handled once the client is seated.
    pub sent: Vec<C>,
}

impl<T, C> Waiting<T, C> {
    fn new(client: T) -> Self {
        Self {
            client,
            sent: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Update {
    Drawing,
    Finished,
}

/// Keeps clients out while a synchronized update is drawn, so none is shown
/// half a frame. Everyone who arrives during one update shares the deadline
/// of whoever came first.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Door<T, C> {
    Open,
    Held {
        until: Instant,
        first: Waiting<T, C>,
        rest: Vec<Waiting<T, C>>,
    },
}

impl<T, C> Door<T, C> {
    /// Gives `client` back to be seated now, or holds it, for at most `hold`
    /// when it is the first at the door.
    pub(super) fn arrive(
        &mut self,
        client: T,
        update: Update,
        now: Instant,
        hold: Duration,
    ) -> Option<T> {
        match update {
            Update::Finished => return Some(client),
            Update::Drawing => {}
        }
        let waiting = Waiting::new(client);
        match self {
            Self::Open => {
                *self = Self::Held {
                    until: now + hold,
                    first: waiting,
                    rest: Vec::new(),
                };
            }
            Self::Held { rest, .. } => rest.push(waiting),
        }
        None
    }

    /// Keeps `command` for the client `from` picks out, and drops it when no
    /// such client waits.
    pub(super) fn queue(&mut self, from: impl Fn(&T) -> bool, command: C) {
        let Self::Held { first, rest, .. } = self else {
            return;
        };
        if let Some(waiting) = std::iter::once(first)
            .chain(rest)
            .find(|waiting| from(&waiting.client))
        {
            waiting.sent.push(command);
        }
    }

    pub(super) fn leave(&mut self, gone: impl Fn(&T) -> bool) {
        let Self::Held { first, rest, .. } = self else {
            return;
        };
        rest.retain(|waiting| !gone(&waiting.client));
        if !gone(&first.client) {
            return;
        }
        if rest.is_empty() {
            *self = Self::Open;
        } else {
            *first = rest.remove(0);
        }
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        match self {
            Self::Open => None,
            Self::Held { until, .. } => Some(*until),
        }
    }

    /// Lets everyone in, in the order they arrived, once the update has
    /// finished or the deadline has come.
    pub(super) fn settle(&mut self, update: Update, now: Instant) -> Vec<Waiting<T, C>> {
        match (update, self.deadline()) {
            (Update::Drawing, Some(until)) if now < until => return Vec::new(),
            (Update::Drawing | Update::Finished, _) => {}
        }
        match std::mem::replace(self, Self::Open) {
            Self::Open => Vec::new(),
            Self::Held { first, rest, .. } => std::iter::once(first).chain(rest).collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOLD: Duration = Duration::from_millis(100);
    const JUST_UNDER_HOLD: Duration = Duration::from_nanos(99_999_999);

    fn names(let_in: &[Waiting<&'static str, u8>]) -> Vec<&'static str> {
        let_in.iter().map(|waiting| waiting.client).collect()
    }

    fn hold(door: &mut Door<&'static str, u8>, client: &'static str, now: Instant) {
        assert_eq!(door.arrive(client, Update::Drawing, now, HOLD), None);
    }

    #[test]
    fn a_client_is_held_while_the_update_is_drawn() {
        let start = Instant::now();
        let mut door: Door<&str, u8> = Door::Open;
        hold(&mut door, "a", start);
        let let_in = door.settle(Update::Drawing, start);
        assert_eq!(names(&let_in), Vec::<&str>::new());
        assert_eq!(door.deadline(), Some(start + HOLD));
    }

    #[test]
    fn a_client_is_let_in_by_the_first_settle_that_sees_the_update_finished() {
        let start = Instant::now();
        let mut door: Door<&str, u8> = Door::Open;
        hold(&mut door, "a", start);
        assert_eq!(names(&door.settle(Update::Finished, start)), ["a"]);
        assert_eq!(door, Door::Open);
    }

    #[test]
    fn a_client_is_let_in_at_exactly_the_deadline_while_still_drawing() {
        let start = Instant::now();
        let mut door: Door<&str, u8> = Door::Open;
        hold(&mut door, "a", start);
        let early = door.settle(Update::Drawing, start + JUST_UNDER_HOLD);
        assert_eq!(names(&early), Vec::<&str>::new());
        assert_eq!(names(&door.settle(Update::Drawing, start + HOLD)), ["a"]);
        assert_eq!(door.deadline(), None);
    }

    #[test]
    fn a_client_that_arrives_outside_an_update_is_not_held() {
        let mut door: Door<&str, u8> = Door::Open;
        let seated = door.arrive("a", Update::Finished, Instant::now(), HOLD);
        assert_eq!(seated, Some("a"));
        assert_eq!(door, Door::Open);
    }

    #[test]
    fn a_second_client_shares_the_deadline_of_the_first() {
        let start = Instant::now();
        let mut door: Door<&str, u8> = Door::Open;
        hold(&mut door, "a", start);
        hold(&mut door, "b", start + HOLD / 2);
        let let_in = door.settle(Update::Drawing, start + HOLD);
        assert_eq!(names(&let_in), ["a", "b"]);
    }

    #[test]
    fn commands_sent_while_held_come_with_their_client_in_order() {
        let mut door: Door<&str, u8> = Door::Open;
        let now = Instant::now();
        hold(&mut door, "a", now);
        hold(&mut door, "b", now);
        door.queue(|client| *client == "b", 1);
        door.queue(|client| *client == "a", 2);
        door.queue(|client| *client == "b", 3);
        door.queue(|client| *client == "stranger", 4);
        let waiting = |client, sent| Waiting { client, sent };
        assert_eq!(
            door.settle(Update::Finished, now),
            [waiting("a", vec![2]), waiting("b", vec![1, 3])]
        );
    }

    #[test]
    fn a_client_that_leaves_does_not_shorten_the_hold_of_the_next_one() {
        let start = Instant::now();
        let mut door: Door<&str, u8> = Door::Open;
        hold(&mut door, "a", start);
        door.leave(|client| *client == "a");
        assert_eq!(door.deadline(), None);
        let later = start + HOLD / 2;
        hold(&mut door, "b", later);
        let early = door.settle(Update::Drawing, start + HOLD);
        assert_eq!(names(&early), Vec::<&str>::new());
        assert_eq!(names(&door.settle(Update::Drawing, later + HOLD)), ["b"]);
    }

    #[test]
    fn the_first_client_leaving_keeps_the_others_waiting_in_order() {
        let start = Instant::now();
        let mut door: Door<&str, u8> = Door::Open;
        for client in ["a", "b", "c", "d"] {
            hold(&mut door, client, start);
        }
        door.leave(|client| *client == "a");
        door.leave(|client| *client == "c");
        assert_eq!(door.deadline(), Some(start + HOLD));
        assert_eq!(names(&door.settle(Update::Finished, start)), ["b", "d"]);
    }
}
