use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use crate::activity::{AgentId, ToolId, TranscriptRef};
use crate::names::GivenTitle;

/// What a background command has printed, as far as its harness can say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandOutput {
    /// The harness has no record of where the command writes.
    Unlocated,
    /// The harness hasn't finished looking for where the command writes, and
    /// will go on when asked again.
    Searching,
    /// Where it writes is known and nothing is there any more.
    Gone,
    /// It has written nothing yet.
    Empty,
    Tail(OutputTail),
}

impl CommandOutput {
    pub fn of(text: String, cut: Cut) -> Self {
        OutputTail::new(text, cut).map_or(Self::Empty, Self::Tail)
    }

    /// With the time the output last changed, when there is output.
    #[must_use]
    pub fn changed_at(self, at: SystemTime) -> Self {
        match self {
            Self::Tail(tail) => Self::Tail(OutputTail {
                changed: Some(at),
                ..tail
            }),
            other => other,
        }
    }
}

/// How much of what a command printed a text is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cut {
    /// All of it.
    Whole,
    /// What was read of its last `bytes`, starting at byte `from` of the file.
    /// The partial line they start with is left out, unless they hold no line
    /// break before their end.
    Last { bytes: u64, from: u64 },
}

/// The end of a command's output. Its bytes are the command's own and may
/// hold terminal escapes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputTail {
    text: String,
    cut: Cut,
    changed: Option<SystemTime>,
}

impl OutputTail {
    /// `None` for no text, which is no output.
    pub fn new(text: String, cut: Cut) -> Option<Self> {
        (!text.is_empty()).then_some(Self {
            text,
            cut,
            changed: None,
        })
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn cut(&self) -> Cut {
        self.cut
    }

    /// When the output last changed, if the harness knows.
    pub fn changed(&self) -> Option<SystemTime> {
        self.changed
    }

    /// Where in the file the text starts.
    pub fn from(&self) -> u64 {
        match self.cut {
            Cut::Whole => 0,
            Cut::Last { from, .. } => from,
        }
    }
}

/// Whether a log ends with the report `said` is the whole of: the agent's
/// last step was saying it, not an older line followed by calls.
pub fn ends_with_report(log: &[LogEntry], said: &str) -> bool {
    matches!(log.last(), Some(LogEntry::Said { text, .. }) if said.starts_with(text.as_str()))
}

/// Which activity a [`ActivityDetail`] is, as the harness tells activities apart. A new
/// prompt makes a new mark.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityMark(String);

impl ActivityMark {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }
}

/// An agent's current activity: its log, and what only the agent itself has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptSpeaker {
    User,
    Assistant,
}

impl TranscriptSpeaker {
    pub fn heading(self) -> &'static str {
        match self {
            Self::User => "User",
            Self::Assistant => "Assistant",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptTurn {
    pub speaker: TranscriptSpeaker,
    pub text: String,
}

/// Non-empty sequence of recent conversation turns from a harness transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationHistory {
    turns: Vec<TranscriptTurn>,
    truncated: bool,
}

impl ConversationHistory {
    pub fn new(turns: Vec<TranscriptTurn>, truncated: bool) -> Option<Self> {
        let turns: Vec<_> = turns
            .into_iter()
            .filter_map(|mut turn| {
                let trimmed = turn.text.trim();
                if trimmed.is_empty() {
                    return None;
                }
                if trimmed.len() != turn.text.len() {
                    turn.text = trimmed.to_owned();
                }
                Some(turn)
            })
            .collect();
        (!turns.is_empty()).then_some(Self { turns, truncated })
    }

    pub fn turns(&self) -> &[TranscriptTurn] {
        &self.turns
    }

    pub fn truncated(&self) -> bool {
        self.truncated
    }

    pub fn approx_tokens(&self) -> usize {
        let chars: usize = self.turns.iter().map(|t| t.text.chars().count()).sum();
        chars.div_ceil(4)
    }

