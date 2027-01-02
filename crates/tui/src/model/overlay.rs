use std::time::Instant;

use agent_core::model::{Called, Entry, EntryState, Running, Startable};
use agent_core::names::{HarnessId, SessionName};
use agent_core::ops::{
    Approved, BranchChoices, End, Fleet, Hazardous, Kill, RemovalPlan, Restart, RestartApproval,
    RestartPlan, Stake, Stops, Switch, WouldSwitch,
};
use agent_term::truncate_end;
use crossterm::event::KeyEvent;

use super::{
    LogKey, Missing, Model, NewAgent, Reach, Status, StatusKind, Ticket, Windows, WorkRoom,
};
use crate::cause::Cause;
use crate::folders::stepped;
use crate::in_flight::Underway;
use crate::marks::{Bulk, Gathering, Marks};
use crate::moving::MoveBox;
use crate::picker::RepoPicker;
use crate::track::{Compose, Content};
use crate::typed::{Choice, Line, Message};

/// A filter and a selection within its matches. `offset` is view state:
/// the first visible row, kept stable while the selection moves.
#[derive(Debug, Default, Clone)]
pub struct Query {
    pub text: Line,
    index: usize,
    pub offset: usize,
}

impl Query {
    pub fn index(&self, len: usize) -> usize {
        self.index.min(len.saturating_sub(1))
    }

    pub fn pick<'a, T>(&self, items: &'a [T]) -> Option<&'a T> {
        items.get(self.index(items.len()))
    }

    pub fn step(&mut self, delta: isize, len: usize) {
        self.index = stepped(Some(self.index(len)), delta, len).unwrap_or(0);
    }

    pub fn press(&mut self, key: &KeyEvent) {
        if self.text.press(key) {
            self.index = 0;
        }
    }

    pub fn paste(&mut self, pasted: &str) {
        if self.text.paste(pasted) {
            self.index = 0;
        }
    }
}

/// What lives only in this TUI: drafted review comments and messages
/// written or sent whose answer hasn't come.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unsent {
    pub comments: usize,
    pub messages: usize,
    /// Restarts waiting behind the one in flight, which quitting drops.
    pub restarts: usize,
}

pub enum Confirm {
    Kill(Running),
    Quit(Unsent),
    Remove(Proposal),
    Restart(Box<RestartAsk>),
    Switch(Box<SwitchAsk>),
    Restarts(Box<FleetAsk>),
    Branches(Box<BranchesAsk>),
    NoBranches,
    MarkedKills(Bulk<Running>),
    MarkedRemovals(Box<Bulk<Proposal>>),
    MarkedRestarts(Box<Bulk<RestartAsk>>),
}

pub struct BranchesAsk {
    pub removal: Option<Proposal>,
    pub branches: BranchChoices,
    pub at: usize,
}

impl BranchesAsk {
    pub fn go_key(&self) -> char {
        match (self.branches.at_stake(), &self.removal) {
            (Stake::Work, _) => 'Y',
            (Stake::Nothing, Some(removal)) => removal.primary().0,
            (Stake::Nothing, None) => 'y',
        }
    }
}

/// A restart that needs the user's word, because it would interrupt the
/// agent or close the window another place shows it in.
pub struct RestartAsk {
    pub go: RestartApproval,
    pub windows: Option<Windows>,
}

impl RestartAsk {
    pub fn plan(&self) -> &RestartPlan {
        self.go.plan()
    }

    pub fn stops(&self) -> Option<&Stops> {
        self.go.stops()
    }

    pub fn go(self) -> Restart {
        self.go.proceed()
    }
}

/// A switch to another harness that needs the user's word, as a restart does.
pub enum SwitchAsk {
    Stops(WouldSwitch, Option<Windows>),
    Disconnects(Switch, Windows),
}

impl SwitchAsk {
    pub fn switch(&self) -> &Switch {
        match self {
            Self::Stops(would_switch, _) => would_switch.switch(),
            Self::Disconnects(go, _) => go,
        }
    }

    pub fn stops(&self) -> Option<&Stops> {
        match self {
            Self::Stops(would_switch, _) => Some(would_switch.stops()),
            Self::Disconnects(..) => None,
        }
    }

