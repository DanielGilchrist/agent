//! What each agent is doing, as its harness reports it through hooks
//! (`agent event`), so the TUI can show it and say which agents need you.

use std::collections::{BTreeMap, BTreeSet};
use std::num::{NonZeroU32, NonZeroUsize};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::names::GivenTitle;
use crate::ports::UsersWords;

mod standing;

pub use standing::{Asking, Going, Move, Standing, Stopped};

/// No event for this long while working, with no tool running, looks stuck.
/// Thinking through a long answer can go a few minutes without an event,
/// and a running tool (a test suite, a build) can take as long as it likes.
pub const STALE_AFTER: Duration = Duration::from_secs(300);

/// A subagent's id, as the harness names it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AgentId(String);

impl AgentId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A background task's id, with something visible in it. It can only be
/// made through that check, including when read back from a file.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct TaskId(String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("task id with nothing visible")]
pub struct InvisibleTaskId;

impl TryFrom<String> for TaskId {
    type Error = InvisibleTaskId;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        if !crate::visible::has_visible(&id) {
            return Err(InvisibleTaskId);
        }
        Ok(Self(id))
    }
}

impl std::str::FromStr for TaskId {
    type Err = InvisibleTaskId;

    fn from_str(id: &str) -> Result<Self, Self::Err> {
        id.to_string().try_into()
    }
}

impl From<TaskId> for String {
    fn from(id: TaskId) -> Self {
        id.0
    }
}

impl TaskId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A tool call's id, as the harness names it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ToolId(String);

impl ToolId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Where a harness keeps its record of the conversation, as it names it. Only
/// the harness that produced it knows how to read it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TranscriptRef(String);

impl TranscriptRef {
    pub fn new(locator: impl Into<String>) -> Self {
        Self(locator.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The locator as a file, for the harnesses that keep transcripts in
    /// files, which is all of them so far.
    pub fn path(&self) -> &std::path::Path {
        std::path::Path::new(&self.0)
    }
}

/// A process id. Zero is never a process, so it can't be one here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Pid(NonZeroU32);

impl Pid {
    pub fn new(raw: u32) -> Option<Self> {
        NonZeroU32::new(raw).map(Self)
    }

    pub fn current() -> Option<Self> {
        Self::new(std::process::id())
    }

    pub fn get(self) -> u32 {
        self.0.get()
    }
}

/// How a session's hooks can be traced back to its launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Join {
    /// The harness was just started by this process, which every hook of
    /// the new session descends from until its conversation moves to
    /// another process.
    Fresh(Pid),
    /// Its hooks come from some other process, as when it joined a session
    /// that was already running, so a report can't be told from a replaced
    /// session's.
    Untraced,
}

/// Who an event came from: the agent itself or one of its subagents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Main,
    Subagent(AgentId),
}

/// Where a reporting process came from, as far as it could be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lineage {
    /// Its ancestry wasn't read, or couldn't be.
    Untraced,
    /// The process and its ancestors, nearest first. A process with no
    /// ancestors to speak of has a chain of just itself.
    Traced(Vec<Pid>),
}

/// An event and who it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reported {
    pub event: Event,
    pub lineage: Lineage,
    /// The conversation the event is from, when it said.
    pub conversation: Option<Conversing>,
    pub interrupts: InterruptSignal,
}

/// The conversation a report came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conversing {
    /// Where the harness said its transcript is.
    pub at: TranscriptRef,
    /// The transcript the harness found it was continued from, when it moved
    /// to another process.
    pub continues: Option<TranscriptRef>,
}

/// How a harness shows what its user did to an activity without a prompt:
/// stopped it, let the call it asked about run, turned it down, or had it carry on after all.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterruptSignal {
    /// It sends events, so its transcript is never read for them.
    #[default]
    Reported,
    /// Only its transcript shows them.
    Transcript,
}

impl Reported {
    pub fn main(event: impl Into<MainEvent>) -> Self {
        Self {
            event: Event::Main(event.into()),
            lineage: Lineage::Untraced,
            conversation: None,
            interrupts: InterruptSignal::Reported,
        }
    }

    pub fn subagent(id: AgentId, event: impl Into<SubagentEvent>) -> Self {
        Self {
            event: Event::Subagent(id, event.into()),
            lineage: Lineage::Untraced,
            conversation: None,
            interrupts: InterruptSignal::Reported,
        }
    }

    #[must_use]
    pub fn interrupted_in_transcript(mut self) -> Self {
        self.interrupts = InterruptSignal::Transcript;
        self
    }

    #[must_use]
    pub fn at_transcript(mut self, transcript: Option<TranscriptRef>) -> Self {
        self.conversation = transcript.map(|at| Conversing {
            at,
            continues: None,
        });
        self
    }

    #[must_use]
    pub fn continuing(mut self, from: TranscriptRef) -> Self {
        if let Some(conversation) = &mut self.conversation {
            conversation.continues = Some(from);
        }
        self
    }

    #[must_use]
    pub fn from_lineage(mut self, lineage: Lineage) -> Self {
        self.lineage = lineage;
        self
    }
}

/// Something a harness reported, from the agent or from one of its
/// subagents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Main(MainEvent),
    Subagent(AgentId, SubagentEvent),
}

/// What either the agent or a subagent can report about its own tools.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Common {
    /// A tool began: its id, its name, and what it's acting on when that's
    /// short.
    ToolStarted {
        id: ToolId,
        tool: String,
        target: Option<String>,
    },
    /// A tool finished, failed, or was denied permission.
    ToolFinished { id: ToolId },
    /// Waiting on the user: a permission prompt or a question.
    Asked { question: String, about: About },
    /// The user turned down the asker's permission prompt.
    Declined,
}

/// Whether anything has been said in a conversation, as far as the reports and
/// the harness that launched it can tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Talk {
    Unspoken,
    Spoken,
}

/// The conversation an agent is in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Current {
    pub at: TranscriptRef,
    pub talk: Talk,
}

/// The conversation an agent is in, and what is known of it. All of it goes
/// when the agent leaves for another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InConversation {
    #[serde(flatten)]
    pub current: Current,
    /// The last one the user gave there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// What its harness calls it, once that was read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<GivenTitle>,
}

impl From<Current> for InConversation {
    fn from(current: Current) -> Self {
        Self {
            current,
            prompt: None,
            title: None,
        }
    }
}

/// Which of an agent's launches this is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Run {
    /// Whatever was reported under its name before is another agent's. One
    /// that was moved brings the conversation it was in, and those before with
    /// when it left.
    First {
        current: Option<InConversation>,
        earlier: BTreeMap<TranscriptRef, SystemTime>,
    },
    Again,
}

/// How far a launch has got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Launched {
    /// The session is about to be created, and what it opens isn't known yet.
    Marked,
    /// `agent exec` is about to start the harness.
    Into {
        join: Join,
        opens: Current,
        run: Run,
    },
}

impl Launched {
    fn join(&self) -> Join {
        match self {
            Self::Marked => Join::Untraced,
            Self::Into { join, .. } => *join,
        }
    }
}

/// Something the agent itself reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MainEvent {
    /// A new session, not yet reporting.
    Launched(Launched),
    /// A session began (fresh, resumed or cleared).
    Started,
    /// A session began and is ready for input, with no startup dialog to wait
    /// out.
    Ready,
    /// The context was compacted.
    Compacted,
    Prompted(Input),
    /// The activity ended. `summary` is the agent's last message, `running`
    /// the background subagents it's still waiting on and `commands` the
    /// background commands running, which the agent isn't waiting on.
    Finished {
        summary: Option<String>,
        running: Vec<Background>,
        commands: CommandListing,
    },
    /// The activity ended in an error (rate limited, overloaded…).
    Failed(String),
    /// The user canceled the active turn.
    Interrupted,
    /// The session ended.
    Ended,
    Common(Common),
}

/// Something a subagent reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubagentEvent {
    /// The subagent began running, in the foreground until a launch says
    /// otherwise.
    Started {
        kind: String,
    },
    /// Tool call `tool` handed this subagent off to run in the background.
    Launched {
        tool: ToolId,
        kind: String,
        description: String,
    },
    Stopped,
    Common(Common),
}

impl From<Common> for MainEvent {
    fn from(common: Common) -> Self {
        Self::Common(common)
    }
}

impl From<Common> for SubagentEvent {
    fn from(common: Common) -> Self {
        Self::Common(common)
    }
}

impl Common {
    fn answers(&self, by: &Answer) -> bool {
        match (self, by) {
            (Self::ToolFinished { id }, Answer::ToolEnding(_) | Answer::PerhapsEnding(_)) => {
                by.is_end_of(id)
            }
            (Self::ToolStarted { .. } | Self::ToolFinished { .. }, Answer::AnyTool) => true,
            (Self::ToolStarted { .. }, Answer::ToolEnding(_) | Answer::PerhapsEnding(_))
            | (Self::Asked { .. } | Self::Declined, _) => false,
        }
    }
}

impl Event {
    /// The activity an agent launched for the first time starts from.
    fn first_launch(&self, now: SystemTime) -> Option<Activity> {
        match self {
            Self::Main(MainEvent::Launched(Launched::Into {
                run: Run::First { current, earlier },
                ..
            })) => Some(Activity {
                current: current.clone(),
                earlier: earlier.clone(),
                ..Activity::fresh(now)
            }),
            _ => None,
        }
    }

    /// Whether a conversation the agent left has been gone back to, by the
    /// user or to put a question to them.
    fn takes_the_session_up(&self) -> bool {
        self.shows_the_user()
            || matches!(
                self,
                Self::Main(MainEvent::Common(Common::Asked { .. }))
                    | Self::Subagent(_, SubagentEvent::Common(Common::Asked { .. }))
            )
    }

    /// Whether only a session the user is in reports it. One left running with
    /// nobody there can ask a question.
    fn shows_the_user(&self) -> bool {
        matches!(
            self,
            Self::Main(MainEvent::Started | MainEvent::Ready | MainEvent::Prompted(Input::User(_)))
        )
    }

    /// Whose question it says was turned down, without saying which.
    fn declines(&self) -> Option<Origin> {
        match self {
            Self::Main(MainEvent::Common(Common::Declined)) => Some(Origin::Main),
            Self::Subagent(id, SubagentEvent::Common(Common::Declined)) => {
                Some(Origin::Subagent(id.clone()))
            }
            _ => None,
        }
    }

    /// Whether it shows `ask` was answered.
    fn answers(&self, ask: &Ask) -> bool {
        let by_subagent = |id: &AgentId| matches!(&ask.asker, Origin::Subagent(own) if own == id);
        match self {
            Self::Main(MainEvent::Common(common)) => {
                ask.asker == Origin::Main && common.answers(&ask.answered_by)
            }
            Self::Subagent(id, SubagentEvent::Common(common)) => {
                by_subagent(id) && common.answers(&ask.answered_by)
            }
            Self::Main(MainEvent::Prompted(_) | MainEvent::Failed(_) | MainEvent::Interrupted) => {
                ask.asker == Origin::Main
            }
            Self::Subagent(id, SubagentEvent::Stopped) => by_subagent(id),
            Self::Subagent(_, SubagentEvent::Launched { tool, .. }) => {
                ask.answered_by.is_end_of(tool)
            }
            Self::Main(
                MainEvent::Launched(_)
                | MainEvent::Started
                | MainEvent::Ready
                | MainEvent::Compacted
                | MainEvent::Finished { .. }
                | MainEvent::Ended,
            )
            | Self::Subagent(_, SubagentEvent::Started { .. }) => false,
        }
    }
}

/// What a question is about, as far as the harness can tell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum About {
    /// This tool call.
    Tool(ToolId),
    /// A call to `tool` on `target` that's already running.
    Call {
        tool: String,
        target: Option<String>,
    },
    Unknown,
}

/// A prompt the agent received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    User(UsersWords),
    /// The harness telling the agent something, like a subagent finishing.
    Notification,
}

/// A background subagent a finished activity is still waiting on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Background {
    pub id: AgentId,
    pub kind: String,
    pub description: Option<String>,
}

/// `1 background command`, `2 background commands`.
pub fn counted_commands(count: usize) -> String {
    match count {
        1 => "1 background command".to_string(),
        count => format!("{count} background commands"),
    }
}

/// A background command's command line, with something visible in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct CommandLine(String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("command line with nothing visible")]
pub struct BlankCommandLine;

impl TryFrom<String> for CommandLine {
    type Error = BlankCommandLine;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        if !crate::visible::has_visible(&text) {
            return Err(BlankCommandLine);
        }
        Ok(Self(text))
    }
}

impl std::str::FromStr for CommandLine {
    type Err = BlankCommandLine;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        text.to_string().try_into()
    }
}

impl CommandLine {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The lines with something visible in them, in order.
    pub fn visible_lines(&self) -> impl Iterator<Item = &str> {
        self.0
            .lines()
            .filter(|line| crate::visible::has_visible(line))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedCommand {
    pub id: TaskId,
    pub command: CommandLine,
    pub description: Option<String>,
}

/// What a harness said about an agent's background commands when it
/// finished an activity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandListing {
    /// The harness couldn't say, so what was tracked stands.
    Unknown,
    /// Every command running, none when it says so.
    Listed(Vec<ListedCommand>),
}

/// Commands have no start time, so `seen` is the listing that first named
/// one. It never follows `listed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Tracked {
    command: CommandLine,
    description: Option<String>,
    seen: SystemTime,
}

/// A tracked command as the set that holds it sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Running<'a> {
    pub id: &'a TaskId,
    pub command: &'a CommandLine,
    pub description: Option<&'a str>,
    /// From the listing that first named it to the latest, so it doesn't
    /// grow between listings.
    pub running_at_least: Duration,
}

/// The background commands the latest listing named, at least one, and when
/// it was made. Keyed by id, so one can't appear twice, and no command was
/// seen after the listing. The one running longest is held apart from the
/// rest, so there is always one to name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "UncheckedCommands", into = "UncheckedCommands")]
pub struct BackgroundCommands {
    listed: SystemTime,
    longest: (TaskId, Tracked),
    rest: BTreeMap<TaskId, Tracked>,
}

#[derive(Serialize, Deserialize)]
struct UncheckedCommands {
    listed: SystemTime,
    by_id: BTreeMap<TaskId, Tracked>,
}

impl From<BackgroundCommands> for UncheckedCommands {
    fn from(commands: BackgroundCommands) -> Self {
        let BackgroundCommands {
            listed,
            longest: (id, tracked),
            mut rest,
        } = commands;
        rest.insert(id, tracked);
        Self {
            listed,
            by_id: rest,
        }
    }
}

impl TryFrom<UncheckedCommands> for BackgroundCommands {
    type Error = String;

    fn try_from(unchecked: UncheckedCommands) -> Result<Self, Self::Error> {
        let UncheckedCommands { listed, mut by_id } = unchecked;
        for tracked in by_id.values_mut() {
            tracked.seen = tracked.seen.min(listed);
        }
        Self::of(listed, by_id).ok_or_else(|| "no commands".into())
    }
}

impl BackgroundCommands {
    /// `by_id` as the set it names, or nothing when it is empty.
    fn of(listed: SystemTime, by_id: BTreeMap<TaskId, Tracked>) -> Option<Self> {
        let mut ordered: Vec<_> = by_id.into_iter().collect();
        ordered.sort_by(|(a_id, a), (b_id, b)| (a.seen, a_id).cmp(&(b.seen, b_id)));
        let mut ordered = ordered.into_iter();
        let longest = ordered.next()?;
        Some(Self {
            listed,
            longest,
            rest: ordered.collect(),
        })
    }

    /// What `listed` at `now` leaves tracked: those commands, each keeping
    /// the `seen` it had in `previous`. Nothing tracked when none are listed.
    /// When an id is listed twice the first wins.
    fn listing(
        listed: Vec<ListedCommand>,
        previous: Option<&Self>,
        now: SystemTime,
    ) -> Option<Self> {
        let mut by_id = BTreeMap::new();
        for listed in listed {
            let seen = previous
                .and_then(|p| p.tracked(&listed.id))
                .map_or(now, |known| known.seen.min(now));
            by_id.entry(listed.id).or_insert(Tracked {
                command: listed.command,
                description: listed.description,
                seen,
            });
        }
        Self::of(now, by_id)
    }

    fn tracked(&self, id: &TaskId) -> Option<&Tracked> {
        let (longest, tracked) = &self.longest;
        if longest == id {
            return Some(tracked);
        }
        self.rest.get(id)
    }

    fn running<'a>(&self, id: &'a TaskId, tracked: &'a Tracked) -> Running<'a> {
        Running {
            id,
            command: &tracked.command,
            description: tracked.description.as_deref(),
            running_at_least: self
                .listed
                .duration_since(tracked.seen)
                .unwrap_or_else(|earlier| earlier.duration()),
        }
    }

    /// The commands `known` doesn't name, if any.
    pub fn not_in(&self, known: &Self) -> Option<Self> {
        let (longest, tracked) = &self.longest;
        let by_id = std::iter::once((longest, tracked))
            .chain(&self.rest)
            .filter(|(id, _)| known.tracked(id).is_none())
            .map(|(id, tracked)| (id.clone(), tracked.clone()))
            .collect();
        Self::of(self.listed, by_id)
    }

    /// When the listing that names them was made.
    pub fn listed_at(&self) -> SystemTime {
        self.listed
    }

    /// How many there are, which is never none.
    pub fn count(&self) -> NonZeroUsize {
        NonZeroUsize::MIN.saturating_add(self.rest.len())
    }

    /// The one that has run longest.
    pub fn longest(&self) -> Running<'_> {
        let (id, tracked) = &self.longest;
        self.running(id, tracked)
    }

    /// The command `id`, if the listing names it.
    pub fn get(&self, id: &TaskId) -> Option<Running<'_>> {
        let (longest, tracked) = &self.longest;
        if longest == id {
            return Some(self.running(longest, tracked));
        }
        self.rest
            .get_key_value(id)
            .map(|(id, tracked)| self.running(id, tracked))
    }

    /// The commands, longest running first.
    pub fn iter(&self) -> impl Iterator<Item = Running<'_>> {
        let mut rest: Vec<_> = self.rest.iter().collect();
        rest.sort_by_key(|(id, tracked)| (tracked.seen, *id));
        std::iter::once(self.longest()).chain(
            rest.into_iter()
                .map(|(id, tracked)| self.running(id, tracked)),
        )
    }
}

/// Building activities for tests in other crates, which can't reach the
/// private fields.
#[cfg(any(test, feature = "testing"))]
pub mod testing {
    use super::{Activity, BackgroundCommands, ListedCommand, SystemTime};

    /// `activity` with `commands` listed as running, as two listings
    /// `listed_for` apart would leave it. Nothing else about it changes.
    pub fn with_commands(
        mut activity: Activity,
        commands: &[ListedCommand],
        listed_for: std::time::Duration,
        now: SystemTime,
    ) -> Activity {
        let first = BackgroundCommands::listing(commands.to_vec(), None, now - listed_for);
        activity.commands = BackgroundCommands::listing(commands.to_vec(), first.as_ref(), now);
        activity
    }
}

/// What an agent is doing, apart from any questions it's waiting on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum State {
    /// Waiting for a prompt, and the user has seen where it got to.
    Idle,
    /// The tools running, oldest first. Several run at once when the agent
    /// fans out.
    Working {
        tools: Vec<Tool>,
    },
    /// The activity ended but background subagents are still running, so
    /// another activity follows when they report back.
    Delegating,
    /// Finished an activity the user hasn't looked at yet.
    Done {
        summary: Option<String>,
    },
    Failed {
        reason: String,
    },
    /// The user stopped the activity. It stays until the next prompt.
    Interrupted,
    Exited,
}

impl State {
    /// Working or delegating: the activity has more to do.
    pub fn is_going(&self) -> bool {
        matches!(self, Self::Working { .. } | Self::Delegating)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tool {
    pub id: ToolId,
    pub name: String,
    pub target: Option<String>,
    pub since: SystemTime,
}

/// A question waiting on the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "FiledAsk", into = "FiledAsk")]
pub struct Ask {
    pub asker: Origin,
    pub question: String,
    pub answered_by: Answer,
    pub since: SystemTime,
}

impl Ask {
    /// Whether both came from one request, which could be about several calls.
    fn is_one_with(&self, other: &Self) -> bool {
        (&self.asker, &self.question, self.since) == (&other.asker, &other.question, other.since)
    }
}

/// The questions waiting on the user, as the user would count them: one
/// request tied to several calls is one question. A question that replaced
/// another counts from when it was asked, so `oldest` is the oldest of those
/// that can be told apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Questions<'a> {
    pub oldest: OpenQuestion<'a>,
    pub more: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenQuestion<'a> {
    pub asker: &'a Origin,
    pub text: &'a str,
    pub since: SystemTime,
    /// The call it is about, when it is known to be about just that one.
    pub call: Option<&'a ToolId>,
}

/// The call a denial that named none was about.
struct Denied(ToolId);

/// What shows a question was answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// The end of the call it named, by id or as one that looks like this, or
    /// that call's start or result when the transcript shows one later than
    /// the question.
    ToolEnding(ToolId),
    /// The end of a call the asker had running when it asked something that
    /// matched none of them. The question may have nothing to do with it, so
    /// nothing short of its end is an answer.
    PerhapsEnding(ToolId),
    /// Any tool activity from the asker, which had nothing running when it
    /// asked.
    AnyTool,
}