    pub fn first_user(&self) -> Option<&str> {
        self.turns
            .iter()
            .find(|t| t.speaker == TranscriptSpeaker::User)
            .map(|t| t.text.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityDetail {
    pub log: Log,
    /// Which activity it is, when the harness could tell.
    pub mark: Option<ActivityMark>,
    pub progress: Progress,
}

/// How far an activity got, with what only that stage has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    /// Still going, and waiting on the user's answer if it asked.
    Running { asked: Option<Asked> },
    /// The harness says it ended, and how long it took.
    Finished { took: Option<Duration> },
    /// The transcript ends because the API gave up on it.
    Stopped,
}

/// What a transcript's length and modification time were when it was read,
/// so a read can tell whether anything was written since.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptStamp {
    len: u64,
    modified: Option<SystemTime>,
}

impl TranscriptStamp {
    pub fn new(len: u64, modified: Option<SystemTime>) -> Self {
        Self { len, modified }
    }
}

/// How far into a file or database a transcript was read for its title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadTo {
    /// An append-only transcript file read up to `bytes`.
    Offset { file: PathBuf, bytes: u64 },
    /// A database file (and optional WAL) observed at these stamps.
    Database {
        file: PathBuf,
        db: TranscriptStamp,
        wal: Option<TranscriptStamp>,
    },
}

/// What [`Conversations::title`](crate::ports::Conversations::title) read, and where the next read starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleRead {
    pub newest: Option<GivenTitle>,
    pub to: ReadTo,
}

/// What reading the end of an agent's transcript found about the activity a
/// [`Standing`](crate::activity::Standing) proves. Only what it shows of the calls can be older than
/// [`Standing::after`](crate::activity::Standing::after).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    /// There was nothing to conclude: the file is as `seen` says, or what
    /// was read held no conversational record.
    Unchanged,
    /// The last record is the agent or the user carrying on.
    Going(TranscriptStamp),
    /// The last record is the user stopping the activity, written at the time
    /// given.
    Interrupted(TranscriptStamp, SystemTime),
    /// Some of the calls asked about have started or are over, and the user
    /// hasn't stopped the activity.
    Calls(TranscriptStamp, CallsSeen),
    /// The last record is older than [`Standing::after`](crate::activity::Standing::after).
    Older(TranscriptStamp),
    /// There is no transcript to read, or none of this is only in there.
    NoTranscript,
}

/// How far a transcript shows a call got, and when, which can be before its
/// question. The order of the variants makes any end outrank every start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CallSeen {
    Started(SystemTime),
    /// It has a result: it ran, failed or was turned down.
    Over(SystemTime),
}

impl CallSeen {
    pub fn at(self) -> SystemTime {
        match self {
            Self::Started(at) | Self::Over(at) => at,
        }
    }
}

/// The furthest each of at least one call was seen to get.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallsSeen(BTreeMap<ToolId, CallSeen>);

impl CallsSeen {
    pub fn of(seen: impl IntoIterator<Item = (ToolId, CallSeen)>) -> Option<Self> {
        let mut furthest = BTreeMap::new();
        for (id, seen) in seen {
            let known = furthest.entry(id).or_insert(seen);
            *known = seen.max(*known);
        }
        (!furthest.is_empty()).then_some(Self(furthest))
    }

    pub fn of_call(&self, id: &ToolId) -> Option<CallSeen> {
        self.0.get(id).copied()
    }

    pub fn count(&self) -> usize {
        self.0.len()
    }
}

/// An unanswered question call and what it asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked {
    pub call: ToolId,
    pub questions: Vec<Question>,
}

/// One question an agent put to the user, with the answers it offered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub header: String,
    pub text: String,
    pub options: Vec<Choice>,
    /// Whether several options can be picked.
    pub multi: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub label: String,
    pub description: String,
}

/// What an agent (a subagent, or the main agent's current activity) was told and
/// what it has done since, for a log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Log {
    /// What it was told to do, when the record of it is in reach.
    pub prompt: Option<String>,
    /// The most recent entries, oldest first.
    pub log: Vec<LogEntry>,
    /// Where the harness keeps the whole transcript.
    pub transcript: TranscriptRef,
    pub outcome: Outcome,
    /// The model it runs, as the harness names it.
    pub model: Option<String>,
    /// The first record's time.
    pub started: Option<SystemTime>,
    /// The last record's time.
    pub last_heard: Option<SystemTime>,
    /// Whether the log starts after the transcript's start, so counts of
    /// calls are lower bounds.
    pub truncated: bool,
}

