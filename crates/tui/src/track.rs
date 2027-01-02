//! What the model remembers per agent and per subagent, each kept in one
//! record so pruning one drops everything known about it.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant, SystemTime};

use agent_core::activity::{AgentId, Standing, Subagent, TaskId, TranscriptRef};
use agent_core::branches::{Checkout, RepoRefs};
use agent_core::changes::{RangeFiles, WorktreeFacts};
use agent_core::model::Presence;
use agent_core::names::{BranchName, GivenTitle};
use agent_core::pulls::BranchPullRequest;
use agent_core::revision::{Commit, DiffRange};
use agent_core::transcript::{ActivityDetail, Log, ReadTo, TranscriptStamp};

use crate::branches::{BranchFolds, BranchSpot, BranchTree, Request, Shows};
use crate::cause::Cause;
use crate::document::{ERROR_TTL, Key};
use crate::log::{Nav, Quote};
use crate::model::{CheckHealth, Company, Inspection, Ticket, Tips, Unreported};
use crate::output::OutputWatch;
use crate::touched::Baseline;
use crate::tree::{ChangesView, TreeRow};
use crate::typed::Message;

/// Which read of an agent's git facts something was made from. Reads are
/// counted across all agents, so an epoch never repeats for an agent that
/// leaves and comes back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FactsEpoch(u64);

impl FactsEpoch {
    /// Before any read.
    pub const ORIGIN: Self = Self(0);

    pub fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

/// An agent's git facts and which read they came from.
pub struct Facts {
    pub epoch: FactsEpoch,
    pub inspected: Inspected,
}

/// What reading an agent's git facts last came to. The last ones stay when
/// they can't be read again.
pub enum FactsRead {
    Read(Facts),
    Failed { last: Option<Facts>, why: Cause },
}

impl FactsRead {
    pub fn last(&self) -> Option<&Facts> {
        match self {
            Self::Read(facts) => Some(facts),
            Self::Failed { last, .. } => last.as_ref(),
        }
    }

    pub fn into_last(self) -> Option<Facts> {
        match self {
            Self::Read(facts) => Some(facts),
            Self::Failed { last, .. } => last,
        }
    }

    pub fn why(&self) -> Option<&Cause> {
        match self {
            Self::Read(_) => None,
            Self::Failed { why, .. } => Some(why),
        }
    }
}

impl Compose {
    /// Whether dropping it would lose something: what the user wrote, or a
    /// message the worker may or may not have typed.
    pub fn holds_work(&self) -> bool {
        match self {
            Self::Editing(content) => content.holds_work(),
            Self::Sending { .. } => true,
        }
    }
}

/// What file list a [`CachedTree`] was built from.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TreeSource {
    Uncommitted,
    HeadBranch,
    Range(DiffRange),
}

/// The tree built for an agent, rebuilt only when its facts, the view or
/// its closed folders change.
pub struct CachedTree {
    /// The facts it was built from, none while there were none.
    pub epoch: Option<FactsEpoch>,
    pub view: ChangesView,
    pub source: TreeSource,
    pub collapsed: HashSet<PathBuf>,
    pub rows: Arc<Vec<TreeRow>>,
}

/// What a message box holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    Written {
        quote: Option<Quote>,
        text: Message,
    },
    /// The user has typed nothing into it.
    Asked(Request),
}

impl Default for Content {
    fn default() -> Self {
        Self::Written {
            quote: None,
            text: Message::default(),
        }
    }
}

impl Content {
    pub fn quote(&self) -> Option<&Quote> {
        match self {
            Self::Written { quote, .. } => quote.as_ref(),
            Self::Asked(request) => Some(&request.quote),
        }
    }

    pub fn text(&self) -> &Message {
        match self {
            Self::Written { text, .. } | Self::Asked(Request { text, .. }) => text,
        }
    }

    /// `change` says whether it changed the text, which makes a request the
    /// user's own.
    pub fn edit(&mut self, change: impl FnOnce(&mut Message) -> bool) {
        match self {
            Self::Written { text, .. } => {
                change(text);
            }
            Self::Asked(Request { quote, text, .. }) => {
                if change(text) {
                    *self = Self::Written {
                        quote: Some(quote.clone()),
                        text: std::mem::take(text),
                    };
                }
            }
        }
    }