impl Answer {
    fn is_end_of(&self, call: &ToolId) -> bool {
        match self {
            Self::ToolEnding(id) | Self::PerhapsEnding(id) => id == call,
            Self::AnyTool => false,
        }
    }
}

/// A subagent the agent started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(into = "WrittenSubagent")]
pub struct Subagent {
    pub kind: String,
    pub description: Option<String>,
    pub launch: Launch,
    pub since: SystemTime,
    /// When the harness last reported anything from it, or about it while
    /// it was listed as running.
    heard: SystemTime,
    status: SubagentStatus,
}

impl Subagent {
    /// A subagent that began at `since` and is running.
    pub fn running(
        kind: impl Into<String>,
        description: Option<String>,
        launch: Launch,
        since: SystemTime,
    ) -> Self {
        Self {
            kind: kind.into(),
            description,
            launch,
            since,
            heard: since,
            status: SubagentStatus::Running { tools: Vec::new() },
        }
    }

    /// Its description, unless it is missing or empty.
    pub fn label(&self) -> Option<&str> {
        self.description.as_deref().filter(|d| !d.is_empty())
    }

    /// What names it in a row: its description, else its kind.
    pub fn title(&self) -> &str {
        self.label().unwrap_or(&self.kind)
    }
}

/// Whether a subagent is still going. A finished one is kept until the next
/// prompt so its row and transcript stay to be read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum SubagentStatus {
    /// The tools it's running.
    Running {
        tools: Vec<Tool>,
    },
    Finished {
        at: SystemTime,
    },
}

/// How a subagent stands as of a moment, which is its recorded status
/// unless it has gone quiet. Nothing in the record says a subagent that
/// reports nothing is still alive: its session may have died with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Liveness<'a> {
    Running {
        tools: &'a [Tool],
    },
    /// Recorded as running, with no tool running, no question open and
    /// nothing heard from it for [`STALE_AFTER`].
    Lost {
        since: SystemTime,
    },
    Finished {
        at: SystemTime,
    },
}

/// Whether a subagent has a question open. It is then waiting on the user,
/// not gone quiet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waiting {
    On,
    Off,
}

/// Whether nothing has been heard since `heard` for longer than
/// [`STALE_AFTER`].
fn quiet(heard: SystemTime, now: SystemTime) -> bool {
    now.duration_since(heard).is_ok_and(|d| d > STALE_AFTER)
}

impl Subagent {
    pub fn liveness(&self, now: SystemTime, waiting: Waiting) -> Liveness<'_> {
        match (&self.status, waiting) {
            (SubagentStatus::Finished { at }, _) => Liveness::Finished { at: *at },
            (SubagentStatus::Running { tools }, Waiting::Off)
                if tools.is_empty() && quiet(self.heard, now) =>
            {
                Liveness::Lost { since: self.heard }
            }
            (SubagentStatus::Running { tools }, _) => Liveness::Running { tools },
        }
    }

    pub fn is_finished(&self) -> bool {
        matches!(self.status, SubagentStatus::Finished { .. })
    }

    /// The tools it's running, none once it has finished.
    pub fn tools(&self) -> &[Tool] {
        match &self.status {
            SubagentStatus::Running { tools } => tools,
            SubagentStatus::Finished { .. } => &[],
        }
    }

    /// Marks it finished at `at`, unless it already was.
    pub fn finish(&mut self, at: SystemTime) {
        if !self.is_finished() {
            self.status = SubagentStatus::Finished { at };
        }
    }

    fn start(&mut self, tool: Tool) {
        if let SubagentStatus::Running { tools } = &mut self.status {
            tools.push(tool);
        }
    }

    fn end(&mut self, id: &ToolId) {
        if let SubagentStatus::Running { tools } = &mut self.status {
            tools.retain(|t| &t.id != id);
        }
    }
}

/// Whether the agent waits on a subagent's tool call or carries on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Launch {
    Foreground,
    Background,
}

/// Where the current session is in its life, which decides whose reports to
/// believe and when typed text is safe. Each carries how the session was
/// launched: reports from processes that don't descend from a fresh launch
/// are from a session it replaced, unless its conversation moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Session {
    /// Launched through `agent`, which records it before the harness
    /// starts, and nothing has been reported since: still inside the boot
    /// window.
    Launched {
        join: Join,
        at: SystemTime,
    },
    /// Launched, and the harness has reported something other than
    /// starting.
    LaunchReported {
        join: Join,
        at: SystemTime,
    },
    /// The last report was a session starting, which a dialog may still be
    /// covering.
    Booting {
        join: Join,
    },
    Live {
        join: Join,
    },
}

/// Whose process sent a report, next to the session launched last.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Sender {
    /// The session's own, or one that can't be shown not to be.
    Current,
    /// One the conversation has just moved to, and its transcript.
    Moved(TranscriptRef),
    /// A session the launched one replaced, or the process the conversation
    /// moved away from.
    Replaced,
}

impl Session {
    /// The same session once its conversation runs in a process that wasn't
    /// launched for it.
    fn joined(self) -> Self {
        let join = Join::Untraced;
        match self {
            Self::Launched { at, .. } => Self::Launched { join, at },
            Self::LaunchReported { at, .. } => Self::LaunchReported { join, at },
            Self::Booting { .. } => Self::Booting { join },
            Self::Live { .. } => Self::Live { join },
        }
    }

    fn join(self) -> Join {
        match self {
            Self::Launched { join, .. }
            | Self::LaunchReported { join, .. }
            | Self::Booting { join }
            | Self::Live { join } => join,
        }
    }

    /// When the session was launched through `agent`, until it reports
    /// starting or ending. Absent for sessions an older binary started.
    fn launched_at(self) -> Option<SystemTime> {
        match self {
            Self::Launched { at, .. } | Self::LaunchReported { at, .. } => Some(at),
            Self::Booting { .. } | Self::Live { .. } => None,
        }
    }

    pub fn is_booting(self) -> bool {
        matches!(self, Self::Launched { .. } | Self::Booting { .. })
    }

    fn after(self, event: &Event, now: SystemTime) -> Self {
        match (event, self) {
            (Event::Main(MainEvent::Launched(launched)), _) => Self::Launched {
                join: launched.join(),
                at: now,
            },
            (Event::Main(MainEvent::Started), session) => Self::Booting {
                join: session.join(),
            },
            (Event::Main(MainEvent::Ready | MainEvent::Ended), session) => Self::Live {
                join: session.join(),
            },
            (_, Self::Launched { join, at }) => Self::LaunchReported { join, at },
            (_, Self::Booting { join }) => Self::Live { join },
            (_, session @ (Self::LaunchReported { .. } | Self::Live { .. })) => session,
        }
    }
}

/// An agent's state, since when, what it was last asked, and what it's
/// waiting on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Stored", into = "Written")]
pub struct Activity {
    pub state: State,
    pub since: SystemTime,
    /// How many prompts from the user the agent has taken, which tells one
    /// activity from the next whatever the words were.
    pub prompts: u64,
    /// The count of events that included the last prompt of the user's, so
    /// what was reported after it can be told from what came with it.
    pub prompt_event: u64,
    /// When the harness last reported anything, or a call ended by the record
    /// in its transcript.
    pub heard: SystemTime,
    /// Counts the harness's reports and the conclusions applied under a proof,
    /// so a view can show progress as it happens and a proof can tell
    /// whether anything has been applied since it was made.
    pub events: u64,
    asks: Vec<Ask>,
    pub subagents: BTreeMap<AgentId, Subagent>,
    /// Only a listing, a launch, a start or an end changes them: they
    /// outlive prompts, failures and interrupts.
    commands: Option<BackgroundCommands>,
    /// Subagents that stopped before anything said they began, when they
    /// stopped. Never drawn or counted, so a stop for one the activity
    /// dropped can't show as a phantom. A later start or launch takes its
    /// stop from here.
    stopped_early: BTreeMap<AgentId, SystemTime>,
    pub session: Session,
    /// The one the harness was launched into or last reported from.
    pub current: Option<InConversation>,
    /// The transcripts the conversation left when it moved to processes that
    /// weren't launched for it, until the agent is seen back in one. What the
    /// processes it left still report no longer speaks for the agent.
    left_behind: BTreeSet<TranscriptRef>,
    /// Every other transcript the agent has been in, across its launches, and
    /// when it left.
    earlier: BTreeMap<TranscriptRef, SystemTime>,
    pub interrupts: InterruptSignal,
}

/// How long a launch that has reported nothing holds typed text. A session
/// that never started (the host or the terminal failed after the launch was
/// recorded) leaves no later report, so without a bound the agent would
/// refuse text for good.
pub const LAUNCH_GRACE: Duration = Duration::from_secs(30);

/// How long a session that just reported starting must stay quiet before
/// typed text is safe: a startup dialog may be open without any report.
pub const BOOT_QUIET: Duration = Duration::from_secs(5);

/// How a session that is still coming up got there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Boot {
    /// Launched through `agent` and nothing reported since.
    Launching { since: SystemTime },
    /// The harness reported starting, and a dialog may still be open.
    Starting { since: SystemTime },
}

impl Boot {
    pub fn since(self) -> SystemTime {
        match self {
            Self::Launching { since } | Self::Starting { since } => since,
        }
    }
}

/// What a restart would interrupt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Busy {
    Asking,
    Booting,
    Working,
    Delegating,
}

impl Busy {
    /// `Hold` names the two it shares, so they are worded once. `Hold::Ended`
    /// has nothing to interrupt and so no `Busy`.
    pub fn label(self) -> &'static str {
        match self {
            Self::Asking => Hold::Asking.label(),
            Self::Booting => Hold::Booting.label(),
            Self::Working => "working",
            Self::Delegating => "delegating",
        }
    }

    /// What an agent approved as idle did since.
    pub fn became(self) -> String {
        match self {
            Self::Working => "started working".to_string(),
            other => format!("is {}", other.label()),
        }
    }
}

/// Why text can't be typed into an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hold {
    /// A question or permission menu is open, where typed text could pick
    /// an option.
    Asking,
    /// The session only just reported starting, and a startup dialog may be
    /// open without any report.
    Booting,
    /// The harness reported the session over, so what's typed would reach
    /// whatever is left in its terminal.
    Ended,
}

impl Hold {
    /// What is wrong with typing into the agent, as a sentence.
    pub fn says(self, agent: &impl std::fmt::Display) -> String {
        match self {
            Self::Asking => format!("{agent} is asking"),
            Self::Booting => format!("{agent} is still booting"),
            Self::Ended => format!("{agent} has ended"),
        }
    }

    /// The reason alone, for a title.
    pub fn label(self) -> &'static str {
        match self {
            Self::Asking => "asking",
            Self::Booting => "booting",
            Self::Ended => "ended",
        }
    }

    /// What to do about it.
    pub fn hint(self) -> &'static str {
        match self {
            Self::Asking => "attach to answer",
            Self::Booting => "try again in a moment",
            Self::Ended => "attach to restart it",
        }
    }
}

impl Activity {
    /// Whether the user's prompt began an activity since `before`. A subagent
    /// handing its result back to an activity that is still going, or the same
    /// session starting again, takes no prompt of the user's.
    pub fn has_new_prompt_since(&self, before: &Self) -> bool {
        self.prompts != before.prompts
    }

    /// Open questions, oldest first, at most one for each asker and
    /// [`Answer`]. A question that could be about several calls is here once
    /// for each. [`waiting`](Self::waiting) counts them as the user would.
    pub fn asks(&self) -> &[Ask] {
        &self.asks
    }

    /// The background commands it has running, as of the latest listing.
    pub fn commands(&self) -> Option<&BackgroundCommands> {
        self.commands.as_ref()
    }

    pub fn transcript(&self) -> Option<&TranscriptRef> {
        self.current.as_ref().map(|now| &now.current.at)
    }

    /// The last prompt the user gave in the conversation it is in.
    pub fn prompt(&self) -> Option<&str> {
        self.current.as_ref()?.prompt.as_deref()
    }

    pub fn talk(&self) -> Option<Talk> {
        self.current.as_ref().map(|now| now.current.talk)
    }

    /// The transcripts it was in before the one it is in now, and when it
    /// left them.
    pub fn earlier(&self) -> &BTreeMap<TranscriptRef, SystemTime> {
        &self.earlier
    }

    /// With `title` for the conversation at `at`. One it isn't in any more
    /// changes nothing.
    #[must_use]
    pub fn entitled(mut self, at: &TranscriptRef, title: GivenTitle) -> Self {
        if let Some(conversing) = self.current.as_mut().filter(|now| now.current.at == *at) {
            conversing.title = Some(title);
        }
        self
    }

    /// Whether the user has given the agent a prompt.
    pub fn has_taken_a_prompt(&self) -> bool {
        self.prompts > 0
    }

    /// What an agent that has reported nothing yet is taken to be doing.
    pub fn fresh(now: SystemTime) -> Self {
        Self {
            state: State::Working { tools: Vec::new() },
            since: now,
            prompts: 0,
            prompt_event: 0,
            heard: now,
            events: 0,
            asks: Vec::new(),
            subagents: BTreeMap::new(),
            commands: None,
            stopped_early: BTreeMap::new(),
            session: Session::Live {
                join: Join::Untraced,
            },
            current: None,
            left_behind: BTreeSet::new(),
            earlier: BTreeMap::new(),
            interrupts: InterruptSignal::Reported,
        }
    }

    /// The activity after `reported` happened at `now`. The time in state
    /// only restarts when the state itself changes, not when a working agent
    /// moves to its next tool or answers a question.
    pub fn next(previous: Option<Self>, reported: Reported, now: SystemTime) -> Self {
        let previous = reported.event.first_launch(now).or(previous);
        let sender = previous
            .as_ref()
            .map_or(Sender::Current, |p| p.sender(&reported));
        let was_in = previous.as_ref().and_then(|p| p.transcript().cloned());
        let mut activity = match (previous, sender) {
            (Some(previous), Sender::Replaced) => return previous,
            (Some(previous), Sender::Moved(to)) => Self {
                session: previous.session.joined(),
                left_behind: previous
                    .left_behind
                    .into_iter()
                    .chain(was_in.clone())
                    .filter(|left| *left != to)
                    .collect(),
                current: previous.current.map(|known| InConversation {
                    current: Current {
                        at: to,
                        ..known.current
                    },
                    ..known
                }),
                ..previous
            },
            (Some(previous), Sender::Current) => previous,
            (None, _) => Self::fresh(now),
        };
        if matches!(reported.event, Event::Main(MainEvent::Launched(_))) {
            activity.left_behind.clear();
        } else if let Some(conversation) = &reported.conversation {
            activity.left_behind.remove(&conversation.at);
        }
        activity.session = activity.session.after(&reported.event, now);
        let before = activity.state.clone();
        if let Event::Main(event) = &reported.event {
            activity.converse(event, reported.conversation.map(|c| c.at));
        }
        if was_in.as_ref() != activity.transcript() {
            activity.earlier.extend(was_in.map(|left| (left, now)));
            if let Some(InConversation { current, .. }) = &activity.current {
                activity.earlier.remove(&current.at);
            }
        }
        activity.interrupts = reported.interrupts;
        let denied = activity.answer(&reported.event);
        activity.apply(reported.event, denied, now);
        if !same_kind(&before, &activity.state) {
            activity.since = now;
        }
        activity.heard = now;
        activity.events += 1;
        activity
    }

    /// Follows the agent to the conversation `event` came from.
    fn converse(&mut self, event: &MainEvent, at: Option<TranscriptRef>) {
        if let MainEvent::Launched(Launched::Into { opens, .. }) = event {
            let known = self.current.take();
            let known = known.filter(|known| known.current.at == opens.at);
            self.current = Some(InConversation {
                current: opens.clone(),
                ..known.unwrap_or_else(|| opens.clone().into())
            });
        } else if let Some(at) = at.filter(|at| self.transcript() != Some(at)) {
            let talk = Talk::Unspoken;
            self.current = Some(Current { at, talk }.into());
        }
        if let (MainEvent::Prompted(input), Some(conversing)) = (event, &mut self.current) {
            conversing.current.talk = Talk::Spoken;
            if let Input::User(text) = input {
                conversing.prompt = Some(text.clone().into());
            }
        }
    }

    /// Reports whose process couldn't be traced are given the benefit of
    /// the doubt, unless they could be left over from another conversation.
    fn sender(&self, reported: &Reported) -> Sender {
        if matches!(reported.event, Event::Main(MainEvent::Launched(_))) {
            return Sender::Current;
        }
        if let Some(to) = self.moved_by(reported) {
            return Sender::Moved(to);
        }
        if self.is_from_where_it_left(reported) || self.is_left_over_from_another(reported) {
            return Sender::Replaced;
        }
        match (self.session.join(), &reported.lineage) {
            (Join::Fresh(pid), Lineage::Traced(lineage)) if !lineage.contains(&pid) => {
                Sender::Replaced
            }
            _ => Sender::Current,
        }
    }

    /// The transcript the conversation went on in, when `reported` is from
    /// there. A session that has reported nothing since its launch can't have
    /// moved, so then it is from one the launch replaced.
    fn moved_by(&self, reported: &Reported) -> Option<TranscriptRef> {
        if matches!(self.session, Session::Launched { .. }) {
            return None;
        }
        let conversation = reported.conversation.as_ref()?;
        let from = conversation.continues.as_ref()?;
        (self.transcript() == Some(from)).then(|| conversation.at.clone())
    }

    fn left(&self, reported: &Reported) -> bool {
        reported
            .conversation
            .as_ref()
            .is_some_and(|c| self.left_behind.contains(&c.at))
    }

    /// The process a conversation moved away from can still finish what it
    /// was doing. A session starting there, the user's prompt or a question
    /// for them is the agent having gone back to it.
    fn is_from_where_it_left(&self, reported: &Reported) -> bool {
        self.left(reported) && !reported.event.takes_the_session_up()
    }

    /// The process a conversation moved away from ends too, whether or not
    /// it was ever seen to move. One that outlived its session can't be
    /// traced, and neither can one of an agent removed since when this one
    /// joined a session already running, so all that is believed of either is
    /// the user being there.
    fn is_left_over_from_another(&self, reported: &Reported) -> bool {
        let (Some(own), Some(from)) = (self.transcript(), &reported.conversation) else {
            return false;
        };
        let continues = from.continues.as_ref() == Some(own);
        *own != from.at
            && !self.left(reported)
            && match (&reported.lineage, self.session.join()) {
                (Lineage::Untraced, _) => !reported.event.shows_the_user(),
                (Lineage::Traced(_), Join::Untraced) => {
                    !continues && !reported.event.shows_the_user()
                }
                (Lineage::Traced(_), Join::Fresh(_)) => {
                    !continues && matches!(reported.event, Event::Main(MainEvent::Ended))
                }
            }
    }

    /// Takes out the questions `event` shows were answered.
    fn answer(&mut self, event: &Event) -> Option<Denied> {
        if let Some(asker) = event.declines() {
            return self.decline(&asker);
        }
        self.asks.retain(|ask| !event.answers(ask));
        None
    }

    /// A denial says neither which call was denied nor which question that
    /// answers, and a call can be denied without having asked. So it answers
    /// one only when `asker` has one call running and one question, known to
    /// be about that call.
    fn decline(&mut self, asker: &Origin) -> Option<Denied> {
        let [call] = self.running_by(asker, &self.state) else {
            return None;
        };
        let mut own = self.asks.iter().filter(|ask| ask.asker == *asker);
        let (only, None) = (own.next()?, own.next()) else {
            return None;
        };
        let denied = match &only.answered_by {
            Answer::ToolEnding(id) if *id == call.id => id.clone(),
            Answer::ToolEnding(_) | Answer::PerhapsEnding(_) | Answer::AnyTool => return None,
        };
        self.asks.retain(|ask| ask.asker != *asker);
        Some(Denied(denied))
    }

    /// The calls `asker` has running, where `state` is the agent's own.
    fn running_by<'a>(&'a self, asker: &Origin, state: &'a State) -> &'a [Tool] {
        match (asker, state) {
            (Origin::Main, State::Working { tools }) => tools,
            (Origin::Main, _) => &[],
            (Origin::Subagent(id), _) => self.subagents.get(id).map_or(&[], Subagent::tools),
        }
    }

    fn apply(&mut self, event: Event, denied: Option<Denied>, now: SystemTime) {
        let state = std::mem::replace(&mut self.state, State::Idle);
        self.state = match event {
            Event::Main(event) => self.apply_main(event, state, denied, now),
            Event::Subagent(id, event) => self.apply_subagent(&id, event, state, denied, now),
        };
    }