/// How far a subagent got, as its transcript records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Running,
    /// Done. The report is what it handed back, or its last message.
    Finished {
        report: Option<String>,
    },
    /// The transcript ends because the API gave up on it.
    Stopped {
        reason: String,
    },
}

/// One step of an agent's work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogEntry {
    Said {
        text: String,
        at: Option<SystemTime>,
    },
    Called(Box<Call>),
    /// A message the user sent while the agent was working.
    Queued {
        text: String,
        at: Option<SystemTime>,
    },
    /// The harness compacted the conversation here.
    Compacted,
}

/// What a tool call does, as far as a view treats calls differently.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallKind {
    /// Reads or searches, which repeats a lot and folds.
    Explore,
    /// Changes a file.
    Edit,
    /// Hands work to a subagent, which its result names once it has one.
    Delegate {
        spawned: Option<AgentId>,
    },
    /// Puts a question to the user.
    Ask,
    Other,
}

/// A tool call, from the request to what came back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub id: ToolId,
    pub tool: String,
    pub kind: CallKind,
    pub target: Target,
    pub state: CallState,
    pub started: Option<SystemTime>,
    /// The whole input and result, cut, for expanding.
    pub input: String,
    pub output: String,
}

impl Call {
    /// The subagent a call that hands work off started.
    pub fn spawned(&self) -> Option<&AgentId> {
        match &self.kind {
            CallKind::Delegate { spawned } => spawned.as_ref(),
            CallKind::Explore | CallKind::Edit | CallKind::Ask | CallKind::Other => None,
        }
    }

    /// The file a call that changes one is aimed at, unless it failed.
    pub fn touched(&self) -> Option<&str> {
        match (&self.kind, &self.target, &self.state) {
            (CallKind::Edit, Target::Path { path, .. }, state)
                if !matches!(state, CallState::Failed { .. }) =>
            {
                Some(path)
            }
            _ => None,
        }
    }
}

/// What a tool is acting on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    None,
    Command(String),
    Path {
        path: String,
        range: Option<(u64, Option<u64>)>,
    },
    Search {
        pattern: String,
        path: Option<String>,
    },
    Pattern(String),
    Url(String),
    Query(String),
    Task(String),
    Todos {
        done: usize,
        total: usize,
        current: Option<String>,
    },
    Other(String),
}

/// Where a call stands. A running call has no outcome, and only a finished
/// one can have failed or taken any time. `took` is known when both the
/// request and the result carry a time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallState {
    Running,
    Done {
        summary: Summary,
        took: Option<Duration>,
    },
    Failed {
        code: Option<i32>,
        excerpt: Excerpt,
        took: Option<Duration>,
    },
    /// Succeeded, but its output carries a failure line.
    Flagged {
        summary: Summary,
        excerpt: Excerpt,
        took: Option<Duration>,
    },
}

impl CallState {
    pub fn took(&self) -> Option<Duration> {
        match self {
            Self::Running => None,
            Self::Done { took, .. } | Self::Failed { took, .. } | Self::Flagged { took, .. } => {
                *took
            }
        }
    }
}

/// What a finished call came to, in a few words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Summary {
    Lines(usize),
    Diff { added: usize, removed: usize },
    NewFile { lines: usize },
    Matches(usize),
    Files(usize),
    Text(String),
    NoOutput,
    Image,
}

/// The lines worth showing under a call, and how many more there were.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Excerpt {
    pub lines: Vec<String>,
    pub more: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_has_taken_no_time_until_it_finishes() {
        let took = Some(Duration::from_secs(2));
        assert_eq!(CallState::Running.took(), None);
        assert_eq!(
            CallState::Done {
                summary: Summary::NoOutput,
                took
            }
            .took(),
            took
        );
    }
}