    pub fn windows(&self) -> Option<&Windows> {
        match self {
            Self::Stops(_, windows) => windows.as_ref(),
            Self::Disconnects(_, windows) => Some(windows),
        }
    }

    pub fn go(self) -> Switch {
        match self {
            Self::Stops(would_switch, _) => would_switch.force(),
            Self::Disconnects(go, _) => go,
        }
    }
}

/// Every restart `R` found, put to the user, and how many of those agents
/// another window shows.
pub struct FleetAsk {
    pub fleet: Fleet,
    pub elsewhere: usize,
}

/// What the restart thread was given and what came back, until the last
/// answer arrives. A restart still pending is what cards read as restarting.
#[derive(Debug, Default)]
pub struct Batch {
    pending: Vec<SessionName>,
    finished: Vec<(SessionName, Finish)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Finish {
    Restarted {
        end: End,
        label: &'static str,
    },
    /// What the restart would stop that the user wasn't shown, found when
    /// it ran, so it was left alone.
    Skipped(Stops),
    Failed(Cause),
}

impl Batch {
    pub fn add(&mut self, name: SessionName) {
        self.pending.push(name);
    }

    /// Those that haven't answered.
    pub fn names(&self) -> &[SessionName] {
        &self.pending
    }

    /// Restarts that haven't begun, which quitting drops. The first pending
    /// one is the one in flight.
    pub fn queued(&self) -> usize {
        self.pending.len().saturating_sub(1)
    }

    /// Records how `name` went. A name nothing is waiting on is ignored.
    pub fn answer(&mut self, name: &SessionName, finish: Finish) {
        if let Some(at) = self.pending.iter().position(|n| n == name) {
            self.pending.remove(at);
            self.finished.push((name.clone(), finish));
        }
    }

    /// Whether it was given any and all have answered.
    pub fn is_done(&self) -> bool {
        self.pending.is_empty() && !self.finished.is_empty()
    }

    /// What to say while quitting waits for the restart in flight.
    pub fn finishing(&self, m: &Model) -> Option<String> {
        self.pending
            .first()
            .map(|name| format!("finishing restart of {}", m.called(name).ongoing()))
    }

    pub fn progress(&self, m: &Model) -> Option<String> {
        let name = self.pending.first()?;
        Some(match self.pending.len() + self.finished.len() {
            1 => format!("restarting {}", m.called(name).ongoing()),
            total => format!("restarting {} of {total}…", self.finished.len() + 1),
        })
    }

    /// What the status bar says once every restart has answered. It is an
    /// error when any failed.
    pub fn summary(&self, at: Instant, m: &Model) -> Status {
        let (text, kind) = self.said(m);
        Status { text, kind, at }
    }

    fn said(&self, m: &Model) -> (String, StatusKind) {
        if let [(name, Finish::Restarted { end, label })] = self.finished.as_slice() {
            return (end.says(&m.called(name), label), StatusKind::Info);
        }
        let (mut started, mut stopped) = (0, 0);
        let (mut skipped, mut failures) = (Vec::new(), Vec::new());
        for (name, finish) in &self.finished {
            let called = m.called(name);
            match finish {
                Finish::Restarted {
                    end: End::Started, ..
                } => started += 1,
                Finish::Restarted {
                    end: End::LeftExited,
                    ..
                } => stopped += 1,
                Finish::Skipped(stops) => {
                    skipped.push(format!(
                        "skipped {called}: {}",
                        agent_term::skipped_because(stops)
                    ));
                }
                Finish::Failed(cause) => {
                    failures.push(format!("{called}: {}", cause.first_line(m)));
                }
            }
        }
        let mut parts = Vec::new();
        if started > 0 {
            parts.push(format!("restarted {started}"));
        }
        if stopped > 0 {
            parts.push(format!("stopped {stopped} exited"));
        }
        if !failures.is_empty() {
            parts.push(format!("{} failed", failures.len()));
        }
        let kind = if failures.is_empty() {
            StatusKind::Info
        } else {
            StatusKind::Error
        };
        parts.extend(skipped);
        parts.extend(failures);
        if parts.is_empty() {
            parts.push("nothing restarted".to_string());
        }
        (parts.join(" · "), kind)
    }
}

/// A removal waiting for the user's answer.
pub enum Proposal {
    /// Nothing would be lost.
    Clean(Approved),
    /// Something would be lost, so only discarding it goes ahead.
    Hazardous(Hazardous),
}

/// What an answer to a [`Proposal`] does.
pub enum Answer {
    Remove(Approved),
    /// Stop the session and keep everything else.
    KillOnly(Kill),
}

/// A key a [`Proposal`] offers.
pub struct Offer {
    pub key: char,
    pub label: &'static str,
    pub effect: OfferEffect,
}

/// Stops the session and keeps everything else, when it's running.
pub const KILL_ONLY: char = 'd';

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfferEffect {
    Destroys,
    Keeps,
}

impl From<RemovalPlan> for Proposal {
    fn from(plan: RemovalPlan) -> Self {
        match plan.approve() {
            Ok(approved) => Self::Clean(approved),
            Err(hazardous) => Self::Hazardous(hazardous),
        }
    }
}

impl Proposal {
    pub fn plan(&self) -> &RemovalPlan {
        match self {
            Self::Clean(approved) => approved.plan(),
            Self::Hazardous(hazardous) => hazardous.plan(),
        }
    }