    /// Opens the box over this with `new`. What the user wrote stays, under
    /// the quote of `new`.
    pub fn reopen(&mut self, new: Self) {
        match (self, new) {
            (Self::Written { quote, text }, Self::Written { quote: new, .. })
                if !text.is_blank() =>
            {
                *quote = new;
            }
            (Self::Written { text, .. }, Self::Asked(_)) if !text.is_blank() => {}
            (this, new) => *this = new,
        }
    }

    fn holds_work(&self) -> bool {
        match self {
            Self::Written { text, .. } => !text.is_blank(),
            Self::Asked(_) => false,
        }
    }
}

/// What the box for an agent holds that hasn't been typed into it.
pub enum Compose {
    Editing(Content),
    /// With the worker, which answers for `ticket`. The comments are the
    /// review it carries, given back to the draft if it isn't typed.
    Sending {
        content: Content,
        comments: Vec<crate::review::Comment>,
        ticket: Ticket,
    },
}

/// Where the last image paste asked of an agent stands.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ImagePaste {
    #[default]
    Idle,
    /// With the worker, unanswered.
    Pending,
    /// It wasn't pasted, for this reason, which the next message's status
    /// repeats so a later status can't hide it.
    Failed(String),
}

/// Everything the model keeps for one agent, dropped together when the
/// agent leaves the snapshot.
#[derive(Default)]
pub struct Tracked {
    pub facts: Option<FactsRead>,
    /// The folders its [3] has closed in each list of files. A folder that
    /// isn't named is open, so one that appears starts open.
    pub collapsed: HashMap<TreeSource, HashSet<PathBuf>>,
    pub tree: Option<CachedTree>,
    /// When its facts were last asked for.
    pub inspection: Option<Inspection>,
    /// How many changes to its checkout no hook reports have been suspected.
    pub unreported: Unreported,
    /// Comments drafted on diffs, until sent.
    pub draft: Vec<crate::review::Comment>,
    /// What is being written to it, or sent and not yet answered. It stays
    /// across the box closing, and goes once the message is typed.
    pub compose: Option<Compose>,
    pub image: ImagePaste,
    /// Whether a snapshot has listed it, and when this TUI last started or
    /// resurrected its session.
    pub seen: Seen,
    /// The start of its session that no snapshot can speak for yet.
    pub starting: Option<Starting>,
    /// The subagents being watched, dropped with the agent.
    pub subagents: HashMap<AgentId, Watched>,
    /// The command [2]'s cursor is on, as last listed.
    pub held_command: Option<crate::model::HeldCommand>,
    /// What the commands [0] has shown have printed, dropped with the row
    /// that showed them.
    pub command_outputs: HashMap<TaskId, OutputWatch>,
    /// The other windows showing its session, as the newest look found them.
    pub company: Company,
    /// Whether the newest look could ask its session, so a failure is said
    /// once.
    pub look_health: CheckHealth,
    /// Its current activity, as [0] last read it.
    pub activity_view: ActivityWatch,
    /// Where reading its transcript stands.
    pub probed: Option<Probed>,
    /// Where reading its transcript for a title stands. Only read when that
    /// title is shown.
    pub titled: Option<Titled>,
    /// Its changed files when that activity began.
    pub baseline: Baseline,
    pub mark: crate::marks::Mark,
    /// The branches made in its worktree, as last read.
    pub created_branches: Vec<BranchName>,
    /// Why they couldn't be read, until they are.
    pub created_trouble: Option<Cause>,
    /// None until the repo's refs are read.
    pub branches: Option<CachedBranches>,
    /// What [3]'s cursor was last put on among its branches.
    pub branch_spot: Option<BranchSpot>,
    pub branch_folds: BranchFolds,
    /// Read through `Model::shown_stack`, since there may be no stack.
    pub branch_shows: Shows,
    pub range_changes: HashMap<DiffRange, RangeRead>,
    /// The commits [3] lists of each branch whose log was read, checked out
    /// or not.
    pub commits: HashMap<Checkout, CommitsRead>,
}

/// The files of a range, asked for with where its branches were.
pub type RangeRead = Reread<RangeFiles, Tips>;

pub type CommitsRead = Reread<Vec<Commit>, Key>;

/// Something that is read again and again. What was found last stays, with what
/// it was asked for with, while it is read again and when that fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reread<T, A, E = Cause> {
    Asking {
        ask: A,
        last: Option<(A, T)>,
        /// Why the read before failed, until this one is answered.
        why: Option<E>,
    },
    Read {
        at: Instant,
        ask: A,
        found: T,
    },
    Failed {
        at: Instant,
        ask: A,
        last: Option<(A, T)>,
        why: E,
    },
}

