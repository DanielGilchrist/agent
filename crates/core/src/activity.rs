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
mod tests;
