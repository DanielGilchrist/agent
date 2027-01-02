//! The log of an activity, built from a transcript record by record. A
//! harness says what each record is, and this says how the turn stands.

use std::time::{Duration, SystemTime};

use agent_core::activity::TranscriptRef;
use agent_core::transcript::{
    ActivityDetail, ActivityMark, Asked, Call, CallKind, CallState, Log, LogEntry, Outcome,
    Progress, Question, TranscriptSpeaker, TranscriptTurn,
};

use crate::kit::text::{LOG_ENTRIES, LONG, OUTPUT, SAID, clip, excerpt, summary_of};
use crate::kit::time::elapsed;

/// How a turn ended, if it did.
#[derive(Debug, Default)]
enum End {
    #[default]
    Open,
    /// The agent's last message called nothing. The turn is over if it said
    /// anything, once no call of the turn runs.
    Answered,
    /// The harness says the turn is over, whatever its calls say.
    Finished,
    Failed(String),
    Interrupted,
}

#[derive(Default)]
struct Turn {
    end: End,
    /// The first entry of the turn.
    start: usize,
    last_heard: Option<SystemTime>,
    said: Option<String>,
    questions: Vec<(usize, Vec<Question>)>,
}

#[derive(Default)]
pub(crate) struct LogBuilder {
    pub(crate) model: Option<String>,
    prompt: Option<String>,
    mark: Option<ActivityMark>,
    started: Option<SystemTime>,
    last_heard: Option<SystemTime>,
    entries: Vec<LogEntry>,
    turn: Turn,
}

impl LogBuilder {
    pub(crate) fn heard(&mut self, at: Option<SystemTime>) {
        self.started = self.started.or(at);
        self.last_heard = self.last_heard.max(at);
        self.turn.last_heard = self.turn.last_heard.max(at);
    }

    /// Starts a turn. The log keeps the prompt and mark of the first that has one.
    pub(crate) fn prompted(&mut self, prompt: Option<String>, mark: Option<ActivityMark>) {
        self.prompt = self.prompt.take().or(prompt);
        self.mark = self.mark.take().or(mark);
        self.turn = Turn {
            start: self.entries.len(),
            ..Turn::default()
        };
    }

    /// The agent's last message called something.
    pub(crate) fn calling(&mut self) {
        self.end_unless_cut_short(End::Open);
    }

    /// The agent's last message called nothing.
    pub(crate) fn answered(&mut self) {
        self.end_unless_cut_short(End::Answered);
    }

    pub(crate) fn finished(&mut self) {
        self.end_unless_cut_short(End::Finished);
    }

    pub(crate) fn failed(&mut self, reason: String) {
        if !matches!(self.turn.end, End::Interrupted) {
            self.turn.end = End::Failed(reason);
        }
    }

    pub(crate) fn interrupted(&mut self) {
        self.turn.end = End::Interrupted;
    }

    /// The turn goes on, whatever had ended it.
    pub(crate) fn resumed(&mut self) {
        self.turn.end = End::Open;
    }

    fn end_unless_cut_short(&mut self, end: End) {
        if !matches!(self.turn.end, End::Failed(_) | End::Interrupted) {
            self.turn.end = end;
        }
    }

    pub(crate) fn said(&mut self, text: &str, at: Option<SystemTime>) {
        if text.trim().is_empty() {
            return;
        }
        self.turn.said = Some(clip(text, LONG));
        self.entries.push(LogEntry::Said {
            text: clip(text, SAID),
            at,
        });
    }

    /// `questions` is only read for a call that asks the user.
    pub(crate) fn called(&mut self, call: Call, questions: impl FnOnce() -> Vec<Question>) {
        if call.kind == CallKind::Ask {
            self.turn.questions.push((self.entries.len(), questions()));
        }
        self.entries.push(LogEntry::Called(Box::new(call)));
    }

    /// The newest call with this id, of any turn.
    pub(crate) fn call(&mut self, id: &str) -> Option<&mut Call> {
        calls(&mut self.entries)
            .rev()
            .find(|call| call.id.as_str() == id)
    }

    /// The first call of the newest turn that still runs.
    pub(crate) fn next_open(&mut self) -> Option<&mut Call> {
        calls(&mut self.entries[self.turn.start..]).find(|call| call.state == CallState::Running)
    }