/// What something was asked for with.
pub trait Ask: PartialEq {
    /// Whether an answer to this is one to `asked` too.
    fn answers(&self, asked: &Self) -> bool {
        self == asked
    }
}

impl Ask for Tips {}

impl Ask for Key {
    /// A read that replaced another of its slot is the only one answered.
    fn answers(&self, asked: &Self) -> bool {
        self.slot() == asked.slot()
    }
}

impl<T, A: Ask, E> Reread<T, A, E> {
    fn last(&self) -> Option<(&A, &T)> {
        match self {
            Self::Asking { last, .. } | Self::Failed { last, .. } => {
                last.as_ref().map(|(ask, found)| (ask, found))
            }
            Self::Read { ask, found, .. } => Some((ask, found)),
        }
    }

    pub fn read(&self) -> Option<&T> {
        self.last().map(|(_, found)| found)
    }

    /// What was read last, if that was asked for with `ask`.
    pub fn read_for(&self, ask: &A) -> Option<&T> {
        self.last()
            .and_then(|(of, found)| (of == ask).then_some(found))
    }

    /// When it was last answered, unless it is being asked for.
    pub fn at(&self) -> Option<Instant> {
        match self {
            Self::Asking { .. } => None,
            Self::Read { at, .. } | Self::Failed { at, .. } => Some(*at),
        }
    }

    pub fn why(&self) -> Option<&E> {
        match self {
            Self::Asking { why, .. } => why.as_ref(),
            Self::Failed { why, .. } => Some(why),
            Self::Read { .. } => None,
        }
    }

    pub fn ask(&self) -> &A {
        match self {
            Self::Asking { ask, .. } | Self::Read { ask, .. } | Self::Failed { ask, .. } => ask,
        }
    }

    fn into_parts(self) -> (Option<(A, T)>, Option<E>) {
        match self {
            Self::Asking { last, why, .. } => (last, why),
            Self::Read { ask, found, .. } => (Some((ask, found)), None),
            Self::Failed { last, why, .. } => (last, Some(why)),
        }
    }

    pub fn asking(before: Option<Self>, ask: A) -> Self {
        let (last, why) = before.map_or((None, None), Self::into_parts);
        Self::Asking { ask, last, why }
    }

    /// Keeps the answer to `ask`. One that failed is dropped when something
    /// else was asked for since.
    pub fn answer<K: Eq + Hash>(
        reads: &mut HashMap<K, Self>,
        key: K,
        ask: A,
        at: Instant,
        result: Result<T, E>,
    ) {
        let read = match result {
            Ok(found) => Self::Read { at, ask, found },
            Err(_) if reads.get(&key).is_some_and(|r| !ask.answers(r.ask())) => return,
            Err(why) => {
                let last = reads.remove(&key).and_then(|before| before.into_parts().0);
                Self::Failed { at, ask, last, why }
            }
        };
        reads.insert(key, read);
    }

    /// Whether to ask for `key` at `now`, which is then taken as done. One that
    /// waits for its answer isn't asked for again, whatever `ask` is by then.
    #[must_use]
    pub fn due<K: Eq + Hash>(reads: &mut HashMap<K, Self>, key: K, ask: A, now: Instant) -> bool {
        let due = match reads.get(&key) {
            None => true,
            Some(Self::Asking { .. }) => false,
            Some(Self::Read { ask: last, .. }) => *last != ask,
            Some(Self::Failed { at, .. }) => now.saturating_duration_since(*at) >= ERROR_TTL,
        };
        if due {
            let before = reads.remove(&key);
            reads.insert(key, Self::asking(before, ask));
        }
        due
    }
}

/// An agent's branches, and what they were built from.
pub struct CachedBranches {
    pub from: BranchesFrom,
    pub tree: BranchTree,
}

#[derive(PartialEq, Eq)]
pub struct BranchesFrom {
    /// How many snapshots had loaded, for what other worktrees have.
    pub snapshots: u64,
    pub head: Option<BranchName>,
    pub created: Vec<BranchName>,
    pub refs: Arc<RepoRefs>,
    pub pulls: Arc<[BranchPullRequest]>,
}

/// What reading an agent's worktree found, and when in its reports it was
/// asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inspected {
    pub facts: WorktreeFacts,
    /// The checkout with symlinks resolved.
    pub real_root: Option<PathBuf>,
    /// How many events the agent had reported when the read was asked for.
    pub asked_events: Option<u64>,
}

