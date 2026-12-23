use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Instant;

use agent_host::HostFrame;

use super::External;
use super::typing::Typing;

pub(super) enum Event {
    Input(Vec<u8>),
    InputClosed,
    External(External),
    Host(HostFrame),
    HostClosed,
}

/// An event and when it was read, which can be long before it is handled:
/// drawing what is queued ahead of it takes as long as the terminal does.
pub(super) struct Stamped {
    pub(super) at: Instant,
    pub(super) event: Event,
}

/// The client has ended, so nothing more needs reading.
#[derive(Debug)]
pub(super) struct Ignored;

/// The only way to the client's queue. Each event is sent as soon as it is
/// read, because sending is what stamps it.
#[derive(Clone)]
pub(super) struct Events(Sender<Stamped>);

pub(super) fn channel() -> (Events, Receiver<Stamped>) {
    let (events, heard) = mpsc::channel();
    (Events(events), heard)
}

impl Events {
    pub(super) fn send(&self, event: Event) -> Result<(), Ignored> {
        self.queue(Stamped {
            at: Instant::now(),
            event,
        })
    }

    #[cfg(test)]
    pub(super) fn send_read_at(&self, at: Instant, event: Event) {
        self.queue(Stamped { at, event }).expect("a receiver");
    }

    fn queue(&self, stamped: Stamped) -> Result<(), Ignored> {
        self.0.send(stamped).map_err(|_| Ignored)
    }
}

pub(super) enum Next {
    /// Bytes held back whose deadline passed with nothing queued.
    Due(Vec<u8>),
    /// `due` was held back until before `heard` was read, so it is typed
    /// first.
    Heard {
        due: Vec<u8>,
        heard: Stamped,
    },
    Closed,
}

impl Next {
    /// `now` only decides how long to wait. A receive with no time left still
    /// returns a queued event, and whether held bytes were due before it is
    /// judged by when it was read, so a slow terminal can't split a key and
    /// output that keeps coming can't hold a lone Esc back.
    pub(super) fn of(typing: &mut Typing, queue: &Receiver<Stamped>, now: Instant) -> Self {
        let received = match typing.deadline() {
            None => queue.recv().map_err(|_| Self::Closed),
            Some(deadline) => queue
                .recv_timeout(deadline.saturating_duration_since(now))
                .map_err(|e| match e {
                    RecvTimeoutError::Timeout => Self::Due(typing.take_due(deadline.max(now))),
                    RecvTimeoutError::Disconnected => Self::Closed,
                }),
        };
        match received {
            Ok(heard) => Self::Heard {
                due: typing.take_due(heard.at),
                heard,
            },
            Err(next) => next,
        }
    }
}