    /// The key that goes ahead with removing, and what it's called.
    fn primary(&self) -> (char, &'static str) {
        match self {
            Self::Clean(_) => ('y', "remove"),
            Self::Hazardous(_) => ('Y', "discard and remove"),
        }
    }

    /// Goes ahead, discarding what a hazardous removal would lose, as its
    /// primary key does once the user has seen the hazards.
    pub fn go(self) -> Approved {
        match self {
            Self::Clean(approved) => approved,
            Self::Hazardous(hazardous) => hazardous.force(),
        }
    }

    /// The keys on offer, in display order. [`Proposal::answer`] accepts
    /// exactly these.
    pub fn offers(&self) -> Vec<Offer> {
        let (key, label) = self.primary();
        let remove = Offer {
            key,
            label,
            effect: OfferEffect::Destroys,
        };
        let kill = self.plan().kill_only().map(|_| Offer {
            key: KILL_ONLY,
            label: "kill only",
            effect: OfferEffect::Keeps,
        });
        std::iter::once(remove).chain(kill).collect()
    }

    /// What `key` does, or the proposal back if it isn't on offer.
    pub fn answer(self, key: char) -> Result<Answer, Self> {
        if key == self.primary().0 {
            return Ok(Answer::Remove(self.go()));
        }
        match (key, self.plan().kill_only()) {
            (KILL_ONLY, Some(kill)) => Ok(Answer::KillOnly(kill)),
            _ => Err(self),
        }
    }
}

/// An agent that can be messaged.
pub struct Reachable<'a> {
    name: &'a SessionName,
}

impl<'a> Reachable<'a> {
    pub fn name(&self) -> &'a SessionName {
        self.name
    }
}

/// Why `s` can't message an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unreachable {
    NotRunning,
    Own,
    Busy(Underway),
    /// No hook activity: whether a menu is open can't be known.
    Unreported,
}

/// The keybindings list: what's typed to narrow it, the row under the
/// cursor and, as view state, the first visible line.
#[derive(Debug, Default, Clone)]
pub struct HelpState {
    pub filter: Line,
    /// `j` and `k` move until typing has started, then they are letters.
    pub typing: bool,
    pub selected: usize,
    pub offset: usize,
}

/// A comment being typed on lines of a diff.
pub struct CommentDraft {
    pub to: SessionName,
    pub lines: Vec<crate::review::LineInfo>,
    pub text: crate::typed::Message,
    /// The commit the lines are from, when they aren't the checkout's.
    pub rev: Option<crate::review::Rev>,
}

/// Whom what is typed in the box `s` and `N` open is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recipient {
    /// Its message is the agent's `Compose`.
    Agent(SessionName),
    /// An agent with no repo that `⏎` starts. Its task is `Model::errand`.
    NoRepo,
}

/// The task typed for an agent with no repo, until an agent has it. It stays
/// across the box closing.
pub enum Errand {
    Editing {
        text: Message,
        /// Why the last start made no agent, until the text is edited.
        failed: Option<Cause>,
        /// The harness picked for this one-off, or `None` to use the active default.
        harness: Option<HarnessId>,
    },
    /// Its agent is being made, which is answered for `ticket`.
    Starting {
        text: Message,
        ticket: Ticket,
        harness: Option<HarnessId>,
    },
}

