//! What a transcript is read for, and what the answer does to an activity.
//! It is a module of its own so nothing else can build a [`Move`].

use std::time::SystemTime;

use super::{Activity, Answer, InterruptSignal, Origin, State, ToolId, TranscriptRef};
use crate::ports::Probe;

/// How many reports an activity had taken when a proof was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Revision(u64);

/// Proof that an activity was going when its transcript was about to be
/// read, and as of which report. Only an activity still at that report takes
/// what the read concluded, so a conclusion about an earlier turn can't
/// change a later one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Going {
    revision: Revision,
    after: SystemTime,
}

/// The same for an activity that was interrupted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stopped {
    revision: Revision,
    after: SystemTime,
}

/// The same for an activity that was going with questions of the agent's own
/// open, known to be about calls it is running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asking {
    going: Going,
    calls: OpenCalls,
}

/// A running call with a question known to be about it, asked at `since`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct OpenCall {
    id: ToolId,
    since: SystemTime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OpenCalls {
    first: OpenCall,
    rest: Vec<OpenCall>,
}

impl OpenCalls {
    fn of(calls: impl IntoIterator<Item = OpenCall>) -> Option<Self> {
        let mut calls = calls.into_iter();
        Some(Self {
            first: calls.next()?,
            rest: calls.collect(),
        })
    }

    fn iter(&self) -> impl Iterator<Item = &OpenCall> {
        std::iter::once(&self.first).chain(&self.rest)
    }
}

/// What a transcript is read to find out about an activity, with the proof
/// the answer is applied under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Standing {
    /// Whether the user has interrupted it.
    Going(Going),
    /// The same, and which of the calls its questions are about were let run.
    Asking(Asking),
    /// Whether it has carried on after all.
    Stopped(Stopped),
}

/// What an answer about a transcript does to the activity it was asked for.
/// Only [`Standing::moved_by`] makes one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Move {
    revision: Revision,
    turn: Turn,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Turn {
    /// The user interrupted it, by the record written at the time given.
    Interrupted(SystemTime),
    /// The user let these calls run.
    Allowed(OpenCalls),
    Resumed,
}

impl Standing {
    /// Records older than this say nothing about the activity as it stands.
    pub fn after(&self) -> SystemTime {
        match self {
            Self::Going(Going { after, .. })
            | Self::Asking(Asking {
                going: Going { after, .. },
                ..
            })
            | Self::Stopped(Stopped { after, .. }) => *after,
        }
    }

    /// The calls whose starts would show their questions were answered.
    pub fn calls(&self) -> impl Iterator<Item = &ToolId> {
        let calls = match self {
            Self::Asking(asking) => Some(&asking.calls),
            Self::Going(_) | Self::Stopped(_) => None,
        };
        calls.into_iter().flat_map(OpenCalls::iter).map(|c| &c.id)
    }

    /// How `probe` moves the activity this proves, if it does rather than
    /// confirms it. A start no later than its question doesn't answer it.
    pub fn moved_by(&self, probe: &Probe) -> Option<Move> {
        match (self, probe) {
            (
                Self::Going(Going { revision, .. })
                | Self::Asking(Asking {
                    going: Going { revision, .. },
                    ..
                }),
                Probe::Interrupted(_, at),
            ) => Some(Move {
                revision: *revision,
                turn: Turn::Interrupted(*at),
            }),
            (Self::Asking(Asking { going, calls }), Probe::Started(_, starts)) => {
                let let_run = calls
                    .iter()
                    .filter(|call| starts.of_call(&call.id).is_some_and(|at| at > call.since))
                    .cloned();
                Some(Move {
                    revision: going.revision,
                    turn: Turn::Allowed(OpenCalls::of(let_run)?),
                })
            }
            (Self::Stopped(proof), Probe::Going(_)) => Some(Move {
                revision: proof.revision,
                turn: Turn::Resumed,
            }),
            (Self::Going(_), Probe::Going(_) | Probe::Started(..))
            | (Self::Asking(_), Probe::Going(_))
            | (Self::Stopped(_), Probe::Interrupted(..) | Probe::Started(..))
            | (
                Self::Going(_) | Self::Asking(_) | Self::Stopped(_),
                Probe::Unchanged | Probe::Older(_) | Probe::NoTranscript,
            ) => None,
        }
    }
}

impl Activity {
    fn going(&self) -> Option<Going> {
        self.state.is_going().then_some(Going {
            revision: Revision(self.events),
            after: self.since,
        })
    }

    fn asking(&self) -> Option<Asking> {
        let going = self.going()?;
        let running = self.running_by(&Origin::Main, &self.state);
        let calls = self
            .asks
            .iter()
            .filter(|ask| ask.asker == Origin::Main)
            .filter_map(|ask| match &ask.answered_by {
                Answer::ToolEnding(id) => running.iter().any(|t| t.id == *id).then(|| OpenCall {
                    id: id.clone(),
                    since: ask.since,
                }),
                Answer::PerhapsEnding(_) | Answer::AnyTool => None,
            });
        Some(Asking {
            going,
            calls: OpenCalls::of(calls)?,
        })
    }

    fn stopped(&self) -> Option<Stopped> {
        matches!(self.state, State::Interrupted).then_some(Stopped {
            revision: Revision(self.events),
            after: self.since,
        })
    }

    pub(super) fn standing(&self) -> Option<Standing> {
        self.asking()
            .map(Standing::Asking)
            .or_else(|| self.going().map(Standing::Going))
            .or_else(|| self.stopped().map(Standing::Stopped))
    }

    /// The transcript worth reading and what for, while there is something
    /// only it can show. There is nothing for a harness that sends events.
    pub fn probeable(&self) -> Option<(&TranscriptRef, Standing)> {
        match self.interrupts {
            InterruptSignal::Reported => None,
            InterruptSignal::Transcript => self.transcript.as_ref().zip(self.standing()),
        }
    }

    /// What a read of its transcript moved it to. Reports and applied moves
    /// are counted, so an activity still at the count of the proof behind `to`
    /// has had none since. Any other activity is returned as it was. An
    /// interrupt counts from when its record was written.
    #[must_use]
    pub fn moved(mut self, to: &Move, now: SystemTime) -> Self {
        if to.revision != Revision(self.events) {
            return self;
        }
        match &to.turn {
            Turn::Interrupted(at) => {
                self.keep_background();
                self.state = State::Interrupted;
                self.since = *at;
            }
            Turn::Allowed(calls) => self
                .asks
                .retain(|ask| match (&ask.asker, &ask.answered_by) {
                    (Origin::Main, Answer::ToolEnding(id)) => !calls
                        .iter()
                        .any(|call| call.id == *id && call.since == ask.since),
                    (Origin::Main, Answer::PerhapsEnding(_) | Answer::AnyTool)
                    | (Origin::Subagent(_), _) => true,
                }),
            Turn::Resumed => {
                self.state = State::Working { tools: Vec::new() };
                self.since = now;
            }
        }
        self.events += 1;
        self
    }
}