    fn apply_main(
        &mut self,
        event: MainEvent,
        state: State,
        denied: Option<Denied>,
        now: SystemTime,
    ) -> State {
        match event {
            MainEvent::Launched(_) | MainEvent::Started | MainEvent::Ready => {
                self.forget_subagents();
                self.commands = None;
                State::Idle
            }
            MainEvent::Ended => {
                self.forget_subagents();
                self.commands = None;
                State::Exited
            }
            MainEvent::Compacted => state,
            MainEvent::Prompted(input) => {
                if let Input::User(_) = input {
                    self.prompts += 1;
                    self.prompt_event = self.events + 1;
                    self.keep_background();
                }
                State::Working { tools: Vec::new() }
            }
            MainEvent::Finished {
                summary,
                running,
                commands,
            } => {
                self.asks.retain(|ask| match &ask.asker {
                    Origin::Subagent(id) => running.iter().any(|b| &b.id == id),
                    Origin::Main => false,
                });
                self.track_background(&running, now);
                if let CommandListing::Listed(listed) = commands {
                    self.commands =
                        BackgroundCommands::listing(listed, self.commands.as_ref(), now);
                }
                if running.is_empty() {
                    State::Done { summary }
                } else {
                    State::Delegating
                }
            }
            MainEvent::Failed(reason) => State::Failed { reason },
            MainEvent::Interrupted => State::Interrupted,
            MainEvent::Common(Common::ToolStarted { id, tool, target }) => {
                let mut tools = running(state);
                tools.retain(|t| t.id != id);
                tools.push(Tool {
                    id,
                    name: tool,
                    target,
                    since: now,
                });
                State::Working { tools }
            }
            MainEvent::Common(Common::ToolFinished { id }) => finish(state, &id),
            MainEvent::Common(Common::Declined) => match denied {
                Some(Denied(id)) => finish(state, &id),
                None => state,
            },
            MainEvent::Common(Common::Asked { question, about }) => {
                self.ask(&Origin::Main, &question, about, &state, now);
                state
            }
        }
    }

    fn apply_subagent(
        &mut self,
        id: &AgentId,
        event: SubagentEvent,
        state: State,
        denied: Option<Denied>,
        now: SystemTime,
    ) -> State {
        let state = self.apply_subagent_event(id.clone(), event, state, denied, now);
        if let Some(subagent) = self.subagents.get_mut(id) {
            subagent.heard = now;
        }
        state
    }

    /// The subagent `id`, listed if it wasn't: finished already when its
    /// stop came first.
    fn enter(
        &mut self,
        id: AgentId,
        kind: String,
        launch: Launch,
        now: SystemTime,
    ) -> &mut Subagent {
        let stopped = self.stopped_early.remove(&id);
        self.subagents.entry(id).or_insert_with(|| {
            let mut subagent = Subagent::running(kind, None, launch, now);
            if let Some(at) = stopped {
                subagent.finish(at);
            }
            subagent
        })
    }

    fn apply_subagent_event(
        &mut self,
        id: AgentId,
        event: SubagentEvent,
        state: State,
        denied: Option<Denied>,
        now: SystemTime,
    ) -> State {
        match event {
            SubagentEvent::Started { kind } => {
                self.enter(id, kind, Launch::Foreground, now);
                state
            }
            SubagentEvent::Launched {
                tool,
                kind,
                description,
            } => {
                let subagent = self.enter(id, kind, Launch::Background, now);
                subagent.launch = Launch::Background;
                subagent.description = Some(description);
                finish(state, &tool)
            }
            SubagentEvent::Stopped => {
                match self.subagents.get_mut(&id) {
                    Some(subagent) => subagent.finish(now),
                    None => {
                        self.stopped_early.insert(id, now);
                    }
                }
                state
            }
            SubagentEvent::Common(Common::ToolStarted {
                id: tool,
                tool: name,
                target,
            }) => {
                if let Some(subagent) = self.subagents.get_mut(&id) {
                    subagent.start(Tool {
                        id: tool,
                        name,
                        target,
                        since: now,
                    });
                }
                state
            }
            SubagentEvent::Common(Common::ToolFinished { id: tool }) => {
                if let Some(subagent) = self.subagents.get_mut(&id) {
                    subagent.end(&tool);
                }
                state
            }
            SubagentEvent::Common(Common::Declined) => {
                if let (Some(subagent), Some(Denied(tool))) = (self.subagents.get_mut(&id), denied)
                {
                    subagent.end(&tool);
                }
                state
            }
            SubagentEvent::Common(Common::Asked { question, about }) => {
                self.ask(&Origin::Subagent(id), &question, about, &state, now);
                state
            }
        }
    }

    /// A newer question replaces the asker's older one with the same
    /// [`Answer`]. For questions that matched no call, nothing reported tells
    /// an older one still open from one already answered, so the one shown is
    /// the newest, which was open last. It is tied to every call the older
    /// one was, so replacing it frees nothing sooner.
    fn ask(
        &mut self,
        asker: &Origin,
        question: &str,
        about: About,
        state: &State,
        now: SystemTime,
    ) {
        let answers = self.answered_by(asker, about, state);
        self.asks
            .retain(|ask| ask.asker != *asker || !answers.contains(&ask.answered_by));
        self.asks.extend(answers.into_iter().map(|answered_by| Ask {
            asker: asker.clone(),
            question: question.into(),
            answered_by,
            since: now,
        }));
    }

    /// The finished activity's background subagents replace the ones tracked.
    fn track_background(&mut self, running: &[Background], now: SystemTime) {
        self.subagents
            .retain(|id, s| s.is_finished() || running.iter().any(|b| &b.id == id));
        for b in running
            .iter()
            .filter(|b| !self.stopped_early.contains_key(&b.id))
        {
            let subagent = self.subagents.entry(b.id.clone()).or_insert_with(|| {
                Subagent::running(b.kind.clone(), None, Launch::Background, now)
            });
            subagent.launch = Launch::Background;
            subagent.heard = now;
            if b.description.is_some() {
                subagent.description.clone_from(&b.description);
            }
        }
    }

    /// What will show `asker`'s question about `about` was answered. One that
    /// describes its call goes to every running call that fits, whether or not
    /// it has a question open: any of them may be the one asking, and a call
    /// asking again must renew its own.
    fn answered_by(&self, asker: &Origin, about: About, state: &State) -> Vec<Answer> {
        let running = self.running_by(asker, state);
        let fitting: Vec<Answer> = match about {
            About::Tool(id) => vec![Answer::ToolEnding(id)],
            About::Call { tool, target } => running
                .iter()
                .filter(|t| t.name == tool && t.target == target)
                .map(|t| Answer::ToolEnding(t.id.clone()))
                .collect(),
            About::Unknown => Vec::new(),
        };
        if !fitting.is_empty() {
            return fitting;
        }
        if running.is_empty() {
            return vec![Answer::AnyTool];
        }
        running
            .iter()
            .map(|t| Answer::PerhapsEnding(t.id.clone()))
            .collect()
    }

    /// Drops what only the foreground held: its subagents, and every question
    /// except those of the background subagents still running.
    fn keep_background(&mut self) {
        self.subagents
            .retain(|_, s| s.launch == Launch::Background && !s.is_finished());
        self.stopped_early.clear();
        let subagents = &self.subagents;
        self.asks.retain(|ask| match &ask.asker {
            Origin::Subagent(id) => subagents.contains_key(id),
            Origin::Main => false,
        });
    }

    fn forget_subagents(&mut self) {
        self.subagents.clear();
        self.stopped_early.clear();
        self.asks.clear();
    }

    /// Why typed text could land in a menu or nowhere, if it could. A
    /// question that is open takes it as an answer, and so does a startup
    /// dialog a session that only just reported starting may still show.
    /// Working isn't a reason: the harness queues what is typed
    /// mid-activity. A permission prompt not reported yet, and a menu a
    /// `/` or `!` command opens, are not detected.
    pub fn hold(&self, now: SystemTime) -> Option<Hold> {
        if matches!(self.state, State::Exited) {
            return Some(Hold::Ended);
        }
        if !self.asks.is_empty() {
            return Some(Hold::Asking);
        }
        self.boot(now).map(|_| Hold::Booting)
    }

    /// What stopping the agent now would interrupt, if anything. A question
    /// open or a session still coming up counts, as it does for [`hold`](Self::hold).
    pub fn busy(&self, now: SystemTime) -> Option<Busy> {
        match self.hold(now) {
            Some(Hold::Asking) => Some(Busy::Asking),
            Some(Hold::Booting) => Some(Busy::Booting),
            Some(Hold::Ended) => None,
            None => match self.state {
                State::Working { .. } => Some(Busy::Working),
                State::Delegating => Some(Busy::Delegating),
                State::Idle
                | State::Done { .. }
                | State::Failed { .. }
                | State::Interrupted
                | State::Exited => None,
            },
        }
    }

    /// Whether the session is still coming up, which the card shows as
    /// starting and typed text is refused for. A launch that reports nothing
    /// for [`LAUNCH_GRACE`] is taken to have failed, and a session that just
    /// reported starting is quiet for [`BOOT_QUIET`] for a startup dialog.
    pub fn boot(&self, now: SystemTime) -> Option<Boot> {
        match self.session {
            Session::Launched { at, .. }
                if now
                    .duration_since(at)
                    .is_ok_and(|waited| waited < LAUNCH_GRACE) =>
            {
                Some(Boot::Launching { since: at })
            }
            Session::Booting { .. }
                if now
                    .duration_since(self.heard)
                    .is_ok_and(|quiet| quiet < BOOT_QUIET) =>
            {
                Some(Boot::Starting { since: self.heard })
            }
            Session::Launched { .. }
            | Session::LaunchReported { .. }
            | Session::Booting { .. }
            | Session::Live { .. } => None,
        }
    }

    /// How subagent `id` stands as of `now`. One with a question open is
    /// waiting on the user, not lost.
    pub fn liveness(&self, id: &AgentId, now: SystemTime) -> Option<Liveness<'_>> {
        let waiting = if self
            .asks
            .iter()
            .any(|ask| matches!(&ask.asker, Origin::Subagent(asker) if asker == id))
        {
            Waiting::On
        } else {
            Waiting::Off
        };
        Some(self.subagents.get(id)?.liveness(now, waiting))
    }

    fn count(&self, now: SystemTime, wanted: impl Fn(Liveness<'_>) -> bool) -> usize {
        self.subagents
            .keys()
            .filter_map(|id| self.liveness(id, now))
            .filter(|l| wanted(*l))
            .count()
    }

    /// How many subagents are running as of `now`.
    pub fn running(&self, now: SystemTime) -> usize {
        self.count(now, |l| matches!(l, Liveness::Running { .. }))
    }

    /// How many subagents are recorded as running but have gone quiet.
    pub fn lost(&self, now: SystemTime) -> usize {
        self.count(now, |l| matches!(l, Liveness::Lost { .. }))
    }

    /// The question that's waited longest, if any, and how many others wait.
    pub fn waiting(&self) -> Option<Questions<'_>> {
        let first = self.asks.first()?;
        let is_shared = self.asks[1..].iter().any(|ask| ask.is_one_with(first));
        let call = match &first.answered_by {
            Answer::ToolEnding(id) if !is_shared => Some(id),
            Answer::ToolEnding(_) | Answer::PerhapsEnding(_) | Answer::AnyTool => None,
        };
        Some(Questions {
            oldest: OpenQuestion {
                asker: &first.asker,
                text: &first.question,
                since: first.since,
                call,
            },
            more: self
                .asks
                .windows(2)
                .filter(|pair| !pair[0].is_one_with(&pair[1]))
                .count(),
        })
    }

    /// The user has looked at it: a finished activity stops being news. This
    /// isn't news from the harness, so it doesn't count as hearing from it.
    #[must_use]
    pub fn acknowledged(self, now: SystemTime) -> Self {
        match self.state {
            State::Done { .. } => Self {
                state: State::Idle,
                since: now,
                ..self
            },
            _ => self,
        }
    }

    /// The tool most recently started, if any is running.
    pub fn current_tool(&self) -> Option<&Tool> {
        match &self.state {
            State::Working { tools } => tools.last(),
            _ => None,
        }
    }

    /// Working or delegating with no tool running, its own or a subagent's,
    /// and nothing heard for [`STALE_AFTER`]: probably interrupted without
    /// the harness saying so, stuck, or its subagents died with the session.
    pub fn stale(&self, now: SystemTime) -> bool {
        let quiet = quiet(self.heard, now);
        let subagent_busy = self.subagents.values().any(|s| !s.tools().is_empty());
        match &self.state {
            State::Working { tools } => tools.is_empty() && !subagent_busy && quiet,
            State::Delegating => !subagent_busy && quiet,
            _ => false,
        }
    }
}

/// The commands in an activity file, or none when the block can't be read,
/// so a bad one costs the commands and not the activity.
fn readable_commands<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<BackgroundCommands>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).ok())
}