impl Errand {
    pub fn holds_work(&self) -> bool {
        match self {
            Self::Editing { text, .. } => !text.is_blank(),
            Self::Starting { .. } => true,
        }
    }

    pub fn harness(&self) -> Option<&HarnessId> {
        match self {
            Self::Editing { harness, .. } | Self::Starting { harness, .. } => harness.as_ref(),
        }
    }

    pub fn set_harness(&mut self, id: HarnessId) {
        match self {
            Self::Editing { harness, .. } | Self::Starting { harness, .. } => *harness = Some(id),
        }
    }
}

impl Default for Errand {
    fn default() -> Self {
        Self::Editing {
            text: Message::default(),
            failed: None,
            harness: None,
        }
    }
}

/// What the box for a [`Recipient`] holds.
pub enum Written<'a> {
    Editing(&'a Message),
    /// With the worker, so it can't be edited.
    Sending,
}

/// Whether switching harnesses transfers the previous conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoffEstimate {
    Checking(Ticket),
    Available(agent_core::handoff::HandoffPreview),
    None,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchStep {
    ChooseHarness(Choice<HarnessId>),
    ChooseModel {
        target: HarnessId,
        /// Empty for the one the harness uses by default.
        model: Line,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HarnessPicker {
    /// Setting the harness for the `New one-off` composer.
    NewNoRepo(Choice<HarnessId>),
    /// Switching an existing agent (main checkout, worktree, or no-repo folder)
    /// to a different harness.
    SwitchAgent {
        at: Box<Startable>,
        /// The session it had when the picker opened.
        shown: Option<Box<agent_core::sessions::SessionInfo>>,
        current: Option<HarnessId>,
        estimate: HandoffEstimate,
        mode: agent_core::handoff::SwitchMode,
        step: SwitchStep,
    },
}

pub enum Overlay {
    None,
    New(Box<NewAgent>),
    Switcher(crate::switcher::Switcher),
    Picker(RepoPicker),
    Confirm(Confirm),
    Move(Box<MoveBox>),
    Help(HelpState),
    /// The configured actions, to run on this agent.
    Actions(SessionName),
    HarnessPicker(HarnessPicker),
    Talk(Recipient),
    /// The box for the message in `Model::broadcast`, to these agents.
    Broadcast(Marks),
    /// Working out what a bulk confirmation will say. It replaces this
    /// when the last answer arrives.
    Gathering(Box<Gathering>),
    /// A comment being typed on lines of a diff, for an agent's draft review.
    Comment(CommentDraft),
    /// Working out what the confirmation will say. It replaces this when
    /// the answer arrives.
    Planning {
        ticket: Ticket,
        planning: Planning,
    },
    /// Shows what `Model::deleting` says.
    Deleting,
}

/// What the user is told an agent is called. Shown as it is, a title is cut so
/// that what is said about its agent still shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mention {
    Name(String),
    Title(String),
}

/// Columns a title gets where something is said about its agent.
pub const TITLE_MENTIONED: usize = 24;

impl Mention {
    pub fn of(called: Called<'_>) -> Self {
        match called {
            Called::Name(name) => Self::Name(name.to_string()),
            Called::Title(title) => Self::Title(title.as_str().to_owned()),
        }
    }

    /// Its title cut to `columns`, for a box, which has more room than a line.
    /// A name is left whole.
    pub fn within(&self, columns: usize) -> String {
        match self {
            Self::Name(name) => name.clone(),
            Self::Title(title) => truncate_end(title, columns),
        }
    }

    /// The end of a line about something still happening, with one `…` even
    /// after a cut title.
    pub fn ongoing(&self) -> String {
        self.ongoing_within(TITLE_MENTIONED)
    }

    pub fn ongoing_within(&self, columns: usize) -> String {
        format!("{}…", self.within(columns).trim_end_matches('…'))
    }
}

impl std::fmt::Display for Mention {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.within(TITLE_MENTIONED))
    }
}

/// What a plan is being made for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Planning {
    Removal(SessionName),
    Branches,
    Restart(SessionName),
    Switch(SessionName),
    Restarts,
}