impl Inspected {
    /// Facts with nothing else known about the read.
    #[cfg(test)]
    pub fn of(facts: WorktreeFacts) -> Self {
        Self {
            facts,
            real_root: None,
            asked_events: None,
        }
    }
}

/// How far a start of an agent's session has got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Starting {
    /// Its session isn't known to exist.
    Asked(Ticket),
    /// Its session exists, and hasn't said how it got on.
    Created(Ticket),
    /// As `Created`, by a move, of which `said` was said.
    Moved { ticket: Ticket, said: String },
    /// It got on, and no snapshot has arrived since.
    Ran,
}

impl Tracked {
    /// As it goes to the name it was moved to. A title asked for under the old
    /// one is never answered here.
    #[must_use]
    pub fn moved(self) -> Self {
        Self {
            titled: None,
            ..self
        }
    }

    /// Takes what the user wrote and marked from `old`, the same agent before
    /// it was moved. The rest here is of where it is now.
    pub fn take_written(&mut self, old: Self) {
        self.compose = old.compose.or_else(|| self.compose.take());
        self.draft.splice(0..0, old.draft);
        if old.mark == crate::marks::Mark::Marked {
            self.mark = old.mark;
        }
    }

    pub fn collapsed(&self, of: &TreeSource) -> &HashSet<PathBuf> {
        static NONE: LazyLock<HashSet<PathBuf>> = LazyLock::new(HashSet::new);
        self.collapsed.get(of).unwrap_or(&NONE)
    }

    /// Opens the folders in `folders`, which are closed or not.
    pub fn open_folders(&mut self, of: &TreeSource, folders: &[PathBuf]) {
        if let Some(collapsed) = self.collapsed.get_mut(of) {
            collapsed.retain(|closed| !folders.contains(closed));
        }
    }
}

/// Where reading an agent's transcript for what its user did stands: for which
/// proof it was asked, when, and what the last answer left to know. Anything
/// found only holds for the proof it was found under, since a report since
/// then makes the verdict need taking again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probed {
    pub standing: Standing,
    pub at: Instant,
    pub found: Found,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// No answer yet, or none that says anything about the file.
    Nothing,
    /// The file as the last answer found it.
    Stamp(TranscriptStamp),
    /// The last read failed, and the user was told.
    Failed,
    /// There is no transcript to read.
    NoTranscript,
}

impl Probed {
    /// Whether a read for `standing` is due at `now`, given the last one.
    pub fn due(last: Option<&Self>, standing: &Standing, now: Instant) -> bool {
        match last.filter(|p| p.standing == *standing) {
            None => true,
            Some(p) => p.found != Found::NoTranscript && now >= p.at + PROBE_EVERY,
        }
    }

    /// What to keep for a read asked for at `now`, and the stamp to ask it
    /// with: what the last one left to know, if it was for the same proof.
    pub fn asked(
        last: Option<Self>,
        standing: Standing,
        now: Instant,
    ) -> (Self, Option<TranscriptStamp>) {
        let (found, seen) = match last.filter(|p| p.standing == standing).map(|p| p.found) {
            Some(Found::Stamp(stamp)) => (Found::Stamp(stamp.clone()), Some(stamp)),
            Some(Found::Failed) => (Found::Failed, None),
            Some(Found::Nothing | Found::NoTranscript) | None => (Found::Nothing, None),
        };
        (
            Self {
                standing,
                at: now,
                found,
            },
            seen,
        )
    }
}

/// Where reading the conversation at `at` for its title stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Titled {
    pub at: TranscriptRef,
    /// What its activity has once what was read so far is kept.
    pub title: Option<GivenTitle>,
    pub reading: TitleReading,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TitleReading {
    /// Asked while its session was so.
    Asked(Option<Presence>),
    /// Read so far at `when`, with nowhere to go on from when there was no
    /// transcript.
    Read {
        to: Option<ReadTo>,
        when: Instant,
        asked: Option<Presence>,
    },
    /// The user was told. It isn't read again.
    Failed,
}

impl Titled {
    /// Whether a read is due at `now`. An agent that has exited is read once
    /// more, since it can write until then.
    pub fn due(&self, presence: Option<Presence>, now: Instant) -> bool {
        match &self.reading {
            TitleReading::Read { when, asked, .. } => {
                let live = Some(Presence::Live);
                (presence == live || *asked == live) && now >= *when + PROBE_EVERY
            }
            TitleReading::Asked(_) | TitleReading::Failed => false,
        }
    }