/// A question as an activity file holds it. A guess is written as the end of
/// its call with `placed` beside it, so a binary from before guesses were told
/// apart still reads the file and waits for that call.
#[derive(Clone, Serialize, Deserialize)]
struct FiledAsk {
    asker: Origin,
    question: String,
    answered_by: FiledAnswer,
    since: SystemTime,
    #[serde(default)]
    placed: Placed,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum FiledAnswer {
    ToolEnding(ToolId),
    AnyTool,
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Placed {
    #[default]
    Named,
    Assumed,
}

impl From<Ask> for FiledAsk {
    fn from(ask: Ask) -> Self {
        let (answered_by, placed) = match ask.answered_by {
            Answer::ToolEnding(id) => (FiledAnswer::ToolEnding(id), Placed::Named),
            Answer::PerhapsEnding(id) => (FiledAnswer::ToolEnding(id), Placed::Assumed),
            Answer::AnyTool => (FiledAnswer::AnyTool, Placed::Named),
        };
        Self {
            asker: ask.asker,
            question: ask.question,
            answered_by,
            since: ask.since,
            placed,
        }
    }
}

impl From<FiledAsk> for Ask {
    fn from(filed: FiledAsk) -> Self {
        let answered_by = match (filed.answered_by, filed.placed) {
            (FiledAnswer::ToolEnding(id), Placed::Named) => Answer::ToolEnding(id),
            (FiledAnswer::ToolEnding(id), Placed::Assumed) => Answer::PerhapsEnding(id),
            (FiledAnswer::AnyTool, Placed::Named | Placed::Assumed) => Answer::AnyTool,
        };
        Self {
            asker: filed.asker,
            question: filed.question,
            answered_by,
            since: filed.since,
        }
    }
}

/// An activity file as written by any version, including ones that kept a
/// single question in the state and ones that spread the session over
/// `booting`, `launcher` and `launched`.
#[derive(Deserialize)]
struct Stored {
    state: StoredState,
    since: SystemTime,
    prompt: Option<String>,
    #[serde(default)]
    prompts: u64,
    #[serde(default)]
    prompt_event: u64,
    heard: SystemTime,
    events: u64,
    #[serde(default)]
    asks: Vec<Ask>,
    #[serde(default)]
    subagents: BTreeMap<AgentId, StoredSubagent>,
    #[serde(default, deserialize_with = "readable_commands")]
    commands: Option<BackgroundCommands>,
    #[serde(default)]
    stopped_early: BTreeMap<AgentId, SystemTime>,
    #[serde(default)]
    session: Option<Session>,
    #[serde(default)]
    transcript: Option<TranscriptRef>,
    #[serde(default)]
    talk: Option<Talk>,
    #[serde(default)]
    title: Option<GivenTitle>,
    #[serde(default)]
    left_behind: BTreeSet<TranscriptRef>,
    #[serde(default)]
    earlier: Option<BTreeMap<TranscriptRef, SystemTime>>,
    #[serde(default)]
    interrupts: InterruptSignal,
    #[serde(default)]
    booting: bool,
    #[serde(default)]
    launcher: Option<u32>,
    #[serde(default)]
    launched: Option<SystemTime>,
}

/// What an activity file holds. The fields `session` replaced are written
/// too, derived from it, so a binary from before it still reads a booting
/// agent as booting.
#[derive(Serialize)]
struct Written {
    state: State,
    since: SystemTime,
    prompt: Option<String>,
    prompts: u64,
    prompt_event: u64,
    heard: SystemTime,
    events: u64,
    asks: Vec<Ask>,
    subagents: BTreeMap<AgentId, Subagent>,
    commands: Option<BackgroundCommands>,
    stopped_early: BTreeMap<AgentId, SystemTime>,
    session: Session,
    transcript: Option<TranscriptRef>,
    talk: Option<Talk>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<GivenTitle>,
    left_behind: BTreeSet<TranscriptRef>,
    earlier: BTreeMap<TranscriptRef, SystemTime>,
    interrupts: InterruptSignal,
    booting: bool,
    launcher: Option<u32>,
    launched: Option<SystemTime>,
}

impl From<Activity> for Written {
    fn from(activity: Activity) -> Self {
        let launcher = match activity.session.join() {
            Join::Fresh(pid) => Some(pid.get()),
            Join::Untraced => None,
        };
        let (transcript, talk, prompt, title) = match activity.current {
            Some(InConversation {
                current: Current { at, talk },
                prompt,
                title,
            }) => (Some(at), Some(talk), prompt, title),
            None => (None, None, None, None),
        };
        Self {
            state: activity.state,
            since: activity.since,
            prompt,
            prompts: activity.prompts,
            prompt_event: activity.prompt_event,
            heard: activity.heard,
            events: activity.events,
            asks: activity.asks,
            subagents: activity.subagents,
            commands: activity.commands,
            stopped_early: activity.stopped_early,
            session: activity.session,
            transcript,
            talk,
            title,
            left_behind: activity.left_behind,
            earlier: activity.earlier,
            interrupts: activity.interrupts,
            booting: activity.session.is_booting(),
            launcher,
            launched: activity.session.launched_at(),
        }
    }
}

/// A subagent with `tools` and `finished` written beside `status`, for the
/// same reason.
#[derive(Serialize)]
struct WrittenSubagent {
    kind: String,
    description: Option<String>,
    launch: Launch,
    since: SystemTime,
    tools: Vec<Tool>,
    finished: Option<SystemTime>,
    heard: SystemTime,
    status: SubagentStatus,
}

impl From<Subagent> for WrittenSubagent {
    fn from(subagent: Subagent) -> Self {
        let finished = match subagent.status {
            SubagentStatus::Running { .. } => None,
            SubagentStatus::Finished { at } => Some(at),
        };
        Self {
            tools: subagent.tools().to_vec(),
            finished,
            heard: subagent.heard,
            kind: subagent.kind,
            description: subagent.description,
            launch: subagent.launch,
            since: subagent.since,
            status: subagent.status,
        }
    }
}

/// A subagent as written by any version, including ones that kept `tools`
/// and `finished` apart.
#[derive(Deserialize)]
struct StoredSubagent {
    kind: String,
    description: Option<String>,
    launch: Launch,
    #[serde(default)]
    tools: Vec<Tool>,
    since: SystemTime,
    #[serde(default)]
    finished: Option<SystemTime>,
    #[serde(default)]
    heard: Option<SystemTime>,
    #[serde(default)]
    status: Option<SubagentStatus>,
}

impl StoredSubagent {
    /// A file from before `heard` was kept says nothing about when the
    /// subagent was last heard from, so it counts from when its agent last
    /// reported, which is `agent_heard`, rather than showing every one of
    /// them lost at once.
    fn into_subagent(self, agent_heard: SystemTime) -> Subagent {
        let status = self.status.unwrap_or(match self.finished {
            Some(at) => SubagentStatus::Finished { at },
            None => SubagentStatus::Running { tools: self.tools },
        });
        Subagent {
            kind: self.kind,
            description: self.description,
            launch: self.launch,
            since: self.since,
            heard: self.heard.unwrap_or(agent_heard),
            status,
        }
    }
}

fn legacy_session(booting: bool, launcher: Option<u32>, launched: Option<SystemTime>) -> Session {
    let join = launcher
        .and_then(Pid::new)
        .map_or(Join::Untraced, Join::Fresh);
    match (launched, booting) {
        (Some(at), true) => Session::Launched { join, at },
        (Some(at), false) => Session::LaunchReported { join, at },
        (None, true) => Session::Booting { join },
        (None, false) => Session::Live { join },
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StoredState {
    Current(State),
    Legacy(Legacy),
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Legacy {
    Asking { question: String },
}

impl From<Stored> for Activity {
    fn from(stored: Stored) -> Self {
        let Stored {
            state,
            since,
            prompt,
            prompts,
            prompt_event,
            heard,
            events,
            mut asks,
            subagents,
            commands,
            stopped_early,
            session,
            transcript,
            talk,
            title,
            left_behind,
            earlier,
            interrupts,
            booting,
            launcher,
            launched,
        } = stored;
        let state = match state {
            StoredState::Current(state) => state,
            StoredState::Legacy(Legacy::Asking { question }) => {
                asks.push(Ask {
                    asker: Origin::Main,
                    question,
                    answered_by: Answer::AnyTool,
                    since,
                });
                State::Working { tools: Vec::new() }
            }
        };
        let talk = talk.unwrap_or(match (prompts, &prompt) {
            (0, None) => Talk::Unspoken,
            _ => Talk::Spoken,
        });
        Self {
            state,
            since,
            prompts,
            prompt_event,
            heard,
            events,
            asks,
            subagents: subagents
                .into_iter()
                .map(|(id, subagent)| (id, subagent.into_subagent(heard)))
                .collect(),
            commands,
            stopped_early,
            session: session.unwrap_or_else(|| legacy_session(booting, launcher, launched)),
            current: transcript.map(|at| InConversation {
                current: Current { at, talk },
                prompt: prompt.filter(|_| talk == Talk::Spoken),
                title,
            }),
            earlier: earlier
                .unwrap_or_else(|| left_behind.iter().map(|at| (at.clone(), heard)).collect()),
            left_behind,
            interrupts,
        }
    }
}

/// The tools still running in `state`.
fn running(state: State) -> Vec<Tool> {
    match state {
        State::Working { tools } => tools,
        _ => Vec::new(),
    }
}

fn finish(state: State, id: &ToolId) -> State {
    match state {
        State::Working { mut tools } => {
            tools.retain(|t| &t.id != id);
            State::Working { tools }
        }
        State::Delegating => State::Delegating,
        State::Interrupted => State::Interrupted,
        State::Idle | State::Done { .. } | State::Failed { .. } | State::Exited => {
            State::Working { tools: Vec::new() }
        }
    }
}

fn same_kind(a: &State, b: &State) -> bool {
    std::mem::discriminant(a) == std::mem::discriminant(b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::{CallSeen, CallsSeen, Probe};

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    fn run(events: Vec<(u64, Reported)>) -> Activity {
        let mut activity = None;
        for (secs, reported) in events {
            activity = Some(Activity::next(activity, reported, at(secs)));
        }
        activity.expect("succeeds")
    }

    fn main(event: impl Into<MainEvent>) -> Reported {
        Reported::main(event)
    }

    fn in_one(reported: Reported) -> Reported {
        reported.at_transcript(Some(TranscriptRef::new("one")))
    }

    fn sub(id: &str, event: impl Into<SubagentEvent>) -> Reported {
        Reported::subagent(AgentId::new(id), event)
    }

    fn pid(raw: u32) -> Pid {
        Pid::new(raw).expect("nonzero")
    }

    fn fresh(raw: u32) -> MainEvent {
        launched_into("old", Join::Fresh(pid(raw)))
    }

    fn untraced() -> MainEvent {
        MainEvent::Launched(Launched::Marked)
    }

    fn unspoken(at: &str) -> Current {
        Current {
            at: TranscriptRef::new(at),
            talk: Talk::Unspoken,
        }
    }

    fn launched_into(at: &str, join: Join) -> MainEvent {
        MainEvent::Launched(Launched::Into {
            join,
            opens: unspoken(at),
            run: Run::Again,
        })
    }

    fn start(id: &str, tool: &str) -> Common {
        Common::ToolStarted {
            id: ToolId::new(id),
            tool: tool.into(),
            target: None,
        }
    }

    fn end(id: &str) -> Common {
        Common::ToolFinished {
            id: ToolId::new(id),
        }
    }

    fn user(text: &str) -> MainEvent {
        MainEvent::Prompted(Input::User(text.into()))
    }

    fn asked(question: &str) -> Common {
        Common::Asked {
            question: question.into(),
            about: About::Unknown,
        }
    }

    fn finished(running: &[&str]) -> MainEvent {
        finished_with(running, &[])
    }

    fn command(id: &str, line: &str) -> ListedCommand {
        ListedCommand {
            id: id.parse().expect("shows"),
            command: line.parse().expect("not blank"),
            description: None,
        }
    }

    fn listing(commands: Vec<ListedCommand>) -> MainEvent {
        MainEvent::Finished {
            summary: None,
            running: Vec::new(),
            commands: CommandListing::Listed(commands),
        }
    }

    fn unknown_listing() -> MainEvent {
        MainEvent::Finished {
            summary: None,
            running: Vec::new(),
            commands: CommandListing::Unknown,
        }
    }

    fn running_at_least(activity: &Activity) -> Vec<(&str, Duration)> {
        activity
            .commands()
            .map(|commands| {
                commands
                    .iter()
                    .map(|c| (c.id.as_str(), c.running_at_least))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn tracked(activity: &Activity) -> Vec<&str> {
        activity
            .commands()
            .map(|commands| commands.iter().map(|c| c.id.as_str()).collect())
            .unwrap_or_default()
    }

    fn finished_with(running: &[&str], commands: &[&str]) -> MainEvent {
        MainEvent::Finished {
            summary: None,
            commands: CommandListing::Listed(
                commands.iter().map(|id| command(id, "sleep 9")).collect(),
            ),
            running: running
                .iter()
                .map(|id| Background {
                    id: AgentId::new(*id),
                    kind: "general-purpose".into(),
                    description: None,
                })
                .collect(),
        }
    }

    fn started() -> SubagentEvent {
        SubagentEvent::Started {
            kind: "general-purpose".into(),
        }
    }

    fn stopped() -> SubagentEvent {
        SubagentEvent::Stopped
    }

    fn launched(tool: &str) -> SubagentEvent {
        SubagentEvent::Launched {
            tool: ToolId::new(tool),
            kind: "general-purpose".into(),
            description: "review".into(),
        }
    }

    fn questions(activity: &Activity) -> Vec<&str> {
        activity.asks.iter().map(|a| a.question.as_str()).collect()
    }

    #[test]
    fn only_a_prompt_from_the_user_begins_an_activity_even_when_it_repeats_the_words() {
        let working = run(vec![
            (0, main(MainEvent::Started)),
            (1, main(user("fix it"))),
        ]);
        let next = |before: &Activity, event: MainEvent| {
            Activity::next(Some(before.clone()), main(event), at(9))
        };
        let done = next(&working, finished(&[]));
        assert!(
            !done.has_new_prompt_since(&working),
            "finishing is not beginning"
        );
        assert!(next(&working, user("and this")).has_new_prompt_since(&working));
        assert!(
            next(&done, user("fix it")).has_new_prompt_since(&done),
            "the same words again"
        );

        let delegating = next(&working, finished(&["a"]));
        let back = next(&delegating, MainEvent::Prompted(Input::Notification));
        assert!(
            !back.has_new_prompt_since(&delegating),
            "a subagent's result"
        );
        let woken = next(&done, MainEvent::Prompted(Input::Notification));
        assert!(!woken.has_new_prompt_since(&done), "a wake-up after rest");
        let restarted = next(&done, MainEvent::Started);
        assert!(
            !restarted.has_new_prompt_since(&done),
            "the session starting again"
        );
    }

    #[test]
    fn an_activity_works_through_tools_and_finishes_unseen() {
        let activity = run(vec![
            (0, main(MainEvent::Started)),
            (10, in_one(main(user("fix it")))),
            (12, main(start("t1", "Bash"))),
            (40, main(end("t1"))),
        ]);
        assert_eq!(activity.state, State::Working { tools: Vec::new() });
        assert_eq!(
            activity.since,
            at(10),
            "moving between tools isn't a new state"
        );
        assert_eq!(activity.prompt(), Some("fix it"));
        let done = Activity::next(
            Some(activity),
            main(MainEvent::Finished {
                summary: Some("Fixed.".into()),
                running: Vec::new(),
                commands: CommandListing::Unknown,
            }),
            at(50),
        );
        assert_eq!(
            (done.state.clone(), done.since),
            (
                State::Done {
                    summary: Some("Fixed.".into())
                },
                at(50)
            )
        );
        let seen = done.clone().acknowledged(at(60));
        assert_eq!(
            (seen.state, seen.heard, seen.events),
            (State::Idle, done.heard, done.events),
            "seeing isn't news"
        );
    }

    #[test]
    fn parallel_tools_are_tracked_apart() {
        let activity = run(vec![
            (0, main(start("a", "Task"))),
            (1, main(start("b", "Task"))),
            (5, main(end("a"))),
        ]);
        assert_eq!(activity.current_tool().map(|t| t.id.as_str()), Some("b"));
        assert!(!activity.stale(at(900)), "the other task is still running");
    }

    #[test]
    fn a_permission_prompt_is_answered_when_its_tool_ends() {
        let asking = run(vec![
            (0, main(user("go"))),
            (1, main(start("t", "Bash"))),
            (
                2,
                main(Common::Asked {
                    question: "Bash: cargo build".into(),
                    about: About::Call {
                        tool: "Bash".into(),
                        target: None,
                    },
                }),
            ),
            (3, sub("x", launched("other"))),
            (4, main(end("parallel"))),
        ]);
        assert_eq!(
            questions(&asking),
            ["Bash: cargo build"],
            "other tools ending isn't an answer"
        );
        let ran = Activity::next(Some(asking), main(end("t")), at(9));
        assert_eq!(questions(&ran), [""; 0]);
        assert_eq!(
            (ran.state, ran.since),
            (State::Working { tools: Vec::new() }, at(0)),
            "asking isn't a new state"
        );
    }

    #[test]
    fn a_question_without_a_tool_is_answered_by_the_askers_next_tool() {
        let answered = run(vec![
            (0, main(asked("Which DB?"))),
            (5, main(start("t", "Read"))),
        ]);
        assert_eq!(questions(&answered), [""; 0]);
    }

    #[test]
    fn only_whoever_asked_can_answer() {
        let asking = run(vec![
            (0, main(start("agent", "Agent"))),
            (1, sub("a", started())),
            (1, sub("b", started())),
            (2, sub("a", start("x", "Bash"))),
            (3, sub("a", asked("Bash: rm -rf target"))),
            (4, sub("b", start("y", "Read"))),
            (5, sub("b", stopped())),
            (6, main(MainEvent::Compacted)),
        ]);
        assert_eq!(questions(&asking), ["Bash: rm -rf target"]);
        let answered = Activity::next(Some(asking), sub("a", end("x")), at(7));
        assert_eq!(questions(&answered), [""; 0]);
        assert_eq!(
            answered.current_tool().map(|t| t.name.as_str()),
            Some("Agent")
        );
    }

    #[test]
    fn several_questions_wait_side_by_side() {
        let both = run(vec![
            (0, main(start("t", "Agent"))),
            (1, sub("a", launched("t"))),
            (1, sub("a", started())),
            (2, sub("a", asked("Bash: cargo test"))),
            (3, main(start("u", "Bash"))),
            (4, main(asked("Bash: git push"))),
        ]);
        assert_eq!(
            both.waiting().map(|w| (w.oldest.text, w.more)),
            Some(("Bash: cargo test", 1)),
            "longest wait first"
        );
        let one = Activity::next(Some(both), main(end("u")), at(5));
        assert_eq!(questions(&one), ["Bash: cargo test"]);
        let delegating = Activity::next(Some(one), main(finished(&["a"])), at(6));
        assert_eq!(
            (delegating.state.clone(), questions(&delegating)),
            (State::Delegating, vec!["Bash: cargo test"]),
            "a background subagent's prompt outlives the activity"
        );
        let done = Activity::next(Some(delegating), main(finished(&[])), at(7));
        assert_eq!(questions(&done), [""; 0], "its subagent is gone");
    }

    #[test]
    fn a_permission_prompt_belongs_to_the_call_it_names() {
        let asking = run(vec![
            (0, main(start("rm", "Bash"))),
            (1, main(start("read", "Read"))),
            (
                2,
                main(Common::Asked {
                    question: "Bash: rm -rf target".into(),
                    about: About::Call {
                        tool: "Bash".into(),
                        target: None,
                    },
                }),
            ),
            (3, main(end("read"))),
        ]);
        assert_eq!(
            questions(&asking),
            ["Bash: rm -rf target"],
            "the parallel Read ending isn't an answer"
        );
        let declined = Activity::next(Some(asking), main(Common::Declined), at(4));
        assert_eq!(questions(&declined), [""; 0]);
        assert_eq!(
            declined.current_tool(),
            None,
            "the declined call isn't running"
        );
    }

    #[test]
    fn a_new_prompt_drops_questions_from_subagents_it_interrupted() {
        let next = run(vec![
            (0, main(start("t", "Agent"))),
            (1, sub("a", started())),
            (2, sub("a", asked("Bash: ls"))),
            (3, sub("b", launched("u"))),
            (4, sub("b", asked("Bash: pwd"))),
            (9, main(user("never mind"))),
        ]);
        assert_eq!(
            questions(&next),
            ["Bash: pwd"],
            "the background one still waits"
        );
    }

    #[test]
    fn an_activity_left_waiting_on_background_subagents_is_delegating_until_they_report_back() {
        let delegating = run(vec![
            (0, main(user("review it"))),
            (1, main(start("t", "Agent"))),
            (2, sub("a", launched("t"))),
            (3, sub("a", started())),
            (4, main(finished(&["a"]))),
            (60, sub("a", start("x", "Read"))),
        ]);
        assert_eq!(delegating.state, State::Delegating);
        let subagent = &delegating.subagents[&AgentId::new("a")];
        assert_eq!(
            (
                subagent.launch,
                subagent.description.as_deref(),
                subagent.since
            ),
            (Launch::Background, Some("review"), at(2)),
            "a start after the launch keeps when it began"
        );
        let handed_back = run(vec![
            (0, in_one(main(user("review it")))),
            (1, sub("a", launched("t"))),
            (3, main(finished(&["a"]))),
            (90, main(MainEvent::Prompted(Input::Notification))),
            (91, sub("a", stopped())),
        ]);
        assert_eq!(
            handed_back.prompt(),
            Some("review it"),
            "a notification isn't the user's prompt"
        );
        assert_eq!(handed_back.running(at(92)), 0);
        assert!(
            handed_back.subagents[&AgentId::new("a")].is_finished(),
            "the finished one stays until the next prompt"
        );
        let done = Activity::next(Some(handed_back), main(finished(&[])), at(95));
        assert_eq!(done.state, State::Done { summary: None });
    }

    #[test]
    fn a_subagent_asking_after_the_activity_stays_delegating() {
        let asking = run(vec![
            (0, sub("a", launched("t"))),
            (1, main(finished(&["a"]))),
            (2, sub("a", start("x", "Bash"))),
            (5, sub("a", asked("Bash: cargo test"))),
        ]);
        assert_eq!(
            (asking.state.clone(), questions(&asking)),
            (State::Delegating, vec!["Bash: cargo test"])
        );
        let answered = Activity::next(Some(asking), sub("a", end("x")), at(9));
        assert_eq!((answered.state, answered.since), (State::Delegating, at(1)));
    }

    fn lost_after() -> u64 {
        STALE_AFTER.as_secs() + 1
    }

    #[test]
    fn a_background_subagent_nobody_has_heard_from_stops_counting_as_running() {
        let a = run(vec![
            (0, main(user("review it"))),
            (1, sub("a", launched("t"))),
            (2, main(finished(&["a"]))),
        ]);
        let a_id = AgentId::new("a");
        assert_eq!(a.running(at(2 + STALE_AFTER.as_secs())), 1);
        let later = at(2 + lost_after());
        assert_eq!(a.running(later), 0);
        assert_eq!(
            a.liveness(&a_id, later),
            Some(Liveness::Lost { since: at(2) })
        );
    }

    #[test]
    fn a_quiet_subagent_with_a_tool_running_is_not_lost() {
        let a = run(vec![
            (1, sub("a", launched("t"))),
            (2, sub("a", start("x", "Bash"))),
        ]);
        assert_eq!(a.running(at(2 + 10 * lost_after())), 1);
    }

    #[test]
    fn a_lost_subagent_that_reports_again_is_running_again() {
        let lost = run(vec![(1, sub("a", launched("t")))]);
        assert_eq!(lost.running(at(1 + lost_after())), 0);
        let back = Activity::next(Some(lost), sub("a", started()), at(1 + lost_after()));
        assert_eq!(back.running(at(2 + lost_after())), 1);
    }

    #[test]
    fn a_finished_activity_listing_a_subagent_as_running_vouches_for_it() {
        let a = run(vec![
            (1, sub("a", launched("t"))),
            (2 + lost_after(), main(finished(&["a"]))),
        ]);
        assert_eq!(a.running(at(3 + lost_after())), 1);
    }

    #[test]
    fn a_finished_activity_drops_a_background_subagent_it_does_not_list() {
        let a = run(vec![
            (1, sub("a", launched("t"))),
            (2, sub("b", launched("u"))),
            (3, main(finished(&["b"]))),
        ]);
        assert_eq!(
            a.subagents.keys().map(AgentId::as_str).collect::<Vec<_>>(),
            ["b"]
        );
    }

    #[test]
    fn a_stop_that_arrives_before_the_start_leaves_the_subagent_finished() {
        let a = run(vec![
            (1, sub("a", stopped())),
            (2, sub("a", started())),
            (3, sub("a", start("x", "Bash"))),
        ]);
        assert_eq!(a.running(at(3)), 0);
        assert_eq!(
            a.liveness(&AgentId::new("a"), at(3)),
            Some(Liveness::Finished { at: at(1) })
        );
    }

    #[test]
    fn a_background_launch_after_its_stop_keeps_it_finished_and_described() {
        let a = run(vec![(1, sub("a", stopped())), (2, sub("a", launched("t")))]);
        let subagent = &a.subagents[&AgentId::new("a")];
        assert!(subagent.is_finished());
        assert_eq!(
            (subagent.launch, subagent.label()),
            (Launch::Background, Some("review"))
        );
    }

    #[test]
    fn a_stop_for_a_subagent_nothing_listed_is_never_drawn_or_counted() {
        let a = run(vec![(1, main(user("go"))), (2, sub("late", stopped()))]);
        assert!(a.subagents.is_empty());
        assert_eq!(a.running(at(3)), 0);
    }

    #[test]
    fn a_listing_of_running_background_subagents_cannot_revive_one_that_already_stopped() {
        let a = run(vec![
            (1, main(user("go"))),
            (2, sub("late", stopped())),
            (3, main(finished(&["late"]))),
        ]);
        assert!(a.subagents.is_empty(), "{:?}", a.subagents);
    }

    #[test]
    fn a_new_session_forgets_the_stops_it_was_holding() {
        let a = run(vec![
            (1, sub("a", stopped())),
            (2, main(MainEvent::Started)),
            (3, sub("a", started())),
        ]);
        assert_eq!(a.running(at(3)), 1);
    }

    #[test]
    fn a_subagent_asking_is_waiting_not_lost() {
        let a = run(vec![
            (1, sub("a", launched("t"))),
            (2, sub("a", asked("Bash: rm -rf target"))),
        ]);
        let later = at(2 + 10 * lost_after());
        assert_eq!(a.running(later), 1);
        assert_eq!(a.lost(later), 0);
        let answered = Activity::next(Some(a), sub("a", end("x")), later);
        assert_eq!(answered.lost(later), 0, "answering is hearing from it");
    }

    #[test]
    fn a_subagent_stored_without_when_it_was_heard_counts_from_when_its_agent_last_reported() {
        let time = r#"{"secs_since_epoch":10,"nanos_since_epoch":0}"#;
        let a = old_file(&format!(
            r#","subagents":{{"a":{{"kind":"Explore","description":null,"launch":"background","since":{time},"tools":[]}}}}"#
        ));
        assert_eq!(
            a.lost(at(10 + lost_after())),
            0,
            "counted from when its agent last reported, not from when it began"
        );
        assert_eq!(a.lost(at(20 + lost_after())), 1);
    }

    #[test]
    fn a_subagent_keeps_when_it_was_heard_through_a_round_trip() {
        let a = run(vec![(1, sub("a", launched("t"))), (9, sub("a", started()))]);
        let json = serde_json::to_string(&a).expect("serializes");
        let back: Activity = serde_json::from_str(&json).expect("parses");
        assert_eq!(back.subagents[&AgentId::new("a")].heard, at(9));
    }

    #[test]
    fn a_subagent_that_stops_takes_its_question_with_it() {
        let gone = run(vec![
            (0, sub("a", started())),
            (1, sub("a", asked("Bash: ls"))),
            (2, sub("a", stopped())),
        ]);
        assert_eq!(questions(&gone), [""; 0]);
    }

    #[test]
    fn a_foreground_subagent_keeps_its_tool_running() {
        let working = run(vec![
            (0, main(start("t", "Agent"))),
            (1, sub("a", started())),
            (700, sub("a", start("x", "Bash"))),
        ]);
        assert_eq!(
            working.subagents[&AgentId::new("a")].launch,
            Launch::Foreground
        );
        assert!(!working.stale(at(2000)), "the Agent tool is still running");
        let back = run(vec![
            (0, main(start("t", "Agent"))),
            (1, sub("a", started())),
            (5, sub("a", stopped())),
            (6, main(end("t"))),
        ]);
        assert_eq!(back.running(at(6)), 0);
        let next = Activity::next(
            Some(back),
            Reported::main(MainEvent::Prompted(Input::User("again".into()))),
            at(6),
        );
        assert_eq!(
            next.subagents,
            BTreeMap::new(),
            "the next prompt clears them"
        );
    }

    #[test]
    fn the_foreground_subagents_of_an_interrupted_activity_are_dropped_by_the_next_prompt() {
        let next = run(vec![
            (0, main(start("t", "Agent"))),
            (1, sub("a", started())),
            (2, sub("b", launched("u"))),
            (9, main(user("try again"))),
        ]);
        assert_eq!(
            next.subagents.keys().collect::<Vec<_>>(),
            [&AgentId::new("b")]
        );
    }

    #[test]
    fn delegating_goes_stale_only_when_no_subagent_is_running_a_tool() {
        let quiet = run(vec![
            (0, sub("a", launched("t"))),
            (1, main(finished(&["a"]))),
        ]);
        assert!(!quiet.stale(at(200)));
        assert!(
            quiet.stale(at(400)),
            "interrupted, or its subagents died with the session"
        );
        let building = run(vec![
            (0, sub("a", launched("t"))),
            (1, main(finished(&["a"]))),
            (2, sub("a", start("x", "Bash"))),
        ]);
        assert!(
            !building.stale(at(3600)),
            "a subagent's long build isn't stuck"
        );
    }

    #[test]
    fn a_new_or_ended_session_forgets_its_subagents_and_questions() {
        let resumed = run(vec![
            (0, sub("a", launched("t"))),
            (1, main(finished(&["a"]))),
            (2, sub("a", asked("Bash: ls"))),
            (9, main(MainEvent::Started)),
        ]);
        assert!(resumed.subagents.is_empty() && resumed.asks.is_empty());
        let stopped = run(vec![(0, sub("a", launched("t"))), (9, main(finished(&[])))]);
        assert!(
            stopped.subagents.is_empty(),
            "the activity's end says what's still running"
        );
    }

    #[test]
    fn compacting_keeps_what_it_was_doing() {
        let compacting = run(vec![
            (0, main(start("t", "Read"))),
            (5, main(MainEvent::Compacted)),
        ]);
        assert_eq!(
            compacting.current_tool().map(|t| t.name.as_str()),
            Some("Read")
        );
        assert_eq!((compacting.heard, compacting.events), (at(5), 2));
    }

    #[test]
    fn seeing_only_clears_done() {
        let asking = run(vec![(0, main(asked("run rm?")))]).acknowledged(at(5));
        assert_eq!(questions(&asking), ["run rm?"]);
    }

    #[test]
    fn only_an_idle_wait_without_a_tool_goes_stale() {
        let thinking = run(vec![(0, main(user("go")))]);
        assert!(!thinking.stale(at(120)));
        assert!(thinking.stale(at(400)));
        let building = run(vec![(0, main(start("t", "Bash")))]);
        assert!(!building.stale(at(3600)), "a long build isn't stuck");
    }

    #[test]
    fn files_from_earlier_versions_still_load() {
        let time = r#"{"secs_since_epoch":0,"nanos_since_epoch":0}"#;
        let old = format!(
            r#"{{"state":{{"kind":"asking","question":"run rm?"}},"since":{time},"prompt":null,"heard":{time},"events":3}}"#
        );
        let activity: Activity = serde_json::from_str(&old).expect("json");
        assert_eq!(
            (activity.events, questions(&activity)),
            (3, vec!["run rm?"])
        );
        let working = format!(
            r#"{{"state":{{"kind":"working","tools":[]}},"since":{time},"prompt":"go","heard":{time},"events":1}}"#
        );
        let activity: Activity = serde_json::from_str(&working).expect("json");
        assert!(activity.subagents.is_empty() && activity.asks.is_empty());
        let states = [
            State::Idle,
            State::Working {
                tools: vec![Tool {
                    id: ToolId::new("t"),
                    name: "Bash".into(),
                    target: None,
                    since: at(0),
                }],
            },
            State::Delegating,
            State::Done { summary: None },
            State::Failed {
                reason: "overloaded".into(),
            },
            State::Interrupted,
            State::Exited,
        ];
        for state in states {
            let mut activity = run(vec![
                (0, sub("a", started())),
                (1, sub("a", asked("Bash: ls"))),
                (2, main(asked("Edit"))),
            ]);
            activity.state = state;
            let json = serde_json::to_string(&activity).expect("json");
            assert_eq!(
                serde_json::from_str::<Activity>(&json).expect("succeeds"),
                activity,
                "{json}"
            );
        }
    }

    #[test]
    fn a_session_that_only_just_started_gets_time_to_show_a_dialog() {
        let a = run(vec![
            (10, main(finished(&[]))),
            (20, main(MainEvent::Started)),
        ]);
        assert!(matches!(a.state, State::Idle) && a.session.is_booting());
        assert_eq!(a.hold(at(21)), Some(Hold::Booting));
        assert_eq!(a.hold(at(20 + BOOT_QUIET.as_secs())), None);
        let a = run(vec![
            (20, main(MainEvent::Started)),
            (21, main(user("go"))),
            (22, main(finished(&[]))),
        ]);
        assert!(!a.session.is_booting());
        assert_eq!(a.hold(at(23)), None);
    }

    #[test]
    fn a_launched_agent_is_held_until_it_reports_or_the_launch_is_given_up_on() {
        let a = run(vec![(10, main(finished(&[]))), (20, main(fresh(7)))]);
        assert!(matches!(a.state, State::Idle) && a.session.is_booting());
        assert_eq!(a.hold(at(21)), Some(Hold::Booting));
        assert_eq!(
            a.hold(at(20 + LAUNCH_GRACE.as_secs() - 1)),
            Some(Hold::Booting)
        );
        let a = run(vec![
            (10, main(finished(&[]))),
            (20, main(fresh(7))),
            (21, main(MainEvent::Started)),
        ]);
        assert!(matches!(a.state, State::Idle) && a.session.is_booting());
        assert_eq!(a.hold(at(22)), Some(Hold::Booting));
        assert_eq!(a.hold(at(21 + BOOT_QUIET.as_secs())), None);
        let a = run(vec![(10, main(finished(&[]))), (20, main(fresh(7)))]);
        assert_eq!(
            a.hold(at(20 + LAUNCH_GRACE.as_secs())),
            None,
            "a launch that never came up doesn't refuse text for good"
        );
        assert!(a.asks.is_empty() && a.subagents.is_empty());
    }

    #[test]
    fn a_launch_is_not_work_and_is_launching_only_until_the_grace_runs_out() {
        let a = run(vec![(10, main(user("go"))), (20, main(fresh(7)))]);
        assert!(!a.state.is_going(), "{:?}", a.state);
        assert_eq!(a.boot(at(21)), Some(Boot::Launching { since: at(20) }));
        assert_eq!(a.boot(at(20 + LAUNCH_GRACE.as_secs())), None);
        let reported = Activity::next(Some(a), main(MainEvent::Started), at(22));
        assert_eq!(
            reported.boot(at(23)),
            Some(Boot::Starting { since: at(22) })
        );
        assert_eq!(reported.boot(at(22 + BOOT_QUIET.as_secs())), None);
    }

    #[test]
    fn a_working_agent_takes_text_because_the_harness_queues_it() {
        let working = run(vec![(10, main(user("go"))), (11, main(MainEvent::Started))]);
        let working = Activity::next(Some(working), main(user("go")), at(30));
        assert!(matches!(working.state, State::Working { .. }));
        assert_eq!(working.hold(at(31)), None);
        let delegating = run(vec![(10, main(user("go"))), (11, main(finished(&["a"])))]);
        assert!(matches!(delegating.state, State::Delegating));
        assert_eq!(delegating.hold(at(100)), None);
    }

    #[test]
    fn an_open_question_holds_the_text_whoever_asked() {
        let asking = run(vec![(10, main(user("go"))), (11, main(asked("Bash: ls")))]);
        assert_eq!(asking.hold(at(100)), Some(Hold::Asking));
        let sub_asking = run(vec![
            (10, main(user("go"))),
            (11, sub("a", started())),
            (12, sub("a", asked("Bash: ls"))),
        ]);
        assert_eq!(sub_asking.hold(at(100)), Some(Hold::Asking));
        let answered = Activity::next(Some(asking), main(end("t")), at(101));
        assert_eq!(answered.hold(at(102)), None);
    }

    #[test]
    fn an_ended_session_holds_the_text_so_it_cannot_reach_a_shell() {
        let ended = run(vec![(10, main(user("go"))), (11, main(MainEvent::Ended))]);
        assert_eq!(ended.hold(at(100)), Some(Hold::Ended));
    }

    #[test]
    fn busy_names_what_a_restart_would_interrupt_and_agrees_with_hold() {
        let working = working_on_a_prompt();
        assert_eq!(working.busy(at(100)), Some(Busy::Working));
        let delegating = run(vec![(10, main(user("go"))), (11, main(finished(&["a"])))]);
        assert_eq!(delegating.busy(at(100)), Some(Busy::Delegating));
        let asking = run(vec![(10, main(user("go"))), (11, main(asked("Bash: ls")))]);
        assert_eq!(asking.busy(at(100)), Some(Busy::Asking));
        let booting = run(vec![(10, main(finished(&[]))), (20, main(fresh(7)))]);
        assert_eq!(booting.busy(at(21)), Some(Busy::Booting));
        assert_eq!(booting.busy(at(20 + LAUNCH_GRACE.as_secs())), None);
        let ended = run(vec![(10, main(user("go"))), (11, main(MainEvent::Ended))]);
        assert_eq!(
            ended.busy(at(100)),
            None,
            "an ended session has nothing to interrupt"
        );
        let idle = run(vec![(10, main(finished(&[])))]);
        assert_eq!(idle.busy(at(100)), None);
        for activity in [&working, &delegating, &asking, &booting, &ended, &idle] {
            let now = at(21);
            let expected = match activity.hold(now) {
                Some(Hold::Asking) => Some(Busy::Asking),
                Some(Hold::Booting) => Some(Busy::Booting),
                Some(Hold::Ended) => None,
                None => match activity.state {
                    State::Working { .. } => Some(Busy::Working),
                    State::Delegating => Some(Busy::Delegating),
                    _ => None,
                },
            };
            assert_eq!(activity.busy(now), expected, "{:?}", activity.state);
        }
    }

    fn working_on_a_prompt() -> Activity {
        run(vec![(10, main(user("go"))), (11, main(started_tool("t1")))])
    }

    fn started_tool(id: &str) -> Common {
        Common::ToolStarted {
            id: ToolId::new(id),
            tool: "Bash".into(),
            target: None,
        }
    }

    fn asks_to_run(tool: &str, target: Option<&str>) -> Common {
        Common::Asked {
            question: tool.into(),
            about: About::Call {
                tool: tool.into(),
                target: target.map(Into::into),
            },
        }
    }

    /// Working on `t1` since 11, and asking to run it since 12.
    fn asking_to_run_t1() -> Activity {
        Activity::next(
            Some(working_on_a_prompt()),
            main(asks_to_run("Bash", None)),
            at(12),
        )
    }

    fn stamp() -> crate::ports::TranscriptStamp {
        crate::ports::TranscriptStamp::new(1, None)
    }

    fn showing(calls: &[(&str, CallSeen)]) -> Probe {
        let calls = calls.iter().map(|(id, seen)| (ToolId::new(*id), *seen));
        Probe::Calls(stamp(), CallsSeen::of(calls).expect("one seen"))
    }

    fn started_at(secs: u64) -> CallSeen {
        CallSeen::Started(at(secs))
    }

    fn over_at(secs: u64) -> CallSeen {
        CallSeen::Over(at(secs))
    }

    fn proved(activity: &Activity, found: &Probe) -> Option<Move> {
        activity.standing()?.moved_by(found)
    }

    /// `activity` once a read of its transcript found `calls` as given.
    fn shown(activity: Activity, calls: &[(&str, CallSeen)]) -> Activity {
        match proved(&activity, &showing(calls)) {
            Some(to) => activity.moved(&to, at(100)),
            None => activity,
        }
    }

    fn seen(activity: Activity, starts: &[(&str, u64)]) -> Activity {
        let calls: Vec<_> = starts.iter().map(|(id, s)| (*id, started_at(*s))).collect();
        shown(activity, &calls)
    }

    fn seen_starting(activity: Activity, secs: u64) -> Activity {
        let calls: Vec<String> = looked_for(&activity);
        let calls: Vec<(&str, u64)> = calls.iter().map(|id| (id.as_str(), secs)).collect();
        if calls.is_empty() {
            return activity;
        }
        seen(activity, &calls)
    }

    fn looked_for(activity: &Activity) -> Vec<String> {
        activity
            .standing()
            .iter()
            .flat_map(Standing::calls)
            .map(|id| id.as_str().to_string())
            .collect()
    }

    fn interrupts(activity: &Activity, secs: u64) -> Move {
        proved(activity, &Probe::Interrupted(stamp(), at(secs))).expect("going")
    }

    fn resumes(activity: &Activity) -> Move {
        proved(activity, &Probe::Going(stamp())).expect("stopped")
    }

    #[test]
    fn a_call_that_starts_after_its_question_answers_it_and_is_what_the_agent_works_on() {
        let asking = asking_to_run_t1();
        assert_eq!(looked_for(&asking), ["t1"]);
        assert_eq!(asking.hold(at(13)), Some(Hold::Asking));
        let ran = seen_starting(asking.clone(), 13);
        assert_eq!(questions(&ran), [""; 0]);
        assert_eq!(ran.hold(at(13)), None);
        assert_eq!((&ran.state, ran.since), (&asking.state, asking.since));
        assert_eq!(
            ran.current_tool().map(|t| t.id.as_str()),
            Some("t1"),
            "it runs until its own end is reported"
        );
        assert_eq!(looked_for(&ran), [""; 0], "nothing is left to look for");
    }

    #[test]
    fn a_call_that_started_no_later_than_its_question_leaves_it_open() {
        for secs in [11, 12] {
            let asking = seen_starting(asking_to_run_t1(), secs);
            assert_eq!(asking.hold(at(20)), Some(Hold::Asking), "started at {secs}");
        }
    }

    #[test]
    fn a_call_that_asks_again_after_starting_waits_for_a_start_later_than_that() {
        let ran = seen_starting(asking_to_run_t1(), 13);
        let again = Activity::next(Some(ran), main(asks_to_run("Bash", None)), at(14));
        assert_eq!(questions(&seen_starting(again.clone(), 13)), ["Bash"]);
        assert_eq!(questions(&seen_starting(again, 15)), [""; 0]);
    }

    #[test]
    fn a_start_proved_before_the_call_asked_again_cannot_answer_the_newer_question() {
        let asking = asking_to_run_t1();
        let allowed = proved(&asking, &showing(&[("t1", started_at(13))])).expect("allowed");
        let again = Activity::next(Some(asking), main(asks_to_run("Bash", None)), at(14));
        assert_eq!(again.clone().moved(&allowed, at(15)), again);
    }

    #[test]
    fn a_call_turned_down_is_over_and_the_agent_works_on() {
        let asking = asking_to_run_t1();
        let refused = shown(asking.clone(), &[("t1", over_at(900))]);
        assert_eq!(questions(&refused), [""; 0]);
        assert_eq!(refused.hold(at(901)), None);
        assert_eq!(refused.state, State::Working { tools: Vec::new() });
        assert_eq!(refused.since, asking.since);
        assert!(
            !refused.stale(at(901)),
            "however long the question was open"
        );
    }

    #[test]
    fn a_result_no_later_than_the_question_changes_nothing() {
        for secs in [11, 12] {
            let asking = asking_to_run_t1();
            assert_eq!(shown(asking.clone(), &[("t1", over_at(secs))]), asking);
        }
    }

    #[test]
    fn a_call_with_both_a_start_and_a_result_is_over_whichever_is_read_first() {
        let (start, end) = (("t1", started_at(14)), ("t1", over_at(14)));
        for calls in [[start, end], [end, start]] {
            let over = shown(asking_to_run_t1(), &calls);
            assert_eq!((questions(&over), over.current_tool()), (vec![], None));
        }
    }

    #[test]
    fn an_approved_call_already_seen_starting_runs_until_its_end_is_reported() {
        let ran = seen_starting(asking_to_run_t1(), 13);
        assert_eq!(shown(ran.clone(), &[("t1", over_at(14))]), ran);
        let over = Activity::next(Some(ran), main(end("t1")), at(15));
        assert_eq!((over.hold(at(15)), over.current_tool()), (None, None));
    }

    #[test]
    fn a_result_and_the_hook_for_the_same_end_do_no_harm_in_either_order() {
        let asking = Activity::next(Some(asking_to_run_t1()), main(start("t2", "Edit")), at(13));
        let asking = Activity::next(Some(asking), main(asks_to_run("Edit", None)), at(14));
        let result = proved(&asking, &showing(&[("t1", over_at(15))])).expect("over");
        let hook = |activity| Activity::next(Some(activity), main(end("t1")), at(16));

        let read_first = hook(asking.clone().moved(&result, at(16)));
        let hook_first = hook(asking);
        assert_eq!(hook_first.clone().moved(&result, at(17)), hook_first);
        for activity in [read_first, hook_first] {
            assert_eq!(questions(&activity), ["Edit"]);
            assert_eq!(activity.current_tool().map(|t| t.id.as_str()), Some("t2"));
        }
    }

    #[test]
    fn a_started_call_answers_only_the_question_about_it() {
        let mut asking = asking_to_run_t1();
        asking.asks.push(Ask {
            asker: Origin::Main,
            question: "which?".into(),
            answered_by: Answer::ToolEnding(ToolId::new("t2")),
            since: at(12),
        });
        let ran = seen_starting(asking, 13);
        assert_eq!(questions(&ran), ["which?"]);
        assert_eq!(ran.hold(at(14)), Some(Hold::Asking));
    }

    #[test]
    fn a_transcript_is_read_only_for_a_harness_that_sends_no_events_and_named_one() {
        let transcript = TranscriptRef::new("/t/s.jsonl");
        let asking = asking_to_run_t1();
        for activity in [
            working_on_a_prompt(),
            asking.clone(),
            interrupted(working_on_a_prompt()),
        ] {
            let with = |interrupts, transcript: Option<&TranscriptRef>| Activity {
                interrupts,
                current: transcript.map(|at| unspoken(at.as_str()).into()),
                ..activity.clone()
            };
            assert_eq!(
                with(InterruptSignal::Transcript, Some(&transcript)).probeable(),
                activity.standing().map(|standing| (&transcript, standing))
            );
            for unread in [
                with(InterruptSignal::Reported, Some(&transcript)),
                with(InterruptSignal::Transcript, None),
            ] {
                assert_eq!(unread.probeable(), None);
            }
        }
    }

    #[test]
    fn no_start_is_looked_for_without_a_question_about_a_running_call_of_the_agents_own() {
        let nothing_runs = run(vec![(10, main(user("go"))), (12, main(asked("Bash")))]);
        let subagents = run(vec![
            (0, main(start("agent", "Agent"))),
            (1, sub("a", started())),
            (2, sub("a", start("x", "Bash"))),
            (3, sub("a", asks_to_run("Bash", None))),
        ]);
        assert_eq!(
            subagents.waiting().and_then(|w| w.oldest.call),
            Some(&ToolId::new("x"))
        );
        for activity in [nothing_runs, subagents] {
            assert_eq!(looked_for(&activity), [""; 0]);
            assert_eq!(seen_starting(activity, 20).asks.len(), 1);
        }
    }

    #[test]
    fn a_started_call_answers_its_own_question_and_not_a_subagents() {
        let both = run(vec![
            (0, main(start("t", "Agent"))),
            (1, sub("a", launched("t"))),
            (2, sub("a", start("x", "Bash"))),
            (3, sub("a", asks_to_run("Bash", None))),
            (4, main(start("y", "Bash"))),
            (5, main(asks_to_run("Bash", None))),
        ]);
        assert_eq!(both.asks.len(), 2);
        let one = seen_starting(both, 6);
        assert_eq!(
            one.asks.iter().map(|a| &a.asker).collect::<Vec<_>>(),
            [&Origin::Subagent(AgentId::new("a"))]
        );
        assert_eq!(one.hold(at(7)), Some(Hold::Asking));
    }

    mod several_questions {
        use super::*;

        fn running(calls: &[(&str, &str)]) -> Vec<(u64, Reported)> {
            std::iter::once((0, main(user("go"))))
                .chain(calls.iter().map(|(id, tool)| (1, main(start(id, tool)))))
                .collect()
        }

        fn then(activity: Activity, secs: u64, reported: Reported) -> Activity {
            Activity::next(Some(activity), reported, at(secs))
        }

        /// `calls` started at 1, then asked about in the order of `asks` from
        /// 10 on, a second apart.
        fn asking(calls: &[(&str, &str)], asks: &[Common]) -> Activity {
            (10..)
                .zip(asks)
                .fold(run(running(calls)), |activity, (secs, ask)| {
                    then(activity, secs, main(ask.clone()))
                })
        }

        fn wants(tool: &str) -> Common {
            asks_to_run(tool, None)
        }

        fn about(id: &str, question: &str) -> Common {
            Common::Asked {
                question: question.into(),
                about: About::Tool(ToolId::new(id)),
            }
        }

        /// The calls with a question open and when each was asked.
        fn open(activity: &Activity) -> Vec<(&str, u64)> {
            activity
                .asks
                .iter()
                .map(|ask| {
                    let id = match &ask.answered_by {
                        Answer::ToolEnding(id) | Answer::PerhapsEnding(id) => id.as_str(),
                        Answer::AnyTool => "any",
                    };
                    let asked = ask.since.duration_since(SystemTime::UNIX_EPOCH);
                    (id, asked.expect("after").as_secs())
                })
                .collect()
        }

        fn counted(activity: &Activity) -> Option<(&str, Option<&str>, usize)> {
            let Questions { oldest, more } = activity.waiting()?;
            Some((oldest.text, oldest.call.map(ToolId::as_str), more))
        }

        fn holds(activity: &Activity) -> bool {
            activity.hold(at(50)) == Some(Hold::Asking)
        }

        const BOTH: [(&str, &str); 2] = [("a", "Bash"), ("b", "Edit")];
        const ALIKE: [(&str, &str); 2] = [("a", "Bash"), ("b", "Bash")];

        #[test]
        fn a_call_ending_leaves_the_question_asked_before_it_about_another_open() {
            let asking = asking(&BOTH, &[wants("Edit"), wants("Bash")]);
            assert_eq!(counted(&asking), Some(("Edit", Some("b"), 1)));
            let one = then(asking, 20, main(end("a")));
            assert_eq!((open(&one), holds(&one)), (vec![("b", 10)], true));
            let none = then(one, 21, main(end("b")));
            assert_eq!((open(&none), holds(&none)), (vec![], false));
        }

        #[test]
        fn a_question_matching_no_running_call_stays_until_every_call_running_then_ends() {
            for ask in [wants("mcp__db__query"), asked("Pick one")] {
                let asking = asking(&BOTH, &[ask]);
                assert_eq!(open(&asking), [("a", 10), ("b", 10)]);
                let other = then(asking, 20, main(start("c", "Read")));
                let other = then(other, 21, main(end("c")));
                assert_eq!(open(&other), [("a", 10), ("b", 10)]);
                let one = then(other, 22, main(end("a")));
                assert!(holds(&one));
                assert!(!holds(&then(one, 23, main(end("b")))));
            }
        }

        #[test]
        fn a_request_like_several_calls_is_one_question_until_all_of_them_end() {
            let asking = asking(&ALIKE, &[wants("Bash")]);
            assert_eq!(counted(&asking), Some(("Bash", None, 0)));
            let one = then(asking, 20, main(end("b")));
            assert_eq!(counted(&one), Some(("Bash", Some("a"), 0)));
            assert!(holds(&one));
            assert!(!holds(&then(one, 21, main(end("a")))));
        }

        #[test]
        fn a_question_unlike_any_running_call_waits_beside_the_calls_own_and_outlasts_its_start() {
            for unrelated in [wants("mcp__db__query"), asked("Pick one")] {
                let guess = asking(&BOTH[..1], std::slice::from_ref(&unrelated));
                assert_eq!(open(&seen(guess, &[("a", 12)])), [("a", 10)]);

                let both = asking(&BOTH, &[wants("Bash"), unrelated]);
                assert_eq!(open(&both), [("a", 10), ("a", 11), ("b", 11)]);
                assert_eq!(counted(&both), Some(("Bash", Some("a"), 1)));

                let one = then(both.clone(), 20, main(end("b")));
                assert_eq!(open(&one), [("a", 10), ("a", 11)]);
                assert_eq!(counted(&one), Some(("Bash", Some("a"), 1)));
                assert_eq!(open(&then(one, 21, main(end("a")))), []);

                let started = seen(both, &[("a", 12)]);
                assert_eq!(open(&started), [("a", 11), ("b", 11)]);
                assert_eq!(looked_for(&started), [""; 0]);
            }
        }

        #[test]
        fn a_calls_own_question_does_not_replace_one_only_assumed_to_be_about_it() {
            let asking = asking(&BOTH[..1], &[asked("Pick one"), wants("Bash")]);
            assert_eq!(questions(&asking), ["Pick one", "Bash"]);
            assert_eq!(counted(&asking), Some(("Pick one", None, 1)));
        }

        #[test]
        fn a_call_asking_again_is_not_answered_by_its_start_before_that_once_its_double_ends() {
            let first = asking(&ALIKE[..1], &[wants("Bash")]);
            let doubled = then(first, 11, main(start("b", "Bash")));
            let again = then(doubled, 13, main(wants("Bash")));
            let one = then(again, 14, main(end("b")));
            let read = seen(one, &[("a", 12)]);
            assert_eq!((open(&read), holds(&read)), (vec![("a", 13)], true));
        }

        #[test]
        fn a_start_leaves_a_request_like_two_calls_open_about_the_other() {
            let asking = asking(&ALIKE, &[wants("Bash")]);
            assert_eq!(looked_for(&asking), ["a", "b"]);
            let one = seen(asking, &[("a", 11)]);
            assert_eq!((open(&one), holds(&one)), (vec![("b", 10)], true));
            assert!(!holds(&seen(one, &[("b", 12)])));
        }

        #[test]
        fn a_call_turned_down_leaves_the_question_about_another_open() {
            let asking = asking(&BOTH, &[wants("Bash"), wants("Edit")]);
            let one = shown(asking, &[("a", over_at(20))]);
            assert_eq!((open(&one), holds(&one)), (vec![("b", 11)], true));
            assert_eq!(one.current_tool().map(|t| t.id.as_str()), Some("b"));
            assert!(!holds(&shown(one, &[("b", over_at(21))])));
        }

        #[test]
        fn a_result_ends_a_guess_tied_to_its_call_unless_that_was_asked_since() {
            let asking = asking(&BOTH[..1], &[wants("Bash"), asked("Pick one")]);
            assert_eq!(open(&asking), [("a", 10), ("a", 11)]);
            assert_eq!(open(&shown(asking.clone(), &[("a", over_at(12))])), []);
            let since = shown(asking, &[("a", over_at(11))]);
            assert_eq!((open(&since), holds(&since)), (vec![("a", 11)], true));
        }

        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        enum Step {
            Begin(usize),
            /// The call's permission menu opens, reported without its id.
            Permission(usize),
            /// A menu that isn't about the call opens and stays while it runs.
            Dialog(usize),
            /// The user lets the call run, which only the transcript shows.
            Start(usize),
            /// The user turns the call down and the agent carries on, which
            /// only the transcript shows.
            Refuse(usize),
            /// The call's end is reported, late when it was already over.
            End(usize),
            /// The call is denied, reported without its id.
            Deny(usize),
        }

        /// What is on the screen and in the transcript, whatever was reported.
        #[derive(Debug, Clone, Default)]
        struct Screen {
            running: [bool; 2],
            permission: [bool; 2],
            dialog: [bool; 2],
            transcript: BTreeMap<usize, CallSeen>,
        }

        impl Screen {
            fn after(mut self, step: Step, secs: u64) -> Option<Self> {
                let (Step::Begin(call)
                | Step::Permission(call)
                | Step::Dialog(call)
                | Step::Start(call)
                | Step::Refuse(call)
                | Step::End(call)
                | Step::Deny(call)) = step;
                let is_over = matches!(self.transcript.get(&call), Some(CallSeen::Over(_)));
                let can_happen = match step {
                    Step::Begin(_) => !self.running[call],
                    Step::End(_) => self.running[call] || is_over,
                    _ => self.running[call],
                };
                if !can_happen {
                    return None;
                }
                match step {
                    Step::Begin(_) => self.running[call] = true,
                    Step::Permission(_) => self.permission[call] = true,
                    Step::Dialog(_) => self.dialog[call] = true,
                    Step::Start(_) => {
                        self.permission[call] = false;
                        self.transcript.insert(call, started_at(secs));
                    }
                    Step::Refuse(_) | Step::End(_) | Step::Deny(_) => {
                        if matches!(step, Step::Refuse(_)) {
                            self.transcript.insert(call, over_at(secs));
                        }
                        self.permission[call] = false;
                        self.dialog[call] = false;
                        self.running[call] = false;
                    }
                }
                Some(self)
            }

            fn shows_a_menu(&self) -> bool {
                self.permission.contains(&true) || self.dialog.contains(&true)
            }
        }

        fn walk(
            calls: &[(&str, &str); 2],
            activity: &Activity,
            screen: &Screen,
            taken: &mut Vec<Step>,
        ) {
            let transcript: Vec<_> = screen
                .transcript
                .iter()
                .map(|(call, seen)| (calls[*call].0, *seen))
                .collect();
            let read = if transcript.is_empty() {
                activity.clone()
            } else {
                shown(activity.clone(), &transcript)
            };
            assert!(
                holds(&read) || !screen.shows_a_menu(),
                "{calls:?} {taken:?}"
            );
            if taken.len() == 6 {
                return;
            }
            let secs = 10 + taken.len() as u64;
            let steps = [
                Step::Begin,
                Step::Permission,
                Step::Dialog,
                Step::Start,
                Step::Refuse,
                Step::End,
                Step::Deny,
            ];
            for step in steps.iter().flat_map(|of| [of(0), of(1)]) {
                let Some(screen) = screen.clone().after(step, secs) else {
                    continue;
                };
                let report = match step {
                    Step::Begin(call) => Some(start(calls[call].0, calls[call].1)),
                    Step::Permission(call) => Some(wants(calls[call].1)),
                    Step::Dialog(_) => Some(asked("Pick one")),
                    Step::Start(_) | Step::Refuse(_) => None,
                    Step::End(call) => Some(end(calls[call].0)),
                    Step::Deny(_) => Some(Common::Declined),
                };
                taken.push(step);
                for before in [activity, &read] {
                    let next = match &report {
                        Some(report) => then(before.clone(), secs, main(report.clone())),
                        None => before.clone(),
                    };
                    walk(calls, &next, &screen, taken);
                    if activity == &read {
                        break;
                    }
                }
                taken.pop();
            }
        }

        #[test]
        fn an_agent_is_held_while_a_menu_is_open_whatever_order_two_calls_go_in() {
            for calls in [BOTH, ALIKE] {
                let nothing_runs = run(running(&[]));
                walk(&calls, &nothing_runs, &Screen::default(), &mut Vec::new());
            }
        }

        #[test]
        fn a_request_like_calls_that_all_have_one_open_renews_each() {
            let asking = asking(&ALIKE, &[wants("Bash"), wants("Bash")]);
            assert_eq!(open(&asking), [("a", 11), ("b", 11)]);
        }

        #[test]
        fn a_request_differing_in_target_alone_is_not_like_the_call() {
            let on = |id: &str, target: &str| Common::ToolStarted {
                id: ToolId::new(id),
                tool: "Bash".into(),
                target: Some(target.into()),
            };
            let asking = run(vec![
                (0, main(on("a", "make"))),
                (1, main(on("b", "ls"))),
                (2, main(asks_to_run("Bash", Some("ls")))),
            ]);
            assert_eq!(open(&asking), [("b", 2)]);
        }

        #[test]
        fn a_call_asking_again_replaces_its_own_question_and_time_alone() {
            let asks = [about("a", "old"), about("b", "other"), about("a", "new")];
            let asking = asking(&BOTH, &asks);
            assert_eq!(open(&asking), [("b", 11), ("a", 12)]);
            assert_eq!(questions(&asking), ["other", "new"]);
        }

        #[test]
        fn asking_again_with_nothing_running_is_one_question_the_next_tool_answers() {
            let asking = asking(&[], &[asked("old"), asked("new")]);
            assert_eq!(counted(&asking), Some(("new", None, 0)));
            assert!(!holds(&then(asking, 20, main(start("a", "Bash")))));
        }

        #[test]
        fn one_question_tied_to_every_call_reads_as_one_beside_another() {
            let asking = asking(&BOTH, &[asked("Pick one"), about("q", "Which DB?")]);
            assert_eq!(asking.asks.len(), 3);
            assert_eq!(counted(&asking), Some(("Pick one", None, 1)));
        }

        #[test]
        fn a_question_only_assumed_to_be_about_the_one_running_call_does_not_name_it() {
            let asking = asking(&BOTH[..1], &[asked("Pick one")]);
            assert_eq!(counted(&asking), Some(("Pick one", None, 0)));
        }

        #[test]
        fn a_denial_naming_no_call_changes_nothing_unless_it_can_mean_only_one() {
            let one = &BOTH[..1];
            for (calls, asks) in [
                (&BOTH[..], &[wants("Bash"), wants("Edit")][..]),
                (&BOTH, &[wants("Bash")]),
                (&BOTH, &[asked("Pick one")]),
                (one, &[asked("Pick one")]),
                (one, &[wants("Bash"), asked("Pick one")]),
                (one, &[about("q", "Which DB?")]),
                (&[], &[asked("Pick one")]),
            ] {
                let asking = asking(calls, asks);
                let denied = then(asking.clone(), 20, main(Common::Declined));
                assert_eq!(denied.asks, asking.asks, "{calls:?} {asks:?}");
                assert_eq!(denied.state, asking.state, "{calls:?} {asks:?}");
            }
            let denied = then(asking(one, &[wants("Bash")]), 20, main(Common::Declined));
            assert!(!holds(&denied));
            assert_eq!(denied.current_tool(), None);
        }

        #[test]
        fn a_denial_counts_only_the_calls_and_questions_of_whoever_was_denied() {
            let mut activity = asking(&BOTH[..1], &[wants("Bash")]);
            for (secs, event) in [
                (11, sub("s", started())),
                (12, sub("s", start("x", "Read"))),
                (13, sub("s", wants("Read"))),
            ] {
                activity = then(activity, secs, event);
            }
            assert_eq!(questions(&activity), ["Bash", "Read"]);
            let denied = then(activity, 14, sub("s", Common::Declined));
            assert_eq!(questions(&denied), ["Bash"]);
            assert_eq!(denied.current_tool().map(|t| t.id.as_str()), Some("a"));
        }

        #[test]
        fn a_call_handed_off_to_the_background_is_over_for_the_question_tied_to_it() {
            let asking = asking(&[("t", "Agent"), ("b", "Edit")], &[asked("Pick one")]);
            let launched = then(asking, 20, sub("s", launched("t")));
            assert_eq!(open(&launched), [("b", 10)]);
        }

        #[test]
        fn whatever_ends_the_turn_closes_every_question_of_the_agents_own() {
            let asking = asking(&BOTH, &[wants("Bash"), wants("Edit"), asked("Pick one")]);
            for event in [
                user("never mind"),
                MainEvent::Prompted(Input::Notification),
                finished(&[]),
                MainEvent::Failed("overloaded".into()),
                MainEvent::Ended,
                MainEvent::Started,
                untraced(),
            ] {
                let over = then(asking.clone(), 20, main(event.clone()));
                assert_eq!(open(&over), [], "{event:?}");
            }
            assert_eq!(open(&interrupted(asking)), []);
        }

        #[test]
        fn a_subagent_and_the_agent_asking_at_once_each_wait_for_their_own_calls() {
            let mut reports = running(&[("t", "Agent")]);
            reports.extend([
                (2, sub("s", launched("t"))),
                (3, main(start("a", "Bash"))),
                (4, sub("s", start("x", "Bash"))),
                (5, sub("s", start("y", "Edit"))),
                (6, sub("s", asked("theirs"))),
                (7, main(wants("Bash"))),
            ]);
            let asking = run(reports);
            assert_eq!(open(&asking), [("x", 6), ("y", 6), ("a", 7)]);
            assert_eq!(counted(&asking), Some(("theirs", None, 1)));
            let ours = then(asking.clone(), 8, sub("s", stopped()));
            assert_eq!(open(&ours), [("a", 7)]);
            let theirs = then(asking, 8, main(end("a")));
            assert_eq!(open(&theirs), [("x", 6), ("y", 6)]);
        }

        #[test]
        fn every_open_call_is_looked_for_at_once_and_each_start_answers_its_own() {
            let asking = asking(&BOTH, &[wants("Bash"), wants("Edit")]);
            assert_eq!(looked_for(&asking), ["a", "b"]);
            for (starts, left) in [
                (&[("a", 11), ("b", 12)][..], &[][..]),
                (&[("a", 11)], &[("b", 11)]),
                (&[("b", 12)], &[("a", 10)]),
                (&[("a", 11), ("b", 11)], &[("b", 11)]),
                (&[("a", 10), ("b", 11)], &[("a", 10), ("b", 11)]),
                (&[("c", 40)], &[("a", 10), ("b", 11)]),
            ] {
                let after = seen(asking.clone(), starts);
                assert_eq!(open(&after), left, "{starts:?}");
                let still: Vec<_> = left.iter().map(|(id, _)| *id).collect();
                assert_eq!(looked_for(&after), still, "{starts:?}");
                assert_eq!(holds(&after), !left.is_empty());
            }
        }

        /// An activity file as written before questions said how they were
        /// placed, when each asker had at most one.
        const OLD_FILE: &str = r#"{"state":{"kind":"working","tools":[{"id":"a","name":"Bash","target":null,"since":{"secs_since_epoch":1,"nanos_since_epoch":0}}]},"since":{"secs_since_epoch":0,"nanos_since_epoch":0},"prompt":"go","prompts":1,"prompt_event":1,"heard":{"secs_since_epoch":11,"nanos_since_epoch":0},"events":4,"asks":[{"asker":"main","question":"Bash","answered_by":{"tool_ending":"a"},"since":{"secs_since_epoch":10,"nanos_since_epoch":0}},{"asker":{"subagent":"s"},"question":"Read","answered_by":"any_tool","since":{"secs_since_epoch":11,"nanos_since_epoch":0}}]}"#;

        #[test]
        fn a_file_from_before_questions_were_kept_side_by_side_reads_as_it_was() {
            let read: Activity = serde_json::from_str(OLD_FILE).expect("reads");
            assert_eq!(open(&read), [("a", 10), ("any", 11)]);
            assert_eq!(counted(&read), Some(("Bash", Some("a"), 1)));
            assert_eq!(open(&then(read, 20, main(end("a")))), [("any", 11)]);
        }

        #[test]
        fn a_start_leaves_a_later_question_an_older_binary_filed_as_known_open() {
            let later = r#"{"asker":"main","question":"Pick one","answered_by":{"tool_ending":"a"},"since":{"secs_since_epoch":20,"nanos_since_epoch":0}}]}"#;
            let file = OLD_FILE.replacen("]}", &format!(",{later}"), 2);
            let file = file.replacen(&format!(",{later}"), "]}", 1);
            let read: Activity = serde_json::from_str(&file).expect("reads");
            assert_eq!(open(&read), [("a", 10), ("any", 11), ("a", 20)]);
            assert_eq!(open(&seen(read, &[("a", 15)])), [("any", 11), ("a", 20)]);
        }

        #[test]
        fn the_questions_written_are_ones_an_older_binary_reads() {
            #[derive(Debug, PartialEq, Deserialize)]
            struct OldAsk {
                asker: Origin,
                question: String,
                answered_by: OldAnswer,
                since: SystemTime,
            }
            #[derive(Debug, PartialEq, Deserialize)]
            #[serde(rename_all = "snake_case")]
            enum OldAnswer {
                ToolEnding(ToolId),
                AnyTool,
            }
            #[derive(Deserialize)]
            struct OldFile {
                asks: Vec<OldAsk>,
            }
            let mut asking = asking(&BOTH, &[asked("Pick one")]);
            asking = then(asking, 11, sub("s", asked("Read")));
            let written = serde_json::to_string(&asking).expect("writes");
            let read: OldFile = serde_json::from_str(&written).expect("reads");
            let own = |id: &str| OldAsk {
                asker: Origin::Main,
                question: "Pick one".into(),
                answered_by: OldAnswer::ToolEnding(ToolId::new(id)),
                since: at(10),
            };
            let theirs = OldAsk {
                asker: Origin::Subagent(AgentId::new("s")),
                question: "Read".into(),
                answered_by: OldAnswer::AnyTool,
                since: at(11),
            };
            assert_eq!(read.asks, [own("a"), own("b"), theirs]);
            assert_eq!(
                serde_json::from_str::<Activity>(&written).expect("reads"),
                asking
            );
        }
    }

    #[test]
    fn an_agent_that_is_asking_can_still_be_found_interrupted() {
        let asking = asking_to_run_t1();
        let to = interrupts(&asking, 13);
        let stopped = asking.moved(&to, at(14));
        assert_eq!(
            (&stopped.state, stopped.since),
            (&State::Interrupted, at(13))
        );
        assert_eq!(questions(&stopped), [""; 0]);
    }

    fn interrupted(working: Activity) -> Activity {
        let to = interrupts(&working, 20);
        working.moved(&to, at(21))
    }

    fn prompted_again(activity: Activity) -> Activity {
        Activity::next(Some(activity), main(user("and another")), at(15))
    }

    #[test]
    fn an_interrupt_proved_at_the_current_report_takes_a_working_agent_to_rest() {
        let stopped = interrupted(working_on_a_prompt());
        assert_eq!(stopped.state, State::Interrupted);
        assert_eq!(stopped.since, at(20));
        assert_eq!(stopped.hold(at(21)), None);
    }

    #[test]
    fn a_delegating_agent_is_going_and_an_interrupt_ends_it() {
        let delegating = run(vec![
            (10, main(user("go"))),
            (11, sub("a", launched("t"))),
            (12, main(finished(&["a"]))),
        ]);
        assert!(matches!(delegating.state, State::Delegating));
        assert_eq!(interrupted(delegating).state, State::Interrupted);
    }

    #[test]
    fn an_interrupt_proved_before_a_newer_prompt_cannot_idle_the_newer_turn() {
        let working = working_on_a_prompt();
        let stale = interrupts(&working, 20);
        let newer = prompted_again(working);
        let after = newer.clone().moved(&stale, at(21));
        assert_eq!(after, newer, "unchanged");
        assert!(matches!(after.state, State::Working { .. }));
    }

    #[test]
    fn an_interrupt_proved_before_any_later_report_is_dropped_too() {
        let working = working_on_a_prompt();
        let stale = interrupts(&working, 20);
        let later = Activity::next(Some(working), main(started_tool("t2")), at(15));
        assert_eq!(later.clone().moved(&stale, at(21)), later);
    }

    #[test]
    fn only_a_going_activity_can_be_proved_going_and_only_an_interrupted_one_stopped() {
        for state in [
            State::Idle,
            State::Done { summary: None },
            State::Failed {
                reason: "overloaded".into(),
            },
            State::Exited,
        ] {
            let mut resting = working_on_a_prompt();
            resting.state = state;
            assert_eq!(resting.standing(), None);
        }
        let working = working_on_a_prompt();
        assert!(matches!(working.standing(), Some(Standing::Going(_))));
        let stopped = interrupted(working);
        assert!(matches!(stopped.standing(), Some(Standing::Stopped(_))));
    }

    #[test]
    fn the_proof_says_from_when_a_transcript_record_counts() {
        let working = working_on_a_prompt();
        assert_eq!(
            working.standing().as_ref().map(Standing::after),
            Some(at(10))
        );
        let stopped = interrupted(working);
        assert_eq!(
            stopped.standing().as_ref().map(Standing::after),
            Some(at(20))
        );
    }

    #[test]
    fn an_interrupt_closes_questions_and_foreground_subagents_but_not_background_ones() {
        let working = run(vec![
            (10, main(user("go"))),
            (11, sub("fg", started())),
            (
                12,
                Reported::subagent(
                    AgentId::new("bg"),
                    SubagentEvent::Launched {
                        tool: ToolId::new("launch"),
                        kind: "Explore".into(),
                        description: "look".into(),
                    },
                ),
            ),
            (13, sub("fg", asked("Bash: ls"))),
            (14, sub("bg", asked("Read"))),
            (15, main(asked("Edit"))),
        ]);
        assert_eq!(working.asks.len(), 3);
        let stopped = interrupted(working);
        assert_eq!(
            stopped
                .subagents
                .keys()
                .map(AgentId::as_str)
                .collect::<Vec<_>>(),
            ["bg"]
        );
        assert_eq!(questions(&stopped), ["Read"]);
        assert_eq!(
            stopped.running(at(20)),
            1,
            "a background subagent still runs"
        );
    }

    #[test]
    fn a_tool_finishing_late_does_not_wake_an_interrupted_agent() {
        let stopped = interrupted(working_on_a_prompt());
        let late = Activity::next(Some(stopped), main(end("t1")), at(21));
        assert_eq!(late.state, State::Interrupted);
    }

    #[test]
    fn the_next_prompt_after_an_interrupt_starts_a_new_activity() {
        let next = Activity::next(
            Some(interrupted(working_on_a_prompt())),
            in_one(main(user("try again"))),
            at(30),
        );
        assert!(matches!(next.state, State::Working { .. }));
        assert_eq!(next.prompt(), Some("try again"));
    }

    #[test]
    fn an_interrupted_agent_goes_back_to_work_only_under_a_proof_that_is_still_current() {
        let stopped = interrupted(working_on_a_prompt());
        let on = resumes(&stopped);
        let resumed = stopped.clone().moved(&on, at(40));
        assert!(matches!(resumed.state, State::Working { ref tools } if tools.is_empty()));
        assert_eq!(resumed.since, at(40));
        let moved_on = Activity::next(Some(stopped), main(user("again")), at(35));
        assert_eq!(moved_on.clone().moved(&on, at(40)), moved_on);
    }

    #[test]
    fn a_move_leaves_every_other_proof_made_before_it_out_of_date() {
        let asking = asking_to_run_t1();
        let allowed = proved(&asking, &showing(&[("t1", started_at(13))])).expect("allowed");
        let interrupted = interrupts(&asking, 13);
        let stopped = self::interrupted(working_on_a_prompt());
        let on = resumes(&stopped);
        for (activity, first, second) in [
            (asking.clone(), &allowed, &interrupted),
            (asking, &interrupted, &allowed),
            (stopped, &on, &on),
        ] {
            let once = activity.moved(first, at(30));
            assert_eq!(once.clone().moved(second, at(40)), once);
        }
    }

    #[test]
    fn a_tool_that_just_started_does_not_hold_typing() {
        let working = working_on_a_prompt();
        assert_eq!(working.hold(at(11)), None);
        let delegating = run(vec![
            (10, main(user("go"))),
            (11, sub("a", started())),
            (12, sub("a", started_tool("s1"))),
        ]);
        assert_eq!(delegating.hold(at(12)), None);
    }

    #[test]
    fn reports_from_a_replaced_process_are_ignored_after_a_launch() {
        let from = |pids: &[u32], event| {
            main(event).from_lineage(Lineage::Traced(
                pids.iter().filter_map(|p| Pid::new(*p)).collect(),
            ))
        };
        let a = run(vec![
            (10, main(finished(&[]))),
            (20, main(fresh(7))),
            (21, from(&[99, 98], finished(&[]))),
        ]);
        assert!(matches!(a.state, State::Idle) && a.session.is_booting());
        assert_eq!(a.heard, at(20));
        let a = run(vec![
            (20, main(fresh(7))),
            (21, from(&[50, 7, 3], MainEvent::Started)),
        ]);
        assert!(matches!(a.state, State::Idle));
    }

    fn sent_by(process: u32, transcript: &str, reported: Reported) -> Reported {
        reported
            .from_lineage(Lineage::Traced(vec![pid(50), pid(process)]))
            .at_transcript(Some(TranscriptRef::new(transcript)))
    }

    fn talking_in_the_old_transcript() -> Vec<(u64, Reported)> {
        vec![
            (10, main(fresh(7))),
            (11, sent_by(7, "old", main(user("go")))),
            (12, sent_by(7, "old", main(finished(&[])))),
        ]
    }

    fn moved_to_a_worker() -> Vec<(u64, Reported)> {
        let mut reports = talking_in_the_old_transcript();
        reports.push((
            20,
            sent_by(99, "new", main(user("more"))).continuing(TranscriptRef::new("old")),
        ));
        reports
    }

    #[test]
    fn a_conversation_that_moved_to_another_process_is_still_heard() {
        let a = run(moved_to_a_worker());
        assert!(matches!(a.state, State::Working { .. }));
        assert_eq!(a.transcript(), Some(&TranscriptRef::new("new")));
    }

    #[test]
    fn a_worker_that_starts_a_new_conversation_is_still_heard() {
        let mut reports = moved_to_a_worker();
        reports.push((21, sent_by(99, "cleared", main(MainEvent::Started))));
        reports.push((22, sent_by(99, "cleared", main(finished(&[])))));
        assert_eq!(run(reports).heard, at(22));
    }

    #[test]
    fn a_subagent_can_be_the_first_heard_after_a_move() {
        let mut reports = talking_in_the_old_transcript();
        reports.push((
            20,
            sent_by(99, "new", sub("a", started())).continuing(TranscriptRef::new("old")),
        ));
        reports.push((21, sent_by(99, "new", main(finished(&[])))));
        let a = run(reports);
        assert_eq!(a.heard, at(21));
        assert_eq!(a.transcript(), Some(&TranscriptRef::new("new")));
    }

    #[test]
    fn whichever_transcript_a_subagent_names_is_not_recorded_as_the_agents() {
        let mut reports = talking_in_the_old_transcript();
        reports.push((20, sent_by(7, "other", sub("a", started()))));
        let a = run(reports);
        assert_eq!(a.heard, at(20));
        assert_eq!(a.transcript(), Some(&TranscriptRef::new("old")));
    }

    #[test]
    fn the_process_a_conversation_left_cannot_end_it() {
        for worker_descends_from in [99, 7] {
            let mut reports = talking_in_the_old_transcript();
            reports.push((
                20,
                sent_by(worker_descends_from, "new", main(user("more")))
                    .continuing(TranscriptRef::new("old")),
            ));
            reports.push((21, sent_by(7, "old", main(MainEvent::Ended))));
            let a = run(reports);
            assert!(matches!(a.state, State::Working { .. }));
            assert_eq!(a.transcript(), Some(&TranscriptRef::new("new")));
        }
    }

    #[test]
    fn the_process_a_conversation_left_cannot_end_it_when_the_move_went_unseen() {
        let mut reports = talking_in_the_old_transcript();
        reports.push((20, sent_by(7, "new", main(user("more")))));
        reports.push((21, sent_by(7, "old", main(MainEvent::Ended))));
        assert_eq!(run(reports).heard, at(20));
    }

    #[test]
    fn the_first_process_cannot_end_a_conversation_that_moved_twice() {
        let mut reports = moved_to_a_worker();
        reports.push((
            21,
            sent_by(98, "newer", main(user("more"))).continuing(TranscriptRef::new("new")),
        ));
        reports.push((22, sent_by(7, "old", main(MainEvent::Ended))));
        assert_eq!(run(reports).heard, at(21));
    }

    #[test]
    fn the_process_a_conversation_left_cannot_finish_or_end_it() {
        let mut reports = moved_to_a_worker();
        reports.push((21, sent_by(7, "old", main(finished(&[])))));
        reports.push((22, sent_by(7, "old", main(MainEvent::Ended))));
        let a = run(reports);
        assert!(matches!(a.state, State::Working { .. }));
        assert_eq!(a.transcript(), Some(&TranscriptRef::new("new")));
    }

    #[test]
    fn the_transcript_a_conversation_left_is_remembered_through_a_save() {
        let moved = run(moved_to_a_worker());
        let json = serde_json::to_string(&moved).expect("serializes");
        let read: Activity = serde_json::from_str(&json).expect("reads");
        assert_eq!(read, moved);
    }

    #[test]
    fn a_prompt_in_the_transcript_it_left_is_the_agent_back_in_it() {
        let mut reports = moved_to_a_worker();
        reports.push((21, sent_by(7, "old", main(user("back")))));
        reports.push((22, sent_by(7, "old", main(finished(&[])))));
        let a = run(reports);
        assert!(matches!(a.state, State::Done { .. }), "{:?}", a.state);
        assert_eq!(a.transcript(), Some(&TranscriptRef::new("old")));
    }

    #[test]
    fn a_session_whose_subagent_reported_first_can_still_end() {
        let mut reports = talking_in_the_old_transcript();
        reports.push((20, main(launched_into("another", Join::Untraced))));
        reports.push((
            21,
            sent_by(
                8,
                "another",
                Reported::subagent(AgentId::new("a"), start("t", "Bash")),
            ),
        ));
        reports.push((22, sent_by(8, "another", main(MainEvent::Ended))));
        assert!(matches!(run(reports).state, State::Exited));
    }

    #[test]
    fn a_subagent_of_the_last_run_reporting_late_does_not_lose_the_conversation() {
        let mut reports = talking_in_the_old_transcript();
        reports.push((20, main(untraced())));
        reports.push((21, sent_by(7, "old", sub("a", started()))));
        assert_eq!(run(reports).transcript(), Some(&TranscriptRef::new("old")));
    }

    #[test]
    fn every_transcript_the_agent_was_in_is_kept_across_launches_and_a_save() {
        let left = |ids: &[(&str, u64)]| {
            let left = ids
                .iter()
                .map(|(id, when)| (TranscriptRef::new(*id), at(*when)));
            left.collect::<BTreeMap<_, _>>()
        };
        let mut reports = moved_to_a_worker();
        reports.push((21, main(launched_into("next", Join::Untraced))));
        let a = run(reports.clone());
        assert_eq!(*a.earlier(), left(&[("old", 20), ("new", 21)]));
        let json = serde_json::to_string(&a).expect("serializes");
        assert_eq!(serde_json::from_str::<Activity>(&json).expect("reads"), a);

        reports.push((22, sent_by(7, "old", main(user("back")))));
        assert_eq!(*run(reports).earlier(), left(&[("new", 21), ("next", 22)]));
    }

    #[test]
    fn a_file_from_before_earlier_transcripts_were_kept_has_the_ones_left_behind() {
        let moved = run(moved_to_a_worker());
        let mut json = serde_json::to_value(&moved).expect("serializes");
        json.as_object_mut().expect("an object").remove("earlier");
        assert_eq!(
            serde_json::from_value::<Activity>(json).expect("reads"),
            moved
        );
    }

    #[test]
    fn a_session_launched_into_the_transcript_it_left_is_heard() {
        let mut reports = moved_to_a_worker();
        reports.push((21, main(fresh(8))));
        reports.push((22, sent_by(8, "old", main(finished(&[])))));
        assert_eq!(run(reports).heard, at(22));
    }

    #[test]
    fn the_first_process_cannot_finish_a_conversation_that_moved_twice() {
        let mut reports = moved_to_a_worker();
        reports.push((
            21,
            sent_by(98, "newer", main(user("more"))).continuing(TranscriptRef::new("new")),
        ));
        reports.push((22, sent_by(7, "old", main(finished(&[])))));
        reports.push((23, sent_by(99, "new", main(finished(&[])))));
        assert_eq!(run(reports).heard, at(21));
    }

    #[test]
    fn a_question_from_the_transcript_it_left_is_shown() {
        let mut reports = moved_to_a_worker();
        let asked = Common::Asked {
            question: "which?".into(),
            about: About::Tool(ToolId::new("q")),
        };
        reports.push((21, sent_by(7, "old", main(asked))));
        assert_eq!(run(reports).asks.len(), 1);
    }

    #[test]
    fn a_worker_that_resumes_the_transcript_it_left_is_heard() {
        let mut reports = moved_to_a_worker();
        reports.push((21, sent_by(99, "old", main(MainEvent::Started))));
        reports.push((22, sent_by(99, "old", main(MainEvent::Ended))));
        let a = run(reports);
        assert!(matches!(a.state, State::Exited));
        assert_eq!(a.transcript(), Some(&TranscriptRef::new("old")));
    }

    #[test]
    fn a_launched_session_that_ends_before_reporting_anything_else_has_ended() {
        let mut reports = talking_in_the_old_transcript();
        reports.push((20, main(fresh(8))));
        reports.push((21, sent_by(8, "old", main(MainEvent::Ended))));
        assert!(matches!(run(reports).state, State::Exited));
    }

    #[test]
    fn a_background_session_attached_to_can_end_before_reporting_anything_else() {
        let mut reports = talking_in_the_old_transcript();
        reports.push((20, main(launched_into("old", Join::Untraced))));
        let ended = sent_by(99, "stub", main(MainEvent::Ended));
        reports.push((21, ended.continuing(TranscriptRef::new("old"))));
        assert!(matches!(run(reports).state, State::Exited));
    }

    #[test]
    fn an_untraced_process_of_another_conversation_cannot_move_or_end_a_launched_agent() {
        for late in [MainEvent::Ended, finished(&[]), MainEvent::Compacted] {
            for join in [Join::Fresh(pid(7)), Join::Untraced] {
                let launched = run(vec![(20, main(launched_into("mine", join)))]);
                let late = main(late.clone()).at_transcript(Some(TranscriptRef::new("theirs")));
                let after = Activity::next(Some(launched.clone()), late, at(21));
                assert_eq!(after, launched);
            }
        }
    }

    #[test]
    fn a_background_session_of_a_removed_agent_cannot_move_a_new_one_that_joined_a_session() {
        let joined = run(vec![(
            20,
            main(MainEvent::Launched(Launched::Into {
                join: Join::Untraced,
                opens: unspoken("mine"),
                run: Run::First {
                    current: None,
                    earlier: BTreeMap::new(),
                },
            })),
        )]);
        let asks = || Common::Asked {
            question: "may I?".into(),
            about: About::Unknown,
        };
        for late in [
            main(finished(&[])),
            main(MainEvent::Compacted),
            main(MainEvent::Ended),
            main(asks()),
            sub("a", asks()),
        ] {
            let theirs = Some(TranscriptRef::new("theirs"));
            for late in [
                sent_by(99, "theirs", late.clone()),
                late.at_transcript(theirs),
            ] {
                let after = Activity::next(Some(joined.clone()), late, at(21));
                assert_eq!(after, joined);
            }
        }
        let own = Activity::next(
            Some(joined),
            sent_by(98, "mine", main(finished(&[]))),
            at(22),
        );
        assert_eq!(own.heard, at(22));
    }

    #[test]
    fn a_first_launch_has_nothing_of_what_was_reported_under_its_name() {
        let mut reports = moved_to_a_worker();
        let first = MainEvent::Launched(Launched::Into {
            join: Join::Fresh(pid(8)),
            opens: unspoken("mine"),
            run: Run::First {
                current: None,
                earlier: BTreeMap::new(),
            },
        });
        reports.push((21, main(first.clone())));
        assert_eq!(run(reports), run(vec![(21, main(first))]));
    }

    #[test]
    fn a_conversation_is_spoken_in_once_prompted_and_a_move_carries_that() {
        let talk = |reports| run(reports).current.expect("in one").current.talk;
        assert_eq!(talk(vec![(10, main(fresh(7)))]), Talk::Unspoken);
        assert_eq!(talk(talking_in_the_old_transcript()), Talk::Spoken);
        let mut moved = talking_in_the_old_transcript();
        let on = sent_by(99, "new", main(finished(&[])));
        moved.push((20, on.continuing(TranscriptRef::new("old"))));
        assert_eq!(talk(moved), Talk::Spoken);
        let mut cleared = talking_in_the_old_transcript();
        cleared.push((20, sent_by(7, "cleared", main(MainEvent::Started))));
        assert_eq!(talk(cleared), Talk::Unspoken);
    }

    #[test]
    fn a_title_stays_with_its_conversation_through_a_save_and_a_restart_and_no_further() {
        let old = TranscriptRef::new("old");
        let titled = || {
            let titled = run(talking_in_the_old_transcript());
            let titled = titled.entitled(&old, "Graph".parse().expect("a title"));
            let saved = serde_json::to_vec(&titled).expect("writes");
            serde_json::from_slice::<Activity>(&saved).expect("reads")
        };
        let after = |event: Reported| {
            let next = Activity::next(Some(titled()), event, at(20));
            let now = next.current.expect("in one");
            (now.current.at, now.title.map(String::from))
        };
        let graph = Some("Graph".to_string());
        assert_eq!(titled().events, run(talking_in_the_old_transcript()).events);
        assert_eq!(
            after(Reported::main(launched_into("old", Join::Untraced))),
            (old.clone(), graph.clone())
        );
        let moved = sent_by(99, "new", main(finished(&[]))).continuing(old.clone());
        assert_eq!(after(moved), (TranscriptRef::new("new"), graph.clone()));
        let cleared = TranscriptRef::new("cleared");
        assert_eq!(
            after(sent_by(7, "cleared", main(MainEvent::Started))),
            (cleared.clone(), None)
        );
        assert_eq!(
            after(Reported::main(launched_into("cleared", Join::Untraced))),
            (cleared.clone(), None)
        );
        let late = titled().entitled(&cleared, "Other".parse().expect("a title"));
        assert_eq!(late.current.expect("in one").title.map(String::from), graph);
    }

    #[test]
    fn a_prompt_stays_with_the_conversation_it_was_given_in() {
        let asked = || run(talking_in_the_old_transcript());
        let after = |events: Vec<Reported>| {
            events
                .into_iter()
                .fold(asked(), |a, event| Activity::next(Some(a), event, at(20)))
        };
        let notified = || main(MainEvent::Prompted(Input::Notification));
        let cleared = || sent_by(7, "cleared", main(MainEvent::Started));
        let moved = sent_by(99, "new", notified()).continuing(TranscriptRef::new("old"));
        for kept in [
            vec![sent_by(7, "old", notified())],
            vec![main(launched_into("old", Join::Untraced))],
            vec![moved],
        ] {
            assert_eq!(after(kept.clone()).prompt(), Some("go"), "{kept:?}");
        }
        for left in [
            vec![cleared()],
            vec![cleared(), sent_by(7, "cleared", notified())],
            vec![main(launched_into("cleared", Join::Untraced))],
        ] {
            assert_eq!(after(left.clone()).prompt(), None, "{left:?}");
        }
    }

    #[test]
    fn a_file_has_the_prompt_where_an_older_binary_does() {
        let asked = run(talking_in_the_old_transcript());
        let mut json = serde_json::to_value(&asked).expect("json");
        assert_eq!(json["prompt"], "go");
        let read = |json| serde_json::from_value::<Activity>(json).expect("reads");
        assert_eq!(read(json.clone()), asked);
        json["talk"] = "unspoken".into();
        assert_eq!(read(json).prompt(), None, "kept from before a clear");
    }

    #[test]
    fn a_prompt_kept_before_prompts_were_counted_is_still_read() {
        let mut json = serde_json::to_value(run(talking_in_the_old_transcript())).expect("json");
        let fields = json.as_object_mut().expect("an object");
        fields.remove("talk").expect("talk");
        fields.remove("prompts").expect("prompts");
        let read = serde_json::from_value::<Activity>(json).expect("reads");
        assert_eq!(read.prompt().map(ToString::to_string), Some("go".into()));
    }

    #[test]
    fn another_conversations_process_is_not_heard() {
        let mut reports = talking_in_the_old_transcript();
        reports.push((20, sent_by(99, "other", main(user("more")))));
        reports.push((
            21,
            sent_by(99, "new", main(user("more"))).continuing(TranscriptRef::new("elsewhere")),
        ));
        assert_eq!(run(reports).heard, at(12));
    }

    #[test]
    fn a_replaced_process_is_not_heard_before_the_new_one_reports() {
        let mut reports = talking_in_the_old_transcript();
        reports.push((20, main(fresh(8))));
        reports.push((21, sent_by(7, "old", main(user("more")))));
        reports.push((
            22,
            sent_by(99, "new", main(user("more"))).continuing(TranscriptRef::new("old")),
        ));
        assert_eq!(run(reports).heard, at(20));
    }

    #[test]
    fn a_replaced_process_on_the_same_transcript_cannot_end_the_new_session() {
        for mut reports in [talking_in_the_old_transcript(), moved_to_a_worker()] {
            reports.push((30, main(fresh(8))));
            reports.push((31, sent_by(8, "old", main(user("again")))));
            reports.push((32, sent_by(7, "old", main(MainEvent::Ended))));
            reports.push((33, sent_by(99, "new", main(MainEvent::Ended))));
            assert_eq!(run(reports).heard, at(31));
        }
    }

    #[test]
    fn untraceable_or_unrecorded_reports_are_accepted() {
        let a = run(vec![(20, main(fresh(7))), (21, main(MainEvent::Started))]);
        assert!(matches!(a.state, State::Idle), "no lineage");
        let a = run(vec![
            (20, main(untraced())),
            (
                21,
                main(MainEvent::Started).from_lineage(Lineage::Traced(vec![pid(99)])),
            ),
        ]);
        assert!(matches!(a.state, State::Idle), "reattached session");
        let a = run(vec![(
            21,
            main(MainEvent::Started).from_lineage(Lineage::Traced(vec![pid(99)])),
        )]);
        assert!(matches!(a.state, State::Idle), "old record");
    }

    #[test]
    fn a_launch_vouches_only_for_its_own_boot() {
        let launched = run(vec![(0, main(untraced()))]);
        assert_eq!(launched.session.launched_at(), Some(at(0)));
        let started = Activity::next(Some(launched.clone()), main(MainEvent::Started), at(1));
        assert_eq!(
            started.session.launched_at(),
            None,
            "its session has reported, so heard takes over"
        );
        let ended = Activity::next(Some(launched), main(MainEvent::Ended), at(2));
        assert_eq!(
            ended.session.launched_at(),
            None,
            "a gone session can't vouch for the next"
        );
    }

    #[test]
    fn a_tool_starting_after_its_subagent_stopped_isnt_running() {
        let a = run(vec![
            (0, sub("a", started())),
            (1, sub("a", stopped())),
            (2, sub("a", start("x", "Bash"))),
        ]);
        let subagent = &a.subagents[&AgentId::new("a")];
        assert_eq!(
            (subagent.status.clone(), subagent.tools().len()),
            (SubagentStatus::Finished { at: at(1) }, 0)
        );
        assert!(!a.stale(at(3)) && a.running(at(3)) == 0);
        let working = run(vec![(0, main(user("go")))]);
        assert!(working.stale(at(400)), "no subagent keeps it busy");
        let a = run(vec![
            (0, main(user("go"))),
            (1, sub("a", launched("t"))),
            (2, sub("a", stopped())),
            (3, sub("a", start("x", "Bash"))),
        ]);
        assert!(a.stale(at(400)), "a stopped subagent's tool can't hold it");
    }

    fn old_file(extra: &str) -> Activity {
        let time = r#"{"secs_since_epoch":20,"nanos_since_epoch":0}"#;
        let json = format!(
            r#"{{"state":{{"kind":"idle"}},"since":{time},"prompt":null,"heard":{time},"events":1{extra}}}"#
        );
        serde_json::from_str(&json).expect("json")
    }

    #[test]
    fn sessions_from_the_separate_fields_still_load() {
        let time = r#"{"secs_since_epoch":20,"nanos_since_epoch":0}"#;
        assert_eq!(
            old_file("").session,
            Session::Live {
                join: Join::Untraced
            }
        );
        assert_eq!(
            old_file(r#","launcher":7"#).session,
            Session::Live {
                join: Join::Fresh(pid(7))
            }
        );
        assert_eq!(
            old_file(r#","booting":true,"launcher":7"#).session,
            Session::Booting {
                join: Join::Fresh(pid(7))
            }
        );
        assert_eq!(
            old_file(&format!(
                r#","booting":true,"launcher":7,"launched":{time}"#
            ))
            .session,
            Session::Launched {
                join: Join::Fresh(pid(7)),
                at: at(20)
            }
        );
        assert_eq!(
            old_file(&format!(r#","booting":false,"launched":{time}"#)).session,
            Session::LaunchReported {
                join: Join::Untraced,
                at: at(20)
            }
        );
        assert_eq!(
            old_file(r#","launcher":0"#).session,
            Session::Live {
                join: Join::Untraced
            },
            "zero was never a process"
        );
    }

    #[test]
    fn subagents_from_the_separate_fields_still_load() {
        let time = r#"{"secs_since_epoch":20,"nanos_since_epoch":0}"#;
        let tool = format!(r#"{{"id":"x","name":"Bash","target":null,"since":{time}}}"#);
        let subagent = |extra: &str| {
            let a = old_file(&format!(
                r#","subagents":{{"a":{{"kind":"Explore","description":null,"launch":"background","since":{time}{extra}}}}}"#
            ));
            a.subagents[&AgentId::new("a")].clone()
        };
        let running = subagent(&format!(r#","tools":[{tool}]"#));
        assert!(matches!(
            running.liveness(at(0), Waiting::Off),
            Liveness::Running { tools } if tools.len() == 1
        ));
        let finished = subagent(&format!(r#","tools":[],"finished":{time}"#));
        assert_eq!(
            finished.liveness(at(0), Waiting::Off),
            Liveness::Finished { at: at(20) }
        );
        let bare = subagent("");
        assert!(matches!(
            bare.liveness(at(0), Waiting::Off),
            Liveness::Running { tools } if tools.is_empty()
        ));
    }

    #[test]
    fn the_session_survives_a_round_trip() {
        let a = run(vec![
            (0, main(fresh(7))),
            (1, sub("a", launched("t"))),
            (2, sub("a", stopped())),
        ]);
        let json = serde_json::to_string(&a).expect("json");
        assert_eq!(serde_json::from_str::<Activity>(&json).expect("json"), a);
    }

    #[test]
    fn an_older_reader_sees_a_booting_session_as_booting() {
        #[derive(Deserialize)]
        struct Before {
            #[serde(default)]
            booting: bool,
            #[serde(default)]
            launcher: Option<u32>,
            #[serde(default)]
            launched: Option<SystemTime>,
        }
        let read = |a: &Activity| {
            let before: Before =
                serde_json::from_str(&serde_json::to_string(a).expect("json")).expect("json");
            (before.booting, before.launcher, before.launched)
        };
        let launched = run(vec![(20, main(fresh(7)))]);
        assert_eq!(read(&launched), (true, Some(7), Some(at(20))));
        let started = Activity::next(Some(launched), main(MainEvent::Started), at(21));
        assert_eq!(read(&started), (true, Some(7), None));
        let live = Activity::next(Some(started), main(user("go")), at(22));
        assert_eq!(read(&live), (false, Some(7), None));
    }

    #[test]
    fn a_report_other_than_starting_ends_the_boot_but_not_the_launch() {
        let a = run(vec![(20, main(untraced())), (21, main(user("go")))]);
        assert_eq!(
            a.session,
            Session::LaunchReported {
                join: Join::Untraced,
                at: at(20)
            }
        );
        assert!(!a.session.is_booting());
    }

    #[test]
    fn the_latest_transcript_reported_is_kept_through_reports_without_one_and_a_save() {
        let first = TranscriptRef::new("/p/one.jsonl");
        let second = TranscriptRef::new("/p/two.jsonl");
        let a = run(vec![
            (1, main(user("go")).at_transcript(Some(first.clone()))),
            (2, main(MainEvent::Common(start("t", "Bash")))),
        ]);
        assert_eq!(a.transcript(), Some(&first));
        let b = Activity::next(
            Some(a),
            main(user("again")).at_transcript(Some(second.clone())),
            at(3),
        );
        assert_eq!(b.transcript(), Some(&second), "a new session names its own");
        let saved = serde_json::to_string(&b).expect("serialises");
        let loaded: Activity = serde_json::from_str(&saved).expect("reads");
        assert_eq!(loaded.transcript(), Some(&second));
        let old = saved.replace(r#""transcript":"/p/two.jsonl","#, "");
        assert_eq!(
            serde_json::from_str::<Activity>(&old)
                .expect("a file from before it")
                .current,
            None
        );
    }

    #[test]
    fn commands_alone_leave_a_finished_activity_done() {
        let a = run(vec![
            (1, main(user("go"))),
            (2, main(finished_with(&[], &["c1"]))),
        ]);
        assert!(matches!(a.state, State::Done { .. }));
        assert_eq!(tracked(&a), ["c1"]);
    }

    #[test]
    fn a_listing_replaces_the_commands_and_drops_those_it_omits() {
        let a = run(vec![
            (
                1,
                main(listing(vec![command("c1", "a"), command("c2", "b")])),
            ),
            (
                2,
                main(listing(vec![command("c2", "b"), command("c3", "c")])),
            ),
        ]);
        assert_eq!(tracked(&a), ["c2", "c3"]);
    }

    #[test]
    fn the_commands_know_their_count_their_listing_time_and_each_one_by_id() {
        let a = run(vec![
            (
                10,
                main(listing(vec![command("c1", "a"), command("c2", "b")])),
            ),
            (
                70,
                main(listing(vec![command("c1", "a"), command("c2", "b")])),
            ),
        ]);
        let commands = a.commands().expect("two are running");
        assert_eq!(commands.count().get(), 2);
        assert_eq!(commands.listed_at(), at(70));
        let c2 = commands.get(&"c2".parse().expect("shows")).expect("listed");
        assert_eq!(c2.command.as_str(), "b");
        assert_eq!(c2.running_at_least, Duration::from_secs(60));
        assert!(commands.get(&"gone".parse().expect("shows")).is_none());
    }

    #[test]
    fn a_command_line_needs_something_visible_in_it() {
        for blank in [
            "",
            "  \t\n",
            "\u{1b}\u{7}",
            "\u{200b}\u{feff}",
            " \u{2060} ",
        ] {
            assert!(blank.parse::<CommandLine>().is_err(), "{blank:?}");
        }
        assert!("\u{200b}ls".parse::<CommandLine>().is_ok());
    }

    #[test]
    fn a_command_line_of_only_invisible_characters_of_any_class_is_refused() {
        for (class, text) in [
            ("soft hyphen", "\u{AD}"),
            ("variation selector", "\u{FE0F}"),
            ("bidi embedding", "\u{202A}\u{202E}"),
            ("bidi isolate", "\u{2066}\u{2069}"),
            ("arabic letter mark", "\u{61C}"),
            ("combining grapheme joiner", "\u{34F}"),
            ("hangul filler", "\u{3164}\u{115F}\u{1160}"),
            ("braille blank", "\u{2800}"),
            ("invisible operators", "\u{2061}\u{2064}"),
            ("tag characters", "\u{E0041}\u{E007F}"),
            ("a lone combining mark", "\u{301}"),
            ("no break space", "\u{A0}"),
        ] {
            assert!(text.parse::<CommandLine>().is_err(), "{class}");
        }
    }

    #[test]
    fn a_command_lines_visible_lines_skip_the_ones_that_show_nothing() {
        let command: CommandLine = "\u{200b}\n  \n\u{fe0f}\nls\n\u{AD}\ncd"
            .parse()
            .expect("shows");
        assert_eq!(command.visible_lines().collect::<Vec<_>>(), ["ls", "cd"]);
    }

    #[test]
    fn the_longest_running_command_is_always_there_to_name() {
        let a = run(vec![
            (10, main(listing(vec![command("c2", "b")]))),
            (
                20,
                main(listing(vec![command("c1", "a"), command("c2", "b")])),
            ),
        ]);
        let commands = a.commands().expect("two are running");
        assert_eq!(commands.longest().id.as_str(), "c2");
        assert_eq!(
            commands.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            ["c2", "c1"]
        );
        let json = serde_json::to_string(&a).expect("serialises");
        let back: Activity = serde_json::from_str(&json).expect("reads");
        assert_eq!(back.commands(), commands.into());
    }

    #[test]
    fn an_explicit_empty_listing_clears_the_commands() {
        let a = run(vec![
            (1, main(listing(vec![command("c1", "a")]))),
            (2, main(listing(Vec::new()))),
        ]);
        assert_eq!(a.commands(), None);
    }

    #[test]
    fn a_listing_that_could_not_be_read_keeps_the_commands_and_their_seen() {
        let a = run(vec![
            (10, main(listing(vec![command("c1", "a")]))),
            (50, main(unknown_listing())),
        ]);
        assert_eq!(running_at_least(&a), [("c1", Duration::ZERO)]);
        let b = Activity::next(Some(a), main(listing(vec![command("c1", "a")])), at(70));
        assert_eq!(running_at_least(&b), [("c1", Duration::from_secs(60))]);
    }

    #[test]
    fn when_an_id_is_listed_twice_the_first_command_wins() {
        let a = run(vec![(
            1,
            main(listing(vec![
                command("c1", "first"),
                command("c1", "second"),
            ])),
        )]);
        let commands: Vec<_> = a
            .commands()
            .expect("tracked")
            .iter()
            .map(|c| c.command.as_str())
            .collect();
        assert_eq!(commands, ["first"]);
    }

    #[test]
    fn seen_is_kept_for_a_command_listed_again_and_set_for_a_new_one() {
        let a = run(vec![
            (10, main(listing(vec![command("c1", "a")]))),
            (
                70,
                main(listing(vec![command("c1", "a"), command("c2", "b")])),
            ),
        ]);
        assert_eq!(
            running_at_least(&a),
            [("c1", Duration::from_secs(60)), ("c2", Duration::ZERO)]
        );
    }

    #[test]
    fn commands_are_iterated_oldest_first_whatever_their_ids() {
        let a = run(vec![
            (10, main(listing(vec![command("z", "a")]))),
            (
                20,
                main(listing(vec![command("z", "a"), command("a", "b")])),
            ),
        ]);
        assert_eq!(tracked(&a), ["z", "a"]);
    }

    #[test]
    fn events_other_than_a_listing_do_not_move_the_time_of_the_listing() {
        let a = run(vec![
            (10, main(listing(vec![command("c1", "a")]))),
            (40, main(listing(vec![command("c1", "a")]))),
            (500, main(MainEvent::Common(start("t", "Bash")))),
        ]);
        assert_eq!(running_at_least(&a), [("c1", Duration::from_secs(30))]);
    }

    #[test]
    fn a_listing_earlier_than_the_one_before_it_leaves_no_negative_duration() {
        let a = run(vec![
            (100, main(listing(vec![command("c1", "a")]))),
            (50, main(listing(vec![command("c1", "a")]))),
        ]);
        assert_eq!(running_at_least(&a), [("c1", Duration::ZERO)]);
    }

    #[test]
    fn commands_survive_prompts_failures_compaction_and_other_reports() {
        let listed = (1, main(listing(vec![command("c1", "a")])));
        for event in [
            main(user("again")),
            main(MainEvent::Prompted(Input::Notification)),
            main(MainEvent::Failed("overloaded".into())),
            main(MainEvent::Compacted),
            main(MainEvent::Common(start("t", "Bash"))),
            main(MainEvent::Common(asked("ok?"))),
            sub("a1", started()),
        ] {
            let a = run(vec![listed.clone(), (2, event)]);
            assert_eq!(tracked(&a), ["c1"]);
        }
    }

    #[test]
    fn commands_survive_an_interrupt() {
        let a = run(vec![
            (1, main(user("go"))),
            (2, main(listing(vec![command("c1", "a")]))),
            (3, main(user("again"))),
        ]);
        let to = interrupts(&a, 4);
        let interrupted = a.moved(&to, at(4));
        assert_eq!(interrupted.state, State::Interrupted);
        assert_eq!(tracked(&interrupted), ["c1"]);
        let on = resumes(&interrupted);
        let resumed = interrupted.moved(&on, at(5));
        assert!(matches!(resumed.state, State::Working { .. }));
        assert_eq!(tracked(&resumed), ["c1"]);
    }

    #[test]
    fn a_launch_a_start_and_an_end_clear_the_commands() {
        let listed = (1, main(listing(vec![command("c1", "a")])));
        for event in [untraced(), MainEvent::Started, MainEvent::Ended] {
            let a = run(vec![listed.clone(), (2, main(event))]);
            assert_eq!(a.commands(), None);
        }
    }

    #[test]
    fn commands_round_trip_through_the_activity_file() {
        let a = run(vec![
            (10, main(listing(vec![command("c1", "a")]))),
            (
                20,
                main(listing(vec![command("c1", "a"), command("c2", "b")])),
            ),
        ]);
        let json = serde_json::to_string(&a).expect("json");
        assert_eq!(serde_json::from_str::<Activity>(&json).expect("json"), a);
    }

    #[test]
    fn a_file_from_before_commands_loads_with_none() {
        let a = run(vec![(10, main(listing(vec![command("c1", "a")])))]);
        let mut json: serde_json::Value = serde_json::to_value(&a).expect("json");
        json.as_object_mut().expect("object").remove("commands");
        let loaded: Activity = serde_json::from_value(json).expect("a file from before it");
        assert_eq!(loaded.commands(), None);
    }

    fn json_with_commands(commands: serde_json::Value) -> serde_json::Value {
        let a = run(vec![(10, in_one(main(user("go"))))]);
        let mut json = serde_json::to_value(&a).expect("json");
        json.as_object_mut()
            .expect("object")
            .insert("commands".into(), commands);
        json
    }

    #[test]
    fn an_empty_commands_map_loads_as_no_commands() {
        let json = json_with_commands(serde_json::json!({
            "listed": {"secs_since_epoch": 5, "nanos_since_epoch": 0},
            "by_id": {}
        }));
        let loaded: Activity = serde_json::from_value(json).expect("loads");
        assert_eq!(loaded.commands(), None);
    }

    #[test]
    fn a_malformed_commands_block_drops_only_the_commands() {
        let time = serde_json::json!({"secs_since_epoch": 5, "nanos_since_epoch": 0});
        for block in [
            serde_json::json!({"by_id": {"c1": {"command": "a", "description": null, "seen": time}}}),
            serde_json::json!({"listed": time, "by_id": {"c1": {"command": "a", "description": null, "seen": "soon"}}}),
            serde_json::json!({"listed": time, "by_id": {"c1": {"command": "  ", "description": null, "seen": time}}}),
            serde_json::json!("nonsense"),
        ] {
            let loaded: Activity =
                serde_json::from_value(json_with_commands(block)).expect("still loads");
            assert_eq!(loaded.commands(), None);
            assert_eq!(loaded.prompt(), Some("go"));
        }
    }

    #[test]
    fn a_stored_task_id_with_nothing_visible_drops_only_the_commands() {
        let time = serde_json::json!({"secs_since_epoch": 5, "nanos_since_epoch": 0});
        for id in ["", " ", "\u{200b}", "\u{7}", "\u{fe0f}"] {
            let block = serde_json::json!({
                "listed": time,
                "by_id": {id: {"command": "a", "description": null, "seen": time}}
            });
            let loaded: Activity =
                serde_json::from_value(json_with_commands(block)).expect("still loads");
            assert_eq!(loaded.commands(), None, "{id:?}");
            assert_eq!(loaded.prompt(), Some("go"));
        }
        assert!("\u{200b}".parse::<TaskId>().is_err());
        assert!("s1".parse::<TaskId>().is_ok());
    }

    #[test]
    fn a_stored_command_seen_after_its_listing_is_clamped_to_it() {
        let listed = serde_json::json!({"secs_since_epoch": 5, "nanos_since_epoch": 0});
        let later = serde_json::json!({"secs_since_epoch": 9, "nanos_since_epoch": 0});
        let json = json_with_commands(serde_json::json!({
            "listed": listed,
            "by_id": {"c1": {"command": "a", "description": null, "seen": later}}
        }));
        let loaded: Activity = serde_json::from_value(json).expect("loads");
        assert_eq!(running_at_least(&loaded), [("c1", Duration::ZERO)]);
    }

    #[test]
    fn ready_clears_booting_immediately_without_waiting_out_boot_quiet() {
        let launched = run(vec![(20, main(fresh(7)))]);
        assert!(launched.session.is_booting());
        assert!(launched.boot(at(21)).is_some());
        let ready = Activity::next(Some(launched), main(MainEvent::Ready), at(21));
        assert!(!ready.session.is_booting());
        assert_eq!(ready.boot(at(21)), None);
        assert_eq!(ready.state, State::Idle);
    }
}