impl Planning {
    pub fn checking(&self) -> &'static str {
        match self {
            Self::Removal(_) => "checking what would be lost…",
            Self::Branches => "listing branches…",
            Self::Restart(_) | Self::Switch(_) | Self::Restarts => {
                "checking what would be interrupted…"
            }
        }
    }
}

/// What `s` answers and the agent it goes to: the entry under a log's cursor,
/// or what is wrong with the selected branch.
#[derive(Debug, Clone)]
pub struct ReplyTo {
    pub to: SessionName,
    pub content: Content,
}

impl Model {
    /// The agent `s` may message: it's live, isn't the one this TUI runs in,
    /// and reports through hooks, which is the only way to know when a menu
    /// is open in it.
    pub fn reachable<'a>(&'a self, entry: &'a Entry) -> Result<Reachable<'a>, Unreachable> {
        match (self.reach(entry), entry.state()) {
            (Reach::Busy(underway), _) => return Err(Unreachable::Busy(underway)),
            (
                Reach::Own | Reach::Other { .. },
                EntryState::Exited(_) | EntryState::Idle(_) | EntryState::Unhostable(_),
            ) => return Err(Unreachable::NotRunning),
            (Reach::Own, EntryState::Live) => return Err(Unreachable::Own),
            (Reach::Other { .. }, EntryState::Live) => {}
        }
        self.activity(entry.name()).ok_or(Unreachable::Unreported)?;
        Ok(Reachable { name: entry.name() })
    }

    /// What a reply to the entry under [0]'s cursor would quote: a log entry,
    /// or a check or a thread of a branch.
    pub(super) fn reply_target(&self) -> Option<ReplyTo> {
        use crate::log::{Quote, Whose};
        let quoting = |quote| Content::Written {
            quote: Some(quote),
            text: Message::default(),
        };
        if let Some(key) = self.open_log() {
            let contents = self.contents(&key)?;
            let at = contents.at(self.nav(&key)?)?;
            let whose = match &key {
                LogKey::Subagent((_, id)) => Whose::Subagent(self.subagent_label(id)),
                LogKey::Activity(_) => Whose::Activity,
            };
            return Some(ReplyTo {
                to: key.session().clone(),
                content: quoting(Quote::of(&contents.entries[at].0, whose)?),
            });
        }
        if self.hover()?.is_branch_page() {
            let to = self.selected_entry()?.name().clone();
            let line = self.docs.lines().get(self.diff_view.cursor)?;
            let quote = match &line.kind {
                crate::review::LineKind::Check { quote, .. }
                | crate::review::LineKind::Thread { quote, .. } => Quote::from_text(quote)?,
                _ => return None,
            };
            return Some(ReplyTo {
                to,
                content: quoting(quote),
            });
        }
        None
    }

    /// The comments drafted on diffs for `name`, until sent.
    pub fn draft(&self, name: &SessionName) -> &[crate::review::Comment] {
        self.agents.get(name).map_or(&[], |t| t.draft.as_slice())
    }

    /// What is written for `to`, if anything is.
    pub fn written(&self, to: &Recipient) -> Option<Written<'_>> {
        Some(match to {
            Recipient::Agent(name) => match self.tracked(name)?.compose.as_ref()? {
                Compose::Editing(content) => Written::Editing(content.text()),
                Compose::Sending { .. } => Written::Sending,
            },
            Recipient::NoRepo => match &self.errand {
                Errand::Editing { text, .. } => Written::Editing(text),
                Errand::Starting { .. } => Written::Sending,
            },
        })
    }

    /// How many comments are drafted across every agent.
    pub fn drafted(&self) -> usize {
        self.agents.values().map(|t| t.draft.len()).sum()
    }

    /// What quitting would lose across every agent.
    pub fn unsent(&self) -> Unsent {
        Unsent {
            comments: self.drafted(),
            messages: self
                .agents
                .values()
                .filter_map(|t| t.compose.as_ref())
                .filter(|c| c.holds_work())
                .count()
                + usize::from(self.broadcast.holds_work())
                + usize::from(self.errand.holds_work()),
            restarts: self.in_flight.queued_restarts(),
        }
    }

    /// Whether [3] is shown at this height, which the keys that move to it
    /// need.
    pub fn require_room(&self) -> Result<(), Missing> {
        match self.work_room {
            WorkRoom::Fits => Ok(()),
            WorkRoom::TooShort => Err(Missing::Room),
        }
    }
}