    /// Where to go on from while its activity has `title`. One that lost what
    /// was found is read again from the start.
    pub fn read_to(&self, title: Option<&GivenTitle>) -> Option<&ReadTo> {
        match &self.reading {
            TitleReading::Read { to, .. } if self.title.as_ref() == title => to.as_ref(),
            TitleReading::Read { .. } | TitleReading::Asked(_) | TitleReading::Failed => None,
        }
    }
}

/// How often an agent's transcript is read for what its user did, and for its
/// title.
pub const PROBE_EVERY: Duration = Duration::from_secs(2);

/// What is known about an agent's current activity, and how far the user had
/// got when they last looked.
#[derive(Default)]
pub struct ActivityWatch {
    pub watch: Watch<ActivityDetail>,
    pub looked: Looked,
}

/// When a log's transcript was last asked for, and how many events its
/// agent had reported then.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadAt {
    pub events: u64,
    pub at: Instant,
}

/// A log [0] reads: when it was last asked for, what came back, and the
/// cursor over it.
pub struct Watch<T> {
    pub read: Option<ReadAt>,
    pub log: Option<Result<Option<T>, Cause>>,
    pub nav: Nav,
}

impl<T> Default for Watch<T> {
    fn default() -> Self {
        Self {
            read: None,
            log: None,
            nav: Nav::default(),
        }
    }
}

/// A log is read again on its agent's activity, at most this often.
pub const LOG_REFRESH: Duration = Duration::from_secs(2);
/// And this often while it is growing whatever its agent reports, since a
/// transcript can be written without a hook firing.
pub const LOG_SLOW_REFRESH: Duration = Duration::from_secs(10);

impl<T> Watch<T> {
    /// Whether to ask for the log at `now`, when its agent has reported
    /// `events` and `growing` says its transcript may be getting longer.
    pub fn due(&self, events: u64, growing: bool, now: Instant) -> bool {
        self.read.is_none_or(|last| {
            (last.events != events && now >= last.at + LOG_REFRESH)
                || (growing && now >= last.at + LOG_SLOW_REFRESH)
        })
    }

    /// It was asked for at `now`, with `events` reported.
    pub fn asked(&mut self, events: u64, now: Instant) {
        self.read = Some(ReadAt { events, at: now });
    }
}

/// Whether the activity is in front of the user, and when they last saw it.
#[derive(Debug, Default)]
pub struct Looked {
    /// When [0] began showing the activity, while it does.
    pub since: Option<Instant>,
    /// The last moment the activity view or the terminal had been in front of
    /// them for a few seconds. What the agent did after is
    /// new to them.
    pub seen: Option<SystemTime>,
}

/// How long a launch is kept for a session no snapshot lists: its worktree
/// can take a while to appear, but not forever.
pub const PENDING_LAUNCH_FOR: Duration = Duration::from_mins(5);

/// Whether an agent has been listed by a snapshot, and its launch by this TUI.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Seen {
    /// Not launched here and not listed yet.
    #[default]
    Unlaunched,
    /// Launched here and waiting for a snapshot to list it.
    Pending {
        launched_at: SystemTime,
    },
    Listed,
}

impl Seen {
    /// Whether a launch is still waiting to be listed at `now`.
    pub fn pending(self, now: SystemTime) -> bool {
        matches!(self, Self::Pending { launched_at }
            if now.duration_since(launched_at).is_ok_and(|age| age <= PENDING_LAUNCH_FOR) || now < launched_at)
    }
}

impl Tracked {
    /// Its session was started or resurrected here at `at`.
    pub fn launched(&mut self, at: SystemTime) {
        self.seen = match self.seen {
            Seen::Listed => Seen::Listed,
            Seen::Unlaunched | Seen::Pending { .. } => Seen::Pending { launched_at: at },
        };
    }

    /// A snapshot lists it.
    pub fn listed(&mut self) {
        self.seen = Seen::Listed;
    }
}

/// What is known about one subagent being watched.
#[derive(Default)]
pub struct Watched {
    pub watch: Watch<Log>,
    /// The subagent as its agent last listed it, kept so a new prompt
    /// clearing finished subagents doesn't take its row from under the
    /// cursor. Marked finished once the activity drops it, since nothing
    /// will say so afterwards.
    pub held: Option<Subagent>,
}