    pub(crate) fn detail(mut self, transcript: TranscriptRef) -> ActivityDetail {
        let turn = self.turn;
        let outcome = match turn.end {
            End::Interrupted => Outcome::Stopped {
                reason: "interrupted".into(),
            },
            End::Failed(reason) => Outcome::Stopped { reason },
            End::Open => Outcome::Running,
            End::Answered
                if turn.said.is_none()
                    || self.entries[turn.start..]
                        .iter()
                        .any(|entry| running(entry).is_some()) =>
            {
                Outcome::Running
            }
            End::Answered | End::Finished => Outcome::Finished { report: turn.said },
        };
        let progress = match outcome {
            Outcome::Stopped { .. } => Progress::Stopped,
            Outcome::Finished { .. } => Progress::Finished {
                took: elapsed(self.started, turn.last_heard.and(self.last_heard)),
            },
            Outcome::Running => Progress::Running {
                asked: turn.questions.into_iter().find_map(|(at, questions)| {
                    let call = running(&self.entries[at])?.id.clone();
                    Some(Asked { call, questions })
                }),
            },
        };
        let older = self.entries.len().saturating_sub(LOG_ENTRIES);
        self.entries.drain(..older);
        ActivityDetail {
            log: Log {
                prompt: self.prompt,
                log: self.entries,
                transcript,
                outcome,
                model: self.model,
                started: self.started,
                last_heard: self.last_heard,
                truncated: older > 0,
            },
            mark: self.mark,
            progress,
        }
    }
}

fn calls(entries: &mut [LogEntry]) -> impl DoubleEndedIterator<Item = &mut Call> {
    entries.iter_mut().filter_map(|entry| match entry {
        LogEntry::Called(call) => Some(call.as_mut()),
        LogEntry::Said { .. } | LogEntry::Queued { .. } | LogEntry::Compacted => None,
    })
}

fn running(entry: &LogEntry) -> Option<&Call> {
    match entry {
        LogEntry::Called(call) if call.state == CallState::Running => Some(call),
        _ => None,
    }
}

/// A call's state and output once it is over.
pub(crate) fn done(output: &str, took: Option<Duration>) -> (CallState, String) {
    let summary = summary_of(output);
    (CallState::Done { summary, took }, clip(output, OUTPUT))
}

/// A call's state and output once it has failed.
pub(crate) fn failed(output: &str, took: Option<Duration>) -> (CallState, String) {
    let state = CallState::Failed {
        code: None,
        excerpt: excerpt(output),
        took,
    };
    (state, clip(output, OUTPUT))
}

/// What one side said in a conversation, unless it is blank.
pub(crate) fn spoken(speaker: TranscriptSpeaker, text: &str) -> Option<TranscriptTurn> {
    let text = text.trim();
    (!text.is_empty()).then(|| TranscriptTurn {
        speaker,
        text: text.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
    }

    fn read(times: &[u64], replies: &[u64]) -> ActivityDetail {
        let mut log = LogBuilder::default();
        for seconds in times {
            log.heard(Some(at(*seconds)));
        }
        log.prompted(None, None);
        for seconds in replies {
            log.heard(Some(at(*seconds)));
        }
        log.finished();
        log.detail(TranscriptRef::new("/t"))
    }

    #[test]
    fn last_heard_is_the_latest_time_in_whatever_order_they_come() {
        let mut log = LogBuilder::default();
        for time in [Some(at(5)), Some(at(9)), Some(at(7)), None] {
            log.heard(time);
        }
        let log = log.detail(TranscriptRef::new("/t")).log;
        assert_eq!((log.started, log.last_heard), (Some(at(5)), Some(at(9))));
    }

    #[test]
    fn a_turn_took_no_known_time_when_only_its_prompt_has_one() {
        let took = |times: &[u64], replies: &[u64]| read(times, replies).progress;
        assert_eq!(took(&[5], &[]), Progress::Finished { took: None });
        assert_eq!(
            took(&[5], &[9]),
            Progress::Finished {
                took: Some(Duration::from_secs(4))
            }
        );
    }

    #[test]
    fn a_failed_turn_ends_as_failed_unless_the_agent_goes_on() {
        let mut log = LogBuilder::default();
        log.failed("no credit".into());
        log.finished();
        assert!(matches!(&log.turn.end, End::Failed(reason) if reason == "no credit"));
        log.resumed();
        log.finished();
        assert!(matches!(log.turn.end, End::Finished));
    }
}
