use agent_core::brand::{Symbol, brand, symbol};
use std::collections::{BTreeMap, HashMap, HashSet, hash_map};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use agent_core::actions::Actions;
use agent_core::activity::{
    Activity, AgentId, BackgroundCommands, CommandLine, Hold, Origin as Asker,
    Running as RunningCommand, State, Subagent, TaskId, ToolId,
};
use agent_core::discover::{Searched, by_name};
use agent_core::model::{
    Called, Entry, EntryKind, EntryState, Group, Removable, Repo, RepoKey, Revival, Running,
    Snapshot, Startable, Unremovable, Unstartable,
};
use agent_core::names::{
    AgentName, BranchName, Checkout, NameError, NameLimit, Prompt, PullRequest, SessionName, Title,
    WebLink,
};
use agent_core::ops::{
    Approved, End, Fleet, Hazardous, Kill, RemovalPlan, Restart, RestartApproval, RestartPlan,
    Stops, Switch, WouldSwitch,
};
use agent_core::paths::{AgentWorktree, RepoRoot, Typed, typed_path_from};
use agent_core::ports::{
    ActivityDetail, Branches, CallKind, Change, ClientId, DiffBase, FileState, HarnessId,
    Observation, Place, Progress, PullChecks, Trunk, Uncommitted, WorktreeFacts,
};
use agent_core::predecessor::Predecessor;
use agent_core::revision::{BaseRef, BranchBase, BranchRange, Commit, CommitSha, DiffRange};
use agent_core::sentence::Sentence;
use agent_term::{Emulator, ShownCommand, ShownName, TermSize, Terminal, truncate_end};
use ratatui::layout::Rect;

use crate::branches::{
    BranchList, BranchRow, BranchSpot, BranchTree, Foldable, MissingBranch, NoStack, Room, Rung,
    Shows, Unbased,
};
use crate::cause::Cause;
use crate::document::{
    BranchKey, CommitKey, DiffKey, Documents, FolderKey, FolderOf, Hover, Key, RangeBranchKey,
    RangeDiffKey, StackKey,
};
use crate::folders::{PathField, place_of};
use crate::keyspec::Sendable;
use crate::log::Nav;
use crate::marks::{Broadcast, Bulk, Gathering, Mark, Marks, Removals};
use crate::moving::{MoveBox, Moves};
use crate::output::OutputWatch;
use crate::palette::Palette;
use crate::picker::RepoPicker;
use crate::touched::{self, Roots, TouchedFile};
use crate::track::{
    BranchesFrom, CachedBranches, CachedTree, Compose, Content, FactsEpoch, FactsRead, RangeRead,
    Starting, TreeSource,
};
pub use crate::track::{Inspected, Tracked, Watched};
use crate::tree::{self, ChangesView, Node, TreeRow};
use crate::typed::Message;

pub const PREVIEW_DEBOUNCE: Duration = Duration::from_millis(150);
pub const INFO_TTL: Duration = Duration::from_secs(4);
pub const WARNING_TTL: Duration = Duration::from_secs(30);

/// How long the prompt must be still before the model is asked.
pub const NAMING_DEBOUNCE: Duration = Duration::from_millis(900);
/// Prompts this short are named from their words. Asking isn't worth it.
const NAMING_MIN_WORDS: usize = 3;

/// The sidebar panel `j`/`k` act on in NAV, and how far it has moved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Panel {
    /// [1]: they move the selection.
    Agents,
    /// [2]: they scroll the selected agent's details down `offset` rows
    /// and move the cursor over the activity and its subagents.
    Agent { offset: usize, row: ActivityRow },
    /// [3]: they move the cursor over the selected agent's files, branches,
    /// commits, or drilled-in branch/commit files.
    Changes { file: usize },
    /// The keys are in the document [0] shows for the list panel it came
    /// from, whose cursor still says which document. The activity it was sent
    /// from by one of its entries, if it was, is where `Esc` returns to.
    Main(Origin, Option<ActivitySpot>),
}

/// Where the activity in [0] was when one of its entries took [0] elsewhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivitySpot {
    pub agent: SessionName,
    pub offset: usize,
    pub row: ActivityRow,
    /// The [3] tab and drill state before opening a diff, restored on `Esc`.
    pub tab: ChangesTab,
    pub drill: Option<Box<ChangesDrill>>,
}

impl ActivitySpot {
    /// The panel with the keys back on the activity.
    pub fn panel(self) -> Panel {
        Panel::Main(
            Origin::Activity {
                offset: self.offset,
                row: self.row,
            },
            None,
        )
    }
}

/// The list panel a focused document in [0] came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    Activity { offset: usize, row: ActivityRow },
    Changes { file: usize },
}

/// The row [2]'s cursor is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivityRow {
    Main,
    /// A subagent of the agent `by`.
    Subagent {
        by: SessionName,
        id: AgentId,
    },
    /// A background command of the agent `by`, listed below its subagents.
    Command {
        by: SessionName,
        id: TaskId,
    },
}

/// Whether the listing a command came from still names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    Listed,
    /// The latest listing left it out. It stays only while the cursor is on
    /// it, as it was.
    Ended,
}

/// A background command as [2] and [0] show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandItem<'a> {
    pub id: &'a TaskId,
    pub name: ShownName,
    pub command: &'a CommandLine,
    pub description: Option<&'a str>,
    pub running_at_least: Duration,
    /// When the listing that named it was made.
    pub listed: SystemTime,
    pub presence: Presence,
}

impl<'a> CommandItem<'a> {
    /// `None` when nothing about the command can be drawn as its name.
    fn of(running: RunningCommand<'a>, listed: SystemTime) -> Option<Self> {
        let ShownCommand {
            name,
            running_at_least,
        } = ShownCommand::of(running)?;
        Some(Self {
            id: running.id,
            name,
            command: running.command,
            description: running.description,
            running_at_least,
            listed,
            presence: Presence::Listed,
        })
    }
}

/// The command [2]'s cursor is on, as its agent last listed it, kept after
/// the listing drops it so the row and an open document stay until the
/// cursor leaves. It is by definition no longer listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldCommand {
    id: TaskId,
    name: ShownName,
    command: CommandLine,
    description: Option<String>,
    running_at_least: Duration,
    listed: SystemTime,
    /// Where it stood among the commands, so it keeps its place in the list.
    slot: usize,
}

impl HeldCommand {
    fn of(item: &CommandItem<'_>, slot: usize) -> Self {
        Self {
            id: item.id.clone(),
            name: item.name.clone(),
            command: item.command.clone(),
            description: item.description.map(str::to_string),
            running_at_least: item.running_at_least,
            listed: item.listed,
            slot,
        }
    }

    fn item(&self) -> CommandItem<'_> {
        CommandItem {
            id: &self.id,
            name: self.name.clone(),
            command: &self.command,
            description: self.description.as_deref(),
            running_at_least: self.running_at_least,
            listed: self.listed,
            presence: Presence::Ended,
        }
    }
}

/// An agent's commands in [2], at least one, longest running first. Only
/// the ones that can be named are here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commands<'a> {
    first: CommandItem<'a>,
    rest: Vec<CommandItem<'a>>,
}

impl<'a> Commands<'a> {
    /// What a listing names that can be drawn, or nothing when none can.
    pub fn listed(commands: &'a BackgroundCommands) -> Option<Self> {
        let at = commands.listed_at();
        let mut items = commands
            .iter()
            .filter_map(|running| CommandItem::of(running, at));
        let first = items.next()?;
        Some(Self {
            first,
            rest: items.collect(),
        })
    }

    /// With `held` at `slot` among them, unless they name it.
    fn holding(mut self, held: CommandItem<'a>, slot: usize) -> Self {
        if self.get(held.id).is_some() {
            return self;
        }
        match slot.checked_sub(1) {
            None => {
                let first = std::mem::replace(&mut self.first, held);
                self.rest.insert(0, first);
            }
            Some(after) => self.rest.insert(after.min(self.rest.len()), held),
        }
        self
    }

    pub fn iter(&self) -> impl Iterator<Item = &CommandItem<'a>> {
        std::iter::once(&self.first).chain(&self.rest)
    }

    pub fn get(&self, id: &TaskId) -> Option<&CommandItem<'a>> {
        self.iter().find(|item| item.id == id)
    }

    /// The one that has run longest.
    pub fn longest(&self) -> &CommandItem<'a> {
        &self.first
    }

    pub fn count(&self) -> NonZeroUsize {
        NonZeroUsize::MIN.saturating_add(self.rest.len())
    }
}

/// Where [2]'s cursor is, in the list it is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spot<'a> {
    Main,
    Subagent(&'a AgentId),
    Command(&'a TaskId),
}

impl Spot<'_> {
    /// The stored cursor for this spot in `by`'s list.
    pub fn row(&self, by: &SessionName) -> ActivityRow {
        match self {
            Self::Main => ActivityRow::Main,
            Self::Subagent(id) => ActivityRow::Subagent {
                by: by.clone(),
                id: (*id).clone(),
            },
            Self::Command(id) => ActivityRow::Command {
                by: by.clone(),
                id: (*id).clone(),
            },
        }
    }
}

/// The two tabs of `[2] Activity · Commands`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ActivityTab {
    #[default]
    Activity,
    Commands,
}

impl ActivityTab {
    pub fn toggled(self) -> Self {
        match self {
            Self::Activity => Self::Commands,
            Self::Commands => Self::Activity,
        }
    }
}

/// The three tabs of `[3] Files · Branches · Commits`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ChangesTab {
    #[default]
    Files,
    Branches,
    Commits,
}

impl ChangesTab {
    pub fn cycle(self, direction: Direction) -> Self {
        match (self, direction) {
            (Self::Files, Direction::Forward) | (Self::Commits, Direction::Back) => Self::Branches,
            (Self::Branches, Direction::Forward) | (Self::Files, Direction::Back) => Self::Commits,
            (Self::Commits, Direction::Forward) | (Self::Branches, Direction::Back) => Self::Files,
        }
    }

    pub fn next(self) -> Self {
        self.cycle(Direction::Forward)
    }
}

/// What the range `[3]` has drilled into is of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeOf {
    Branch,
    WholeStack,
}

/// When `[3]` has drilled into a branch, stack, or commit's changed file tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangesDrill {
    /// What is checked out, uncommitted files included.
    Head { agent: SessionName, label: String },
    /// A branch that isn't, or a whole stack.
    Range {
        agent: SessionName,
        repo: RepoRoot,
        range: BranchRange,
        of: RangeOf,
    },
    Commit {
        agent: SessionName,
        repo: RepoRoot,
        commit: Commit,
        return_row: usize,
    },
}

impl ChangesDrill {
    pub fn agent(&self) -> &SessionName {
        match self {
            Self::Head { agent, .. } | Self::Range { agent, .. } | Self::Commit { agent, .. } => {
                agent
            }
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Head { label, .. } => label,
            Self::Range { range, of, .. } => match of {
                RangeOf::Branch => range.head.as_str(),
                RangeOf::WholeStack => "whole stack",
            },
            Self::Commit { commit, .. } => commit.sha.short(),
        }
    }

    /// The range its files are read from, and the repo to read it in. The
    /// checkout's own files come with its facts.
    pub fn diff_range(&self) -> Option<(&RepoRoot, DiffRange)> {
        match self {
            Self::Head { .. } => None,
            Self::Range { repo, range, .. } => Some((repo, DiffRange::Branch(range.clone()))),
            Self::Commit { repo, commit, .. } => {
                Some((repo, DiffRange::Commit(commit.sha.clone())))
            }
        }
    }
}

/// [2] for the selected agent: the activity, its subagents, and its
/// commands under a heading when it has any, with where the cursor is. Every
/// reader of [2] (drawing, hover, clicks, moves, `n of m`) reads this one
/// value.
#[derive(Debug)]
pub struct ActivityList<'a> {
    pub tab: ActivityTab,
    /// Oldest first, including one held after its activity dropped it.
    pub subagents: Vec<(&'a AgentId, &'a Subagent)>,
    pub commands: Option<Commands<'a>>,
    cursor: Spot<'a>,
    position: usize,
}

impl<'a> ActivityList<'a> {
    fn new(
        tab: ActivityTab,
        subagents: Vec<(&'a AgentId, &'a Subagent)>,
        commands: Option<Commands<'a>>,
    ) -> Self {
        Self {
            tab,
            subagents,
            commands,
            cursor: Spot::Main,
            position: 0,
        }
    }

    /// Where the cursor is, with `stored` the cursor kept for `by`. The
    /// first spot of the active tab when `stored` isn't in the list.
    fn placed(mut self, stored: Option<&ActivityRow>, by: &SessionName) -> Self {
        let first = self.spots().next();
        if let Some(first) = first {
            self.cursor = first;
        }
        let found = self
            .spots()
            .enumerate()
            .find(|(_, spot)| match (stored, spot) {
                (Some(ActivityRow::Subagent { by: b, id }), Spot::Subagent(listed)) => {
                    b == by && id == *listed
                }
                (Some(ActivityRow::Command { by: b, id }), Spot::Command(listed)) => {
                    b == by && id == *listed
                }
                (Some(ActivityRow::Main), Spot::Main) => true,
                _ => false,
            });
        if let Some((position, spot)) = found {
            self.position = position;
            self.cursor = spot;
        }
        self
    }

    pub fn cursor(&self) -> Spot<'a> {
        self.cursor
    }

    /// The spot under the cursor, or `None` when the active tab lists nothing.
    pub fn selected_spot(&self) -> Option<Spot<'a>> {
        (self.count() > 0).then_some(self.cursor)
    }

    /// The cursor's place among the spots, 0 for the first spot.
    pub fn position(&self) -> usize {
        self.position
    }

    pub fn count(&self) -> usize {
        let commands = self.commands.as_ref().map_or(0, |c| c.count().get());
        match self.tab {
            ActivityTab::Activity => 1 + self.subagents.len() + commands,
            ActivityTab::Commands => commands,
        }
    }

    /// Every spot the cursor can stop on, in the order [2] lists them.
    pub fn spots(&self) -> impl Iterator<Item = Spot<'a>> + '_ {
        let main = (self.tab == ActivityTab::Activity).then_some(Spot::Main);
        let subagents = match self.tab {
            ActivityTab::Activity => self.subagents.as_slice(),
            ActivityTab::Commands => &[],
        };
        main.into_iter()
            .chain(subagents.iter().map(|(id, _)| Spot::Subagent(id)))
            .chain(
                self.commands
                    .iter()
                    .flat_map(|commands| commands.iter().map(|item| Spot::Command(item.id))),
            )
    }

    /// The spot `to` picks from the cursor's place and the last place.
    pub fn moved(&self, to: impl FnOnce(usize, usize) -> usize) -> Spot<'a> {
        let spots: Vec<Spot<'a>> = self.spots().collect();
        let Some(last) = spots.len().checked_sub(1) else {
            return Spot::Main;
        };
        spots[to(self.position, last).min(last)]
    }

    pub fn command(&self, id: &TaskId) -> Option<&CommandItem<'a>> {
        self.commands.as_ref()?.get(id)
    }
}

/// The first of [2]'s lines drawn at its top. A line counts the `commands`
/// heading, which no row stands for, so it is not the line of any hit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FirstLine(pub usize);

/// One of [2]'s rows as drawn: which line it is on, and what a click on it
/// points the cursor at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityHit {
    pub line: usize,
    pub row: ActivityRow,
}

/// The list panel the keys act on, whether they're in it or in the document
/// [0] shows for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Listed<'a> {
    Agents,
    Agent { offset: usize, row: &'a ActivityRow },
    Changes { file: usize },
}

impl Origin {
    fn into_panel(self) -> Panel {
        match self {
            Self::Activity { offset, row } => Panel::Agent { offset, row },
            Self::Changes { file } => Panel::Changes { file },
        }
    }
}

impl Panel {
    pub fn seat(&self) -> Seat {
        match self {
            Self::Agents => Seat::Agents,
            Self::Agent { .. } => Seat::Activity,
            Self::Changes { .. } => Seat::Changes,
            Self::Main(..) => Seat::Document,
        }
    }

    /// [2] with the cursor on the activity, scrolled to the top.
    pub const fn activity() -> Self {
        Self::Agent {
            offset: 0,
            row: ActivityRow::Main,
        }
    }

    pub fn list(&self) -> Listed<'_> {
        match self {
            Self::Agents => Listed::Agents,
            Self::Agent { offset, row } | Self::Main(Origin::Activity { offset, row }, _) => {
                Listed::Agent {
                    offset: *offset,
                    row,
                }
            }
            Self::Changes { file } | Self::Main(Origin::Changes { file }, _) => {
                Listed::Changes { file: *file }
            }
        }
    }

    /// Takes the focus from the document, leaving the list panel it came
    /// from.
    pub fn leave_document(&mut self) {
        if let Self::Main(..) = self
            && let Self::Main(from, _) = std::mem::replace(self, Self::Agents)
        {
            *self = from.into_panel();
        }
    }

    fn origin(self) -> Option<Origin> {
        match self {
            Self::Agent { offset, row } | Self::Main(Origin::Activity { offset, row }, _) => {
                Some(Origin::Activity { offset, row })
            }
            Self::Changes { file } | Self::Main(Origin::Changes { file }, _) => {
                Some(Origin::Changes { file })
            }
            Self::Agents => None,
        }
    }

    /// This panel after a layout settled `list` as its list panel: the
    /// focus on its document survives when the list panel does.
    pub fn with_list(self, list: Self) -> Self {
        match (self, list.origin()) {
            (Self::Main(_, back), Some(from)) => Self::Main(from, back),
            (_, from) => from.map_or(Self::Agents, Origin::into_panel),
        }
    }

    /// The activity the document in [0] was opened from, if one of its entries
    /// sent it here.
    pub fn back(&self) -> Option<&ActivitySpot> {
        match self {
            Self::Main(_, back) => back.as_ref(),
            Self::Agents | Self::Agent { .. } | Self::Changes { .. } => None,
        }
    }

    /// Forgets the way back to the activity.
    pub fn forget_back(&mut self) {
        if let Self::Main(_, back) = self {
            *back = None;
        }
    }

    /// Puts the keys in the panel's document. [1] has none.
    fn focus_document(&mut self) {
        let from = match std::mem::replace(self, Self::Agents) {
            Self::Agent { offset, row } => Origin::Activity { offset, row },
            Self::Changes { file } => Origin::Changes { file },
            panel => {
                *self = panel;
                return;
            }
        };
        *self = Self::Main(from, None);
    }

    pub fn in_main(&self) -> bool {
        matches!(self, Self::Main(..))
    }

    /// The row of [2]'s cursor, while [2] or its document has the keys.
    pub fn activity_row(&self) -> Option<&ActivityRow> {
        match self.list() {
            Listed::Agent { row, .. } => Some(row),
            Listed::Agents | Listed::Changes { .. } => None,
        }
    }

    fn activity_row_mut(&mut self) -> Option<&mut ActivityRow> {
        match self {
            Self::Agent { row, .. } | Self::Main(Origin::Activity { row, .. }, _) => Some(row),
            Self::Agents | Self::Changes { .. } | Self::Main(Origin::Changes { .. }, _) => None,
        }
    }
}

/// Whether the column is tall enough for [3] at all. Until a draw says
/// otherwise there's room, so keys aren't refused on a guess.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkRoom {
    Fits,
    TooShort,
}

/// How the screen is shared between the sidebar and the main view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Screen {
    /// The sidebar beside [0].
    #[default]
    Split,
    /// [0] takes the width. Keys still go to the focused panel.
    Full,
}

/// What a move past the end of a list does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wrap {
    /// Continues from the other end.
    Around,
    /// Stops at the end.
    Clamp,
}

/// Which way a cycle goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Forward,
    Back,
}

impl Direction {
    /// The first of `starts`, which are in order, after `from` going
    /// forward. Going back, the last one before `from`, which is the start
    /// of the section `from` is in when it is past it.
    pub fn next_start(self, starts: &[usize], from: usize) -> Option<usize> {
        match self {
            Self::Forward => starts.iter().copied().find(|&start| start > from),
            Self::Back => starts.iter().rev().copied().find(|&start| start < from),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum View {
    /// The agents that need you, as listed since the tab was entered.
    NeedsYou(Inbox),
    /// Every repo.
    Overview,
    /// One repo.
    Focus,
    /// The pinned agents.
    Pinned,
}

impl View {
    pub fn tab(&self) -> Tab {
        match self {
            Self::NeedsYou(_) => Tab::NeedsYou,
            Self::Overview => Tab::Overview,
            Self::Focus => Tab::Focus,
            Self::Pinned => Tab::Pinned,
        }
    }
}

/// A tab of [1], in the order `[` and `]` cycle them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    NeedsYou,
    Overview,
    Focus,
    Pinned,
}

impl Tab {
    pub const ALL: [Self; 4] = [Self::NeedsYou, Self::Overview, Self::Focus, Self::Pinned];

    fn index(self) -> usize {
        match self {
            Self::NeedsYou => 0,
            Self::Overview => 1,
            Self::Focus => 2,
            Self::Pinned => 3,
        }
    }

    pub fn next(self) -> Self {
        Self::ALL[(self.index() + 1) % Self::ALL.len()]
    }

    pub fn previous(self) -> Self {
        Self::ALL[(self.index() + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

/// The Needs you tab's rows: who needed you when the tab was entered, in
/// the order `a` visits them, then each agent that started needing you
/// since, in the order they did. A row never moves or leaves while the tab
/// is shown, so an agent that stops needing you keeps its place, and only
/// leaving the tab and coming back orders them afresh.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Inbox {
    rows: Vec<SessionName>,
}

impl Inbox {
    fn taken(waiting: Vec<SessionName>) -> Self {
        Self { rows: waiting }
    }

    /// Appends whoever in `waiting` isn't listed yet, and drops the agents
    /// the snapshot no longer has.
    fn admit(&mut self, waiting: Vec<SessionName>, snapshot: &Snapshot, moves: &Moves) {
        self.rows.retain(|name| {
            snapshot.entry(name).is_some() || moves.names().any(|moving| moving == name)
        });
        for name in waiting {
            if !self.rows.contains(&name) {
                self.rows.push(name);
            }
        }
    }

    pub fn rows(&self) -> &[SessionName] {
        &self.rows
    }

    pub fn lists(&self, name: &SessionName) -> bool {
        self.rows.contains(name)
    }

    /// Lists `to` in the row `from` has.
    fn rename(&mut self, from: &SessionName, to: &SessionName) {
        if from != to && self.lists(from) {
            self.rows.retain(|row| row != to);
            if let Some(row) = self.rows.iter_mut().find(|row| *row == from) {
                row.clone_from(to);
            }
        }
    }
}

/// What [3]'s cursor is on, by identity so a refresh can't move it to
/// another row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowId {
    Path(PathBuf),
}

/// What the sidebar selection points at, by identity so it survives refreshes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cursor {
    /// A repo row. Only exists in Overview.
    Repo(RepoKey),
    /// An entry where the tab lists it.
    Entry(SessionName),
}

impl Cursor {
    pub fn entry_name(&self) -> Option<&SessionName> {
        match self {
            Self::Entry(name) => Some(name),
            Self::Repo(_) => None,
        }
    }

    pub fn repo<'a>(&'a self, snapshot: &'a Snapshot) -> Option<&'a Repo> {
        match self {
            Self::Repo(key) => snapshot.repo(key),
            Self::Entry(name) => snapshot.entry(name).map(|(repo, _)| repo),
        }
    }
}

/// What is selected: a row of [1], or, while the tab lists nothing, what
/// was selected before, so [0], [2] and [3] don't empty out because a list
/// is empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    /// A row of [1], highlighted.
    Row(Cursor),
    /// No row is highlighted, since the tab lists nothing, and [0], [2] and
    /// [3] keep showing this until the user selects a row.
    Kept(Cursor),
}

impl Selection {
    pub fn cursor(&self) -> &Cursor {
        match self {
            Self::Row(cursor) | Self::Kept(cursor) => cursor,
        }
    }

    pub fn row(&self) -> Option<&Cursor> {
        match self {
            Self::Row(cursor) => Some(cursor),
            Self::Kept(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    /// A repo listed by its own name. Its entries follow when it's open.
    Repo {
        key: RepoKey,
        fold: Fold,
    },
    Entry {
        name: SessionName,
        place: Placement,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fold {
    Open,
    Closed,
}

impl Fold {
    pub fn toggled(self) -> Self {
        match self {
            Self::Open => Self::Closed,
            Self::Closed => Self::Open,
        }
    }

    pub fn arrow(self) -> &'static str {
        match self {
            Self::Open => "▾ ",
            Self::Closed => "▸ ",
        }
    }
}

/// How an entry row sits in the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// Focus: the whole list is its repo.
    Alone,
    /// Under its open repo row.
    Nested,
    /// Its repo's only listed entry, standing in for the repo row.
    Solo,
    /// In the Pinned tab, with its repo on the right.
    Pinned,
    /// In the Needs you tab, with its repo on the right.
    Inbox,
}

impl Row {
    /// What selecting this row selects.
    pub fn cursor(&self) -> Cursor {
        match self {
            Self::Repo { key, .. } => Cursor::Repo(key.clone()),
            Self::Entry { name, .. } => Cursor::Entry(name.clone()),
        }
    }
}

/// Which repos stay open when they don't all fit: those nearest the
/// selection, while their entries fit in `spare` rows. `sizes` are the
/// rows each repo's entries take, `origin` is where the selection is (0
/// above the repos, `i + 1` in repo `i`), and the repo holding it always
/// opens.
fn folds(sizes: &[usize], origin: usize, spare: usize) -> Vec<Fold> {
    let mut order: Vec<usize> = (0..sizes.len()).collect();
    order.sort_by_key(|&i| (i + 1).abs_diff(origin));
    let mut folds = vec![Fold::Closed; sizes.len()];
    let mut left = spare;
    for i in order {
        let holds_selection = i + 1 == origin;
        if sizes[i] > left && !holds_selection {
            break;
        }
        left = left.saturating_sub(sizes[i]);
        folds[i] = Fold::Open;
    }
    folds
}

/// Where keystrokes go while connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Agent,
    Nav,
}

/// Identifies one request to connect, so a late reply to an abandoned
/// request can't replace the pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Ticket(u64);

/// What `⏎` says on an agent another window shows, and in the peek of one.
pub const MOVE_HERE: &str = "move here";
pub const LEAVE_PAUSED: &str = "leave paused";

/// Whether a session is also shown in windows that are neither this TUI's
/// nor another TUI's: a terminal tab, an editor, an SSH shell.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Company {
    #[default]
    Alone,
    Elsewhere(Windows),
}

/// The windows besides this TUI's showing a session: at least one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Windows {
    first: Place,
    rest: Vec<Place>,
}

impl Company {
    /// The company of a session whose windows are in `places`, one each.
    pub fn of(places: Vec<Place>) -> Self {
        let mut places = places.into_iter();
        match places.next() {
            Some(first) => Self::Elsewhere(Windows {
                first,
                rest: places.collect(),
            }),
            None => Self::Alone,
        }
    }

    pub fn windows(&self) -> Option<&Windows> {
        match self {
            Self::Alone => None,
            Self::Elsewhere(windows) => Some(windows),
        }
    }

    pub fn is_elsewhere(&self) -> bool {
        self.windows().is_some()
    }
}

impl Windows {
    /// Windows nothing is known of, for a banner with no look behind it.
    pub fn unknown() -> Self {
        Self {
            first: Place::Unknown,
            rest: Vec::new(),
        }
    }

    /// Where the windows are, in words: `in nvim`, `over SSH`, or `in 3
    /// windows` when they aren't all in one place.
    fn phrase(&self) -> String {
        if self.rest.iter().any(|place| *place != self.first) {
            return format!("in {} windows", self.rest.len() + 1);
        }
        match &self.first {
            Place::Nvim => "in nvim".into(),
            Place::Ssh => "over SSH".into(),
            Place::Tmux => "in tmux".into(),
            Place::Terminal(app) => format!("in {app}"),
            Place::Detached => "detached window".into(),
            Place::Unknown => "elsewhere".into(),
        }
    }
}

/// What [0] and the status bar say of an agent another window shows.
pub fn elsewhere_banner(windows: &Windows) -> String {
    format!("⇄ {} · ⏎ {MOVE_HERE}", windows.phrase())
}

/// What the corner says while the keys are in such an agent, and what the
/// peek says of one.
pub fn elsewhere_note(windows: &Windows) -> String {
    format!("⇄ {}", windows.phrase())
}

/// What a look is for, which says how soon its answer is wanted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// Keeping the cards and the pane current: nothing waits on it.
    Refresh,
    /// A pane or a choice waits on it, so it isn't queued behind a refresh.
    Decision,
}

/// A look for the windows besides this TUI's and other TUIs' showing any
/// session, answered with its ticket.
pub struct Look {
    pub own: Option<ClientId>,
    pub ticket: Ticket,
    pub need: Need,
}

/// The panel that had the keys when `⏎` or `i` was pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seat {
    Agents,
    Activity,
    Changes,
    Document,
}

/// What the user asked for from a connection that arrives later: after a
/// launch, or after a move here. The pane carries it, and `Model::arrival`
/// is the only way to turn it into what happens, so a request the user has
/// since moved away from downgrades to `Preview`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Landing {
    Preview,
    Enter { from: Seat },
    MoveHere { from: Seat },
}

/// What the check for other windows may leave pending. Moving here never
/// waits for a check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Checked {
    Preview,
    Enter { from: Seat },
}

impl From<Checked> for Landing {
    fn from(checked: Checked) -> Self {
        match checked {
            Checked::Preview => Self::Preview,
            Checked::Enter { from } => Self::Enter { from },
        }
    }
}

/// What `⏎` or `i` can ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entering {
    Enter,
    MoveHere,
}

impl Entering {
    pub fn from(self, seat: Seat) -> Landing {
        match self {
            Self::Enter => Landing::Enter { from: seat },
            Self::MoveHere => Landing::MoveHere { from: seat },
        }
    }
}

/// What a connection does on arriving. Only `Model::arrival` builds one, so
/// nothing else can start AGENT mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Arrival {
    landing: Landing,
}

impl Arrival {
    pub fn into_landing(self) -> Landing {
        self.landing
    }
}

/// Whether the last look for other windows worked, so a failure is said once
/// and not at every refresh.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CheckHealth {
    #[default]
    Working,
    Failing,
}

/// An in-progress mouse drag inside a terminal pane that doesn't report mouse
/// events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drag {
    Pressed(agent_term::CellPos),
    Selecting {
        anchor: agent_term::CellPos,
        focus: agent_term::CellPos,
    },
}

impl Drag {
    pub fn selection(self) -> Option<agent_term::Selection> {
        match self {
            Self::Pressed(_) => None,
            Self::Selecting { anchor, focus } => Some(agent_term::Selection::new(anchor, focus)),
        }
    }

    pub fn move_to(self, cell: agent_term::CellPos) -> Self {
        match self {
            Self::Pressed(anchor) if cell == anchor => Self::Pressed(anchor),
            Self::Pressed(anchor) | Self::Selecting { anchor, .. } => Self::Selecting {
                anchor,
                focus: cell,
            },
        }
    }
}

/// A client of a session, sized to the pane, that keys can go to.
pub struct Connection {
    pub name: SessionName,
    pub term: Terminal<Box<dyn Emulator>>,
    pub mode: Mode,
    pub opened: Instant,
    /// The client as other windows' lookups know it, so it is never counted
    /// as one of them.
    pub id: ClientId,
    pub drag: Option<Drag>,
}

/// The peek float. It shows whatever the pane is on, or a watcher of its
/// own for a session whose client the TUI mustn't be.
pub enum Peek {
    Pane,
    Watch(Watch),
}

pub struct Watch {
    pub name: SessionName,
    pub view: WatchView,
}

pub enum WatchView {
    /// Waiting for the size to start the watcher at.
    Watching(Ticket),
    Watched(Box<Watcher>),
}

/// A read-only view of a session another window shows: no client, so the
/// session isn't resized for it and no key reaches it.
pub struct Watcher {
    pub term: Terminal<Box<dyn Emulator>>,
    pub opened: Instant,
    /// The size the session host reported when it started, which a later look
    /// compares to follow the other window being resized.
    pub seen: TermSize,
    pub measure: Measure,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Measure {
    Idle,
    Asked(Ticket),
}

/// What the answer to a size request means to a watch.
pub enum Reply {
    Spawn(Observation),
    Failed(Cause),
    Ignore,
}

impl Watch {
    pub fn new(name: SessionName, ticket: Ticket) -> Self {
        Self {
            name,
            view: WatchView::Watching(ticket),
        }
    }

    /// The session the watch is waiting to (re)start for `ticket`.
    pub fn awaiting(&self, ticket: Ticket) -> Option<&SessionName> {
        let waiting = match &self.view {
            WatchView::Watching(t) => *t == ticket,
            WatchView::Watched(w) => w.measure == Measure::Asked(ticket),
        };
        waiting.then_some(&self.name)
    }

    /// Asks for the size again, unless a request is out.
    pub fn measure(&mut self, ticket: Ticket) -> Option<&SessionName> {
        match &mut self.view {
            WatchView::Watched(w) if w.measure == Measure::Idle => {
                w.measure = Measure::Asked(ticket);
                Some(&self.name)
            }
            WatchView::Watching(_) | WatchView::Watched(_) => None,
        }
    }

    pub fn reply(&mut self, ticket: Ticket, result: Result<Observation, Cause>) -> Reply {
        match (&mut self.view, result) {
            (WatchView::Watching(t), Ok(found)) if *t == ticket => Reply::Spawn(found),
            (WatchView::Watching(t), Err(why)) if *t == ticket => Reply::Failed(why),
            (WatchView::Watched(w), Ok(found))
                if w.measure == Measure::Asked(ticket) && w.seen != found.size =>
            {
                Reply::Spawn(found)
            }
            (WatchView::Watched(w), _) if w.measure == Measure::Asked(ticket) => {
                w.measure = Measure::Idle;
                Reply::Ignore
            }
            _ => Reply::Ignore,
        }
    }

    /// Shows `term`. A restart keeps the time the watch first opened.
    pub fn install(&mut self, term: Terminal<Box<dyn Emulator>>, seen: TermSize, now: Instant) {
        match &mut self.view {
            WatchView::Watching(_) => {
                self.view = WatchView::Watched(Box::new(Watcher {
                    term,
                    opened: now,
                    seen,
                    measure: Measure::Idle,
                }));
            }
            WatchView::Watched(w) => {
                w.term = term;
                w.seen = seen;
                w.measure = Measure::Idle;
            }
        }
    }

    pub fn watcher_mut(&mut self) -> Option<&mut Watcher> {
        match &mut self.view {
            WatchView::Watched(w) => Some(w),
            WatchView::Watching(_) => None,
        }
    }
}

/// The right-hand pane. Only a live connection takes keyboard input, so
/// AGENT mode can't exist without one.
pub enum Pane {
    Empty,
    /// Asking whether another window shows the session before attaching,
    /// attaching anyway when no answer comes by `until`.
    Checking {
        name: SessionName,
        then: Checked,
        until: Instant,
    },
    Connecting {
        name: SessionName,
        ticket: Ticket,
        landing: Landing,
    },
    Connected(Connection),
    /// Another window shows the session, so this TUI holds no client and
    /// doesn't resize it.
    Elsewhere {
        name: SessionName,
    },
}

impl Pane {
    /// The latest explicit action on `name` wins over what was asked of it
    /// before: a pending entry becomes a preview.
    pub fn downgrade_to_preview(&mut self, name: &SessionName) {
        match self {
            Self::Connecting {
                name: waiting,
                landing,
                ..
            } if waiting == name => *landing = Landing::Preview,
            Self::Checking {
                name: waiting,
                then,
                ..
            } if waiting == name => *then = Checked::Preview,
            _ => {}
        }
    }

    pub fn connection(&self) -> Option<&Connection> {
        match self {
            Self::Connected(c) => Some(c),
            _ => None,
        }
    }

    pub fn connection_mut(&mut self) -> Option<&mut Connection> {
        match self {
            Self::Connected(c) => Some(c),
            _ => None,
        }
    }

    pub fn set_nav(&mut self) {
        if let Some(c) = self.connection_mut() {
            c.mode = Mode::Nav;
        }
    }

    pub fn session(&self) -> Option<&SessionName> {
        match self {
            Self::Empty => None,
            Self::Checking { name, .. }
            | Self::Connecting { name, .. }
            | Self::Elsewhere { name } => Some(name),
            Self::Connected(c) => Some(&c.name),
        }
    }

    /// The session left alone because another window shows it.
    pub fn held_elsewhere(&self) -> Option<&SessionName> {
        match self {
            Self::Elsewhere { name } => Some(name),
            _ => None,
        }
    }

    /// The session the pane is still waiting to connect to for `ticket`.
    pub fn awaiting(&self, ticket: Ticket) -> Option<&SessionName> {
        match self {
            Self::Connecting {
                name,
                ticket: pending,
                ..
            } if *pending == ticket => Some(name),
            _ => None,
        }
    }
}

/// Where keys go. Overlays take them first, then an agent in AGENT mode.
pub enum Focus<'a> {
    Overlay(&'a Overlay),
    Agent(&'a Connection),
    Nav(Option<&'a Connection>),
}

/// What a row says about an agent: its session and, while that's live,
/// what its harness reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentStatus {
    NoSession,
    Exited,
    /// Live, with nothing to report: waiting for a prompt, seen, or a
    /// harness without hooks.
    Idle,
    /// Launched through `agent` and nothing reported yet.
    Starting {
        since: SystemTime,
    },
    /// Handed to a thread of its own and not answered yet.
    Busy(Underway),
    Working {
        doing: Doing,
        since: SystemTime,
        pulse: Pulse,
    },
    Asking {
        /// The oldest one open.
        question: String,
        /// How many others are open.
        more: usize,
        since: SystemTime,
    },
    Failed {
        failure: Failure,
        since: SystemTime,
    },
    /// Finished an activity the user hasn't looked at.
    Done {
        summary: Option<String>,
        since: SystemTime,
    },
    /// The user stopped the activity, and it is waiting for the next prompt.
    Interrupted {
        since: SystemTime,
    },
}

/// When an agent's git facts were asked for, how many events it had
/// reported then, and how many changes no hook reports had been suspected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inspection {
    pub events: Option<u64>,
    pub unreported: Unreported,
    pub at: Instant,
    pub stacking: Stacking,
}

/// What an agent's facts are asked for with. The bases facts were read
/// against can be others, so this is what tells whether to ask again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stacking {
    pub head: Option<BranchName>,
    /// Of each of its branches that is read against another than the default,
    /// since any may be checked out by the time git is read.
    pub bases: BTreeMap<BranchName, BranchBase>,
}

/// How many times an agent's checkout may have changed with no hook to say
/// so: the terminal came back from a program the TUI handed it to, or the
/// agent was selected, since a program outside the TUI may have changed it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Unreported(u64);

impl Unreported {
    pub fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

/// Why an activity failed, as far as the harness's reason says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    RateLimit,
    Overloaded,
    Billing,
    Other(String),
}

impl Failure {
    fn of(reason: &str) -> Self {
        let lower = reason.to_lowercase();
        if lower.contains("rate limit") {
            Self::RateLimit
        } else if lower.contains("overload") {
            Self::Overloaded
        } else if lower.contains("billing") {
            Self::Billing
        } else {
            Self::Other(reason.to_string())
        }
    }
}

/// What a tool acts on. A path keeps its end when cut, anything else its
/// start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Path(String),
    Text(String),
}

impl Target {
    fn of(target: &str) -> Self {
        if target.contains('/') && !target.contains(char::is_whitespace) {
            Self::Path(target.to_string())
        } else {
            Self::Text(target.to_string())
        }
    }
}

/// What a working agent is busy with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Doing {
    Thinking,
    Tool {
        name: String,
        target: Option<Target>,
    },
    /// Its activity ended and it waits on this many background subagents.
    Delegating(NonZeroUsize),
    /// Its activity ended and every subagent it waits on has gone quiet.
    Lost(NonZeroUsize),
    /// Its subagents finished and it's about to take their results.
    HandingBack,
}

/// Why an agent needs the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waiting {
    Asking,
    Failed,
    Done,
}

impl Waiting {
    pub fn glyph(self) -> &'static str {
        match self {
            Self::Asking => symbol(Symbol::Asking),
            Self::Failed => symbol(Symbol::Failed),
            Self::Done => symbol(Symbol::Done),
        }
    }
}

/// How many agents need the user, by kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Attention {
    pub asking: usize,
    pub failed: usize,
    pub done: usize,
}

impl Attention {
    /// The non-zero counts, most urgent first.
    pub fn parts(self) -> Vec<(Waiting, usize)> {
        [
            (Waiting::Asking, self.asking),
            (Waiting::Failed, self.failed),
            (Waiting::Done, self.done),
        ]
        .into_iter()
        .filter(|(_, n)| *n > 0)
        .collect()
    }

    /// The terminal title: counts first, so a narrow tab still shows them.
    pub fn title(self) -> String {
        let counts: Vec<String> = self
            .parts()
            .iter()
            .map(|(kind, n)| format!("{}{n}", kind.glyph()))
            .collect();
        match counts.as_slice() {
            [] => brand().title().into(),
            _ => format!("{} · {}", counts.join(" "), brand().title()),
        }
    }
}

/// Whether the terminal the TUI runs in has focus. Terminals that never
/// report it count as focused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalFocus {
    Focused,
    Unfocused,
}

/// Whether a working agent is still being heard from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pulse {
    Steady,
    /// Nothing heard for a while with no tool running: interrupted or stuck.
    Stale,
}

/// How urgently an agent needs the user, most urgent first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Urgency {
    Blocked,
    Unseen,
}

impl AgentStatus {
    /// Whether, and how urgently, it needs the user, and since when.
    pub fn urgency(&self) -> Option<(Urgency, SystemTime)> {
        match self {
            Self::Asking { since, .. } | Self::Failed { since, .. } => {
                Some((Urgency::Blocked, *since))
            }
            Self::Done { since, .. } => Some((Urgency::Unseen, *since)),
            Self::NoSession
            | Self::Exited
            | Self::Idle
            | Self::Starting { .. }
            | Self::Busy(_)
            | Self::Working { .. }
            | Self::Interrupted { .. } => None,
        }
    }
}

/// What this TUI can do with an entry, worked out in one place so the keys
/// and the hints agree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reach {
    /// The session this TUI runs in: nothing here can act on it.
    Own,
    /// A thread of its own has it. Nothing acts on a session about to be
    /// killed and started again.
    Busy(Underway),
    Other {
        enter: Enter,
        kill: Option<Running>,
        remove: Result<Box<Removable>, Unremovable>,
        restart: Result<Box<Startable>, Unrestartable>,
    },
}

/// What is being done to an agent that nothing else may be done to until it
/// is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Underway {
    Restarting,
    Moving,
}

impl Underway {
    pub fn says(self) -> &'static str {
        match self {
            Self::Restarting => "restarting",
            Self::Moving => "moving",
        }
    }

    /// What `r` says, which would start a restart over.
    pub fn refuses_restart(self) -> &'static str {
        match self {
            Self::Restarting => "already restarting",
            Self::Moving => "moving",
        }
    }
}

/// Why `r` has nothing to restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unrestartable {
    NoSession,
    Nowhere(Unstartable),
}

impl Reach {
    /// What ⏎ does, if it can act on the entry at all.
    pub fn enter(&self) -> Option<&Enter> {
        match self {
            Self::Other { enter, .. } => Some(enter),
            Self::Own | Self::Busy(_) => None,
        }
    }

    /// Whether `⏎` would attach to a live session.
    pub fn is_attach(&self) -> bool {
        matches!(
            self,
            Self::Other {
                enter: Enter::Attach,
                ..
            }
        )
    }
}

/// What ⏎ does to an entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Enter {
    Attach,
    /// Wait for the start already asked for.
    Await(Ticket),
    /// Start an exited agent again through `agent`, resuming its
    /// conversation.
    Restart(Startable),
    /// Let the session host replay a session we don't own the checkout of.
    Resurrect,
    Start(Startable),
    /// The session host can't take the agent's name.
    Refused(NameError),
}

impl Enter {
    /// What `⏎` says, or nothing when it can't do anything.
    pub fn verb(&self) -> Option<&'static str> {
        match self {
            Self::Attach | Self::Await(_) => Some("enter"),
            Self::Restart(_) | Self::Resurrect => Some("resurrect"),
            Self::Start(_) => Some("start"),
            Self::Refused(_) => None,
        }
    }
}

/// A filter and a selection within its matches. `offset` is view state:
/// the first visible row, kept stable while the selection moves.
#[derive(Debug, Default, Clone)]
pub struct Query {
    pub text: String,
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
        let current = self.index(len);
        self.index = current
            .saturating_add_signed(delta)
            .min(len.saturating_sub(1));
    }

    pub fn push(&mut self, c: char) {
        self.text.push(c);
        self.index = 0;
    }

    pub fn pop(&mut self) {
        self.text.pop();
        self.index = 0;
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
    MarkedKills(Bulk<Running>),
    MarkedRemovals(Box<Bulk<Proposal>>),
    MarkedRestarts(Box<Bulk<RestartAsk>>),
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
    pub fn add(&mut self, names: impl IntoIterator<Item = SessionName>) {
        self.pending.extend(names);
    }

    pub fn restarting(&self, name: &SessionName) -> bool {
        self.pending.contains(name)
    }

    /// Those that haven't answered.
    pub fn names(&self) -> Vec<SessionName> {
        self.pending.clone()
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

    pub fn is_done(&self) -> bool {
        self.pending.is_empty()
    }

    /// What to say while quitting waits for the restart in flight.
    pub fn finishing(&self, m: &Model) -> Option<String> {
        self.pending
            .first()
            .map(|name| format!("finishing restart of {}", m.called(name).ongoing()))
    }

    pub fn progress(&self, m: &Model) -> String {
        let total = self.pending.len() + self.finished.len();
        match self.pending.first() {
            Some(name) if total == 1 => format!("restarting {}", m.called(name).ongoing()),
            _ => format!("restarting {} of {total}…", self.finished.len() + 1),
        }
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
const KILL_ONLY: char = 'd';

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
    pub filter: String,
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

impl Errand {
    pub fn holds_work(&self) -> bool {
        match self {
            Self::Editing { text, .. } => !text.is_blank(),
            Self::Starting { .. } => true,
        }
    }
}

/// What the box for a [`Recipient`] holds.
pub enum Written<'a> {
    Editing(&'a Message),
    /// With the worker, so it can't be edited.
    Sending,
}

/// Which registered harnesses are currently installed on this machine.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum DetectedHarnesses {
    #[default]
    Pending,
    None,
    One(HarnessId),
    Many {
        first: HarnessId,
        rest: Vec<HarnessId>,
    },
}

impl DetectedHarnesses {
    pub fn from_installed(ids: Vec<HarnessId>) -> Self {
        let mut iter = ids.into_iter();
        match iter.next() {
            None => Self::None,
            Some(first) => {
                let rest: Vec<HarnessId> = iter.collect();
                if rest.is_empty() {
                    Self::One(first)
                } else {
                    Self::Many { first, rest }
                }
            }
        }
    }

    pub fn installed(&self) -> Vec<&HarnessId> {
        match self {
            Self::Pending | Self::None => Vec::new(),
            Self::One(id) => vec![id],
            Self::Many { first, rest } => std::iter::once(first).chain(rest).collect(),
        }
    }

    pub fn has_picker(&self) -> bool {
        matches!(self, Self::Many { .. })
    }

    pub fn contains(&self, id: &HarnessId) -> bool {
        self.installed().contains(&id)
    }

    pub fn first(&self) -> Option<&HarnessId> {
        match self {
            Self::Pending | Self::None => None,
            Self::One(id) | Self::Many { first: id, .. } => Some(id),
        }
    }
}

/// Whether the configured default harness is currently installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefaultHarness {
    Installed,
    Missing,
}

/// Filterable harness selection state, keeping `chosen` separate from typed
/// filter text so edits never silently keep a stale pick.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HarnessField {
    text: String,
    chosen: Option<HarnessId>,
}

impl HarnessField {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn chosen(&self) -> Option<&HarnessId> {
        self.chosen.as_ref()
    }

    pub fn choose(&mut self, id: HarnessId) {
        self.text.clear();
        self.chosen = Some(id);
    }

    pub fn edit(&mut self, f: impl FnOnce(&mut String)) {
        f(&mut self.text);
        self.chosen = None;
    }

    pub fn clear_filter(&mut self) {
        self.text.clear();
        self.chosen = None;
    }
}

/// Filtered harness rows and the highlighted row index, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessRows {
    pub rows: Vec<(HarnessId, String)>,
    pub at: Option<usize>,
}

impl HarnessRows {
    pub fn highlighted(&self) -> Option<&HarnessId> {
        self.at.and_then(|i| self.rows.get(i)).map(|(id, _)| id)
    }
}

/// Whether switching harnesses transfers the previous conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoffEstimate {
    Checking(Ticket),
    Available(agent_core::handoff::HandoffPreview),
    None,
}

/// Optional model override typed during the second step of switching harnesses.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelField {
    text: String,
}

impl ModelField {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn edit(&mut self, change: impl FnOnce(&mut String)) {
        change(&mut self.text);
    }

    pub fn clear(&mut self) {
        self.text.clear();
    }

    pub fn parsed(
        &self,
    ) -> Result<Option<agent_core::names::ModelName>, agent_core::names::InvalidModelName> {
        agent_core::names::ModelName::parse_optional(&self.text)
    }
}

/// Which step of switching harnesses the picker is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchStep {
    ChooseHarness,
    ChooseModel {
        target: HarnessId,
        model: ModelField,
    },
}

/// What the harness picker popup is choosing a harness for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum HarnessTarget {
    /// Setting the harness for the `New one-off` composer.
    #[default]
    NewNoRepo,
    /// Switching an existing agent (main checkout, worktree, or no-repo folder)
    /// to a different harness.
    SwitchAgent {
        at: Box<Startable>,
        /// The session it had when the picker opened.
        shown: Option<Box<agent_core::ports::SessionInfo>>,
        current: Option<HarnessId>,
        estimate: HandoffEstimate,
        mode: agent_core::handoff::SwitchMode,
        step: SwitchStep,
    },
}

/// State of the centered harness picker popup.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HarnessPicker {
    pub target: HarnessTarget,
    pub field: HarnessField,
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
    /// Choosing a harness for the one-off composer.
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangesList {
    Files,
    Nothing,
}

/// What a plan is being made for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Planning {
    Removal(SessionName),
    Restart(SessionName),
    Switch(SessionName),
    Restarts,
}

impl Planning {
    pub fn checking(&self) -> &'static str {
        match self {
            Self::Removal(_) => "checking what would be lost…",
            Self::Restart(_) | Self::Switch(_) | Self::Restarts => {
                "checking what would be interrupted…"
            }
        }
    }
}

/// Why the model wants an agent selected when it next appears.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Follow {
    /// The new row of the selected agent, which was moved.
    Moved { name: SessionName, ticket: Ticket },
    /// What a box started: select it once it shows, unless the user does
    /// something else once the box is closed.
    Started {
        /// `None` until an agent with no repo is made.
        name: Option<SessionName>,
        ticket: Ticket,
    },
    /// The selection from the last run, previewed like any selection. Only
    /// the first snapshot can honour it, and starting inside an agent's
    /// checkout overrides it.
    Restored(SessionName),
    /// A repo just listed from the picker: focus it once it shows. A
    /// refresh was already in flight, so it gets two snapshots to show in
    /// before the follow is dropped (the listing may be hidden by a name
    /// clash).
    Repo { root: RepoRoot, until: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusKind {
    Info,
    /// Stays past keypresses and expires after `WARNING_TTL`.
    Warning,
    Error,
}

pub struct Status {
    pub text: String,
    pub kind: StatusKind,
    pub at: Instant,
}

/// The time as one read of both clocks, so a message's wall-clock and
/// monotonic readings agree.
#[derive(Debug, Clone, Copy)]
pub struct Moment {
    wall: SystemTime,
    mono: Instant,
}

impl Moment {
    pub fn now() -> Self {
        Self {
            wall: SystemTime::now(),
            mono: Instant::now(),
        }
    }

    #[cfg(test)]
    pub fn after(self, later: Duration) -> Self {
        Self {
            wall: self.wall + later,
            mono: self.mono + later,
        }
    }

    pub fn wall(self) -> SystemTime {
        self.wall
    }

    pub fn mono(self) -> Instant {
        self.mono
    }
}

/// Screen regions from the last draw, for mouse hit-testing, pty sizing
/// and how many repos Overview can keep open.
#[derive(Default)]
pub struct Areas {
    pub terminal: Rect,
    /// The rows above the status bar that a long status covers.
    pub status: Rect,
    /// Inside the sidebar's border, empty while it's hidden.
    pub sidebar: Rect,
    pub rows: Vec<(u16, Cursor)>,
    /// [2]'s and [3]'s panels as drawn, and the screen row of each of their
    /// list rows with its index, so a click lands on what it points at.
    pub agent_panel: Rect,
    pub agent_rows: Vec<(u16, ActivityHit)>,
    /// The line of [2] drawn at its top, when it was drawn.
    pub agent_first: Option<FirstLine>,
    pub changes_panel: Rect,
    pub change_rows: Vec<(u16, usize)>,
    /// Rows inside the panel the keys go to, as last drawn, so a half-page
    /// move knows how far that is.
    pub page: usize,
    /// How [0]'s document was laid out, while it shows one.
    pub main: Option<MainLayout>,
}

/// How [0]'s document was laid out the last time it was drawn: what the keys
/// that move over it need to know without drawing.
#[derive(Debug, Default)]
pub struct MainLayout {
    /// Rows in the document, and how many show under the rows that stay put.
    pub total: usize,
    pub height: usize,
    /// A log, which follows its end.
    pub tails: bool,
    /// A log's entries and their rows, and the log they belong to.
    pub entries: Vec<crate::log::EntryRows>,
    pub nav: Option<LogKey>,
    /// The document, if it is a diff whose lines the cursor moves over.
    pub diff: Option<crate::document::Slot>,
}

impl MainLayout {
    /// The first row on screen once `docs` has been placed in this layout.
    pub fn top(&self, docs: &Documents) -> usize {
        docs.placed(self.total, self.height, self.tails).top
    }

    /// The entry on screen's first row, or the last one.
    pub fn entry_at(&self, top: usize) -> Option<crate::log::EntryKey> {
        self.entries
            .iter()
            .find(|e| e.start + e.len > top)
            .or_else(|| self.entries.last())
            .map(|e| e.key.clone())
    }

    /// The entry a cursor that is just getting the keys starts on: the one it
    /// is already on if that shows, else the last showing while the log
    /// follows its end and the first showing otherwise.
    pub fn entry_to_start_on(
        &self,
        docs: &Documents,
        on: Option<&crate::log::EntryKey>,
    ) -> Option<crate::log::EntryKey> {
        let placed = docs.placed(self.total, self.height, self.tails);
        let shows = |e: &&crate::log::EntryRows| {
            e.start < placed.top + self.height && e.start + e.len > placed.top
        };
        if let Some(key) =
            on.filter(|key| self.entries.iter().filter(shows).any(|e| &e.key == *key))
        {
            return Some(key.clone());
        }
        let mut showing = self.entries.iter().filter(shows);
        let pick = if placed.following() {
            showing.next_back()
        } else {
            showing.next()
        };
        pick.map(|e| e.key.clone())
            .or_else(|| self.entry_at(placed.top))
    }

    /// Scrolls `docs` so the log's entry `key` shows.
    pub fn reveal_entry(&self, docs: &mut Documents, key: &crate::log::EntryKey) {
        let Some(rows) = self.entries.iter().find(|e| &e.key == key) else {
            return;
        };
        docs.reveal(rows.start, rows.start + rows.len, self.height);
    }
}

/// What a draw leaves for the model to keep: layout facts and the rows it
/// built, never decisions. [`crate::update::drawn`] applies it, so the draw
/// itself only reads the model.
#[derive(Default)]
pub struct Drawn {
    pub areas: Areas,
    /// Whether [3] fits, when the sidebar was laid out.
    pub work_room: Option<WorkRoom>,
    /// Where the list scrolled to, when it was laid out.
    pub scroll: Option<ListScroll>,
    /// The first row an overlay's list showed, kept so the list stays
    /// stable while the selection moves.
    pub overlay_offset: Option<usize>,
    /// The document's rows, when they were built for this frame.
    pub rows: Option<crate::document::Laid>,
    /// Inline harness icon placements for this frame.
    pub icons: Vec<crate::icons::IconPlacement>,
}

/// Where the sidebar list was scrolled to, and where the selection sat on
/// screen, as last drawn.
#[derive(Debug, Default)]
pub struct ListScroll {
    pub offset: usize,
    /// The selection and its line on screen.
    pub anchor: Option<(Cursor, usize)>,
}

/// The sidebar list at its tallest for the current agents and view: every
/// card one line, every repo open, and every place an agent could be listed
/// counted, so agents changing state never change it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Extent {
    pub rows: usize,
    /// The cards whose agent has a session, which may take a second line.
    pub live: usize,
}

/// Which agents [1]'s repo and agents tabs list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Visibility {
    /// Those with a live session or no repo, and the selected one.
    #[default]
    Active,
    All,
}

impl Visibility {
    /// Whether `entry` is listed on its own account.
    pub fn lists(self, entry: &Entry) -> bool {
        match self {
            Self::All => true,
            Self::Active => {
                matches!(entry.kind(), EntryKind::NoRepo { .. })
                    || matches!(entry.state(), EntryState::Live)
            }
        }
    }

    pub fn toggled(self) -> Self {
        match self {
            Self::Active => Self::All,
            Self::All => Self::Active,
        }
    }
}

/// The entry selecting `repo` lands on: its first listed one, else its main
/// checkout.
fn lead(visibility: Visibility, repo: &Repo) -> &Entry {
    repo.entries()
        .iter()
        .find(|e| visibility.lists(e))
        .unwrap_or_else(|| repo.first())
}

/// What [0] opened from the branch view: a commit's diff, or the diff of an
/// uncommitted file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Opened {
    Commit(Commit),
    File { path: PathBuf, state: FileState },
}

/// Why the activity view couldn't take [0] where an entry points.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Missing {
    /// The subagent isn't one its agent lists any more.
    Subagent,
    /// Neither tab of [3] lists the file.
    File(PathBuf),
    /// [3] isn't shown at this height.
    Room,
}

impl std::fmt::Display for Missing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Subagent => f.write_str("that subagent isn't listed any more"),
            Self::File(path) => write!(f, "{} has no diff in [3]", path.display()),
            Self::Room => f.write_str("no room for [3] at this height"),
        }
    }
}

/// What the activity in [0] has that takes more than a lookup to work out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityFiles {
    pub agent: SessionName,
    pub touched: Vec<TouchedFile>,
    /// Whether the activity lists them as rows or leaves the status row to
    /// count them.
    pub shown: Shown,
    pub jump: Option<crate::log::Jump>,
}

/// What `s` answers and the agent it goes to: the entry under a log's cursor,
/// or what is wrong with the selected branch.
#[derive(Debug, Clone)]
pub struct ReplyTo {
    pub to: SessionName,
    pub content: Content,
}

/// How an activity says the files it touched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shown {
    /// The activity is going, so its status row only counts them.
    Counted,
    Listed,
}

impl ActivityFiles {
    /// The files the activity lists as rows.
    pub fn listed(&self) -> &[TouchedFile] {
        match self.shown {
            Shown::Listed => &self.touched,
            Shown::Counted => &[],
        }
    }
}

/// A subagent by its agent and its id.
pub type SubagentKey = (SessionName, AgentId);

/// What an agent that waits on the user is asking about, as far as its
/// activity can place the question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asking {
    /// A call that puts questions to the user.
    Choice {
        call: ToolId,
        questions: Vec<agent_core::ports::Question>,
    },
    /// Leave to run `call`.
    Permission { call: ToolId },
    /// One of its subagents asks.
    Subagent(AgentId),
}

/// A log [0] reads and the cursor moves over: a subagent's, or the current
/// activity of an agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogKey {
    Subagent(SubagentKey),
    Activity(SessionName),
}

impl LogKey {
    pub fn session(&self) -> &SessionName {
        match self {
            Self::Subagent((name, _)) | Self::Activity(name) => name,
        }
    }
}

pub enum Load {
    Pending,
    Ready {
        snapshot: Snapshot,
        selection: Option<Selection>,
    },
}

/// Whether the snapshot contains agents using more than one harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessMix {
    Uniform,
    Mixed,
}

pub struct Model {
    pub load: Load,
    pub view: View,
    pub pane: Pane,
    pub overlay: Overlay,
    /// Most recently used first. No duplicates.
    mru: Vec<SessionName>,
    pub status: Option<Status>,
    pub preview_at: Option<Instant>,
    pub areas: Areas,
    pub start_dir: PathBuf,
    pub own_session: Option<SessionName>,
    pub harness: HarnessId,
    /// Registered harnesses (used to label existing agents and detect a mix).
    pub harnesses: Vec<(HarnessId, String)>,
    /// Fixed 3-character fallback tags per harness.
    pub harness_tags: HashMap<HarnessId, agent_core::ports::HarnessTag>,
    /// Harnesses that have inline graphics icons available on this terminal.
    pub harness_icons: HashSet<HarnessId>,
    /// Advisory detection result used by pickers.
    pub detected_harnesses: DetectedHarnesses,
    pub harnesses_ticket: Option<Ticket>,
    pub default_harness_ticket: Option<Ticket>,
    pub last_warnings: Vec<String>,
    pub scroll: ListScroll,
    pub panel: Panel,
    /// Whether the column had room for [3] when last drawn, so `3` can
    /// say why it did nothing.
    pub work_room: WorkRoom,
    /// An agent to select once a refresh shows it.
    pub follow: Option<Follow>,
    pub errand: Errand,
    /// Agents the form is launching, by the launch's ticket. A new
    /// worktree shows up before its session has started, and a second
    /// start from `⏎` would race the first and skip its prompt.
    pub launching: Vec<(Ticket, SessionName)>,
    /// The restarts in flight, if any.
    pub restarts: Option<Batch>,
    pub removals: Option<Removals>,
    pub moves: Moves,
    /// What was selected before a tab that doesn't list it was cycled
    /// to, restored by the next tab that does unless you moved meanwhile.
    displaced: Option<Cursor>,
    next_ticket: u64,
    /// The newest look for other windows, the only one whose answer counts.
    latest_look: Option<Ticket>,
    latest_scrollback: Option<Ticket>,
    pub check_health: CheckHealth,
    pub actions: Actions,
    pub keys: Sendable,
    pub palette: Palette,
    pub name_limit: NameLimit,
    /// `$HOME`, read once at startup to abbreviate paths.
    pub home: Option<PathBuf>,
    pub config_path: PathBuf,
    /// The repos of each entry of `[repos] dirs`, for the pickers to offer
    /// beyond the snapshot, once those were read.
    pub catalogued: Option<Vec<Searched>>,
    /// What couldn't be read under `[repos] dirs`, as last reported.
    pub catalogue_warnings: Vec<String>,
    /// How many snapshots have loaded, to give a follow a deadline.
    pub snapshots: u64,
    /// What each agent's harness last reported, once the first report of
    /// them has arrived.
    pub activities: Option<HashMap<SessionName, Activity>>,
    /// The time this message or tick arrived: wall for rows, counts and
    /// titles, monotonic for debounces and timeouts, so everything one
    /// message decides agrees. Set by whatever delivers the message.
    pub clock: Moment,
    /// The terminal's size, which the layout is a function of.
    pub size: Rect,
    /// How [3] lists the changed files, for the whole session.
    pub changes_view: ChangesView,
    pub changes_tab: ChangesTab,
    pub changes_drill: Option<ChangesDrill>,
    pub activity_tab: ActivityTab,
    /// What is known about each agent, dropped when it leaves the snapshot.
    pub agents: HashMap<SessionName, Tracked>,
    /// The finished activity last marked seen, so it's marked once.
    pub acknowledged: Option<(SessionName, u64)>,
    pub last_bell: Option<Instant>,
    /// A bell held back by the rate limit, to ring when it allows.
    pub bell_due: Option<Instant>,
    /// When to look for other windows again, set by an action that may have
    /// opened one.
    pub elsewhere_due: Option<Instant>,
    pub terminal: TerminalFocus,
    /// Which checkouts [1] lists.
    pub visibility: Visibility,
    /// The groups the user closed in the agents tab, listed or not.
    pub closed: HashSet<Group>,
    facts_reads: FactsEpoch,
    /// [0]'s diff: the cursor over its lines.
    pub diff_view: crate::review::DiffView,
    /// What the branch view opened in [0], until `Esc` goes back to it.
    pub opened: Option<Opened>,
    /// What the activity in [0] has that takes more than a lookup, as of the
    /// last message.
    pub activity_files: Option<ActivityFiles>,
    pub reply: Option<ReplyTo>,
    /// The agent whose terminal the peek float shows.
    pub peek: Option<Peek>,
    /// What the main view [0] reads when it isn't the terminal.
    pub docs: Documents,
    pub screen: Screen,
    pub broadcast: Broadcast,
    /// Each repo's open pull requests when forge integration is enabled.
    pub pulls: crate::switcher::ForgeIndex,
    pub pull_checks: HashMap<PullRequest, ChecksLoad>,
    pub repo_refs: HashMap<RepoRoot, RefsLoad>,
}

/// Lazy loading state for a pull request's individual CI checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChecksLoad {
    Asking {
        ticket: Ticket,
        last: Option<PullChecks>,
        /// Why the ask before failed, until this one is answered.
        why: Option<String>,
    },
    Read {
        at: Instant,
        checks: PullChecks,
    },
    Failed {
        at: Instant,
        last: Option<PullChecks>,
        why: String,
    },
}

impl ChecksLoad {
    /// What was read last, also while it is asked for again or when that
    /// failed.
    pub fn read(&self) -> Option<&PullChecks> {
        match self {
            Self::Asking { last, .. } | Self::Failed { last, .. } => last.as_ref(),
            Self::Read { checks, .. } => Some(checks),
        }
    }

    pub fn why(&self) -> Option<&String> {
        match self {
            Self::Asking { why, .. } => why.as_ref(),
            Self::Failed { why, .. } => Some(why),
            Self::Read { .. } => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoRefs {
    pub trunk: Trunk,
    pub branches: Branches,
}

/// Where a range's head and base and the trunk were, which is all that
/// decides what reading it gives. None for a commit's.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tips([Option<CommitSha>; 3]);

impl RepoRefs {
    fn tips(&self, range: &BranchRange) -> Tips {
        let local = |name: &BranchName| {
            let found = self.branches.local.iter().find(|b| b.name() == name);
            found.map(|b| b.tip().clone())
        };
        let on_origin = |name: &BranchName| {
            let found = self.branches.on_origin.iter().find(|b| b.name() == name);
            found.map(|b| b.tip().clone())
        };
        let base = match range.base.at() {
            BaseRef::Local(name) => local(name),
            BaseRef::OnOrigin(name) => on_origin(name),
        };
        let trunk = match &self.trunk {
            Trunk::OnOrigin(default) => Some(default.tip().clone()),
            Trunk::Assumed => None,
        };
        Tips([local(&range.head), base, trunk])
    }
}

/// A repo's refs, from when they are first asked for. What was read stays
/// while they are asked for again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefsLoad {
    /// How many snapshots had loaded when they were last asked for.
    asked_at: u64,
    read: RefsRead,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RefsRead {
    Never(RefsAsk),
    Read {
        refs: Arc<RepoRefs>,
        again: Option<RefsAsk>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RefsAsk {
    /// `after` is why the ask before this one failed, if it did.
    Asking {
        after: Option<Cause>,
    },
    Failed(Cause),
}

/// What an answer about a repo's refs says that wasn't known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefsNews {
    Changed,
    Failed(Cause),
}

impl RefsLoad {
    pub fn asked(snapshots: u64) -> Self {
        Self {
            asked_at: snapshots,
            read: RefsRead::Never(RefsAsk::Asking { after: None }),
        }
    }

    /// Whether to ask again now that `snapshots` have loaded: once for each
    /// newer one, and not while an ask is unanswered.
    #[must_use]
    pub fn ask_again(&mut self, snapshots: u64) -> bool {
        let asking = matches!(self.ask(), Some(RefsAsk::Asking { .. }));
        if asking || snapshots <= self.asked_at {
            return false;
        }
        let after = self.trouble().cloned();
        self.asked_at = snapshots;
        self.set_ask(RefsAsk::Asking { after });
        true
    }

    pub fn answered(&mut self, result: Result<RepoRefs, Cause>) -> Option<RefsNews> {
        match result {
            Ok(refs) => {
                let known = self.refs().filter(|known| ***known == refs).cloned();
                let news = known.is_none().then_some(RefsNews::Changed);
                let refs = known.unwrap_or_else(|| Arc::new(refs));
                self.read = RefsRead::Read { refs, again: None };
                news
            }
            Err(why) => {
                let known = self.trouble() == Some(&why);
                self.set_ask(RefsAsk::Failed(why.clone()));
                (!known).then_some(RefsNews::Failed(why))
            }
        }
    }

    pub fn refs(&self) -> Option<&Arc<RepoRefs>> {
        match &self.read {
            RefsRead::Never(_) => None,
            RefsRead::Read { refs, .. } => Some(refs),
        }
    }

    /// Why they couldn't be read, until they are.
    pub fn trouble(&self) -> Option<&Cause> {
        match self.ask()? {
            RefsAsk::Asking { after } => after.as_ref(),
            RefsAsk::Failed(why) => Some(why),
        }
    }

    fn ask(&self) -> Option<&RefsAsk> {
        match &self.read {
            RefsRead::Never(ask) => Some(ask),
            RefsRead::Read { again, .. } => again.as_ref(),
        }
    }

    fn set_ask(&mut self, ask: RefsAsk) {
        match &mut self.read {
            RefsRead::Never(last) => *last = ask,
            RefsRead::Read { again, .. } => *again = Some(ask),
        }
    }
}

/// What the selected row of `[3] Branches` shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchView {
    /// What is checked out.
    Head,
    /// Another branch.
    Range(RangeBranchKey),
    /// Another branch, with nothing to compare it with.
    Unbased(BranchName, Unbased),
    /// One that a branch of the agent's is on and that isn't its own.
    Missing(MissingBranch),
    /// The row the finished branches are folded into.
    Finished,
}

impl Model {
    pub fn new(
        start_dir: PathBuf,
        own_session: Option<SessionName>,
        harness: HarnessId,
        harness_label: String,
        name_limit: NameLimit,
        home: Option<PathBuf>,
        clock: Moment,
    ) -> Self {
        Self {
            name_limit,
            home,
            load: Load::Pending,
            view: View::Overview,
            pane: Pane::Empty,
            overlay: Overlay::None,
            mru: Vec::new(),
            status: None,
            preview_at: None,
            areas: Areas::default(),
            start_dir,
            own_session,
            harnesses: vec![(harness.clone(), harness_label)],
            harness_tags: HashMap::new(),
            harness_icons: HashSet::new(),
            detected_harnesses: DetectedHarnesses::Pending,
            harnesses_ticket: None,
            default_harness_ticket: None,
            harness,
            last_warnings: Vec::new(),
            scroll: ListScroll::default(),
            panel: Panel::Agents,
            work_room: WorkRoom::Fits,
            follow: None,
            errand: Errand::default(),
            launching: Vec::new(),
            restarts: None,
            removals: None,
            moves: Moves::default(),
            displaced: None,
            next_ticket: 0,
            latest_look: None,
            latest_scrollback: None,
            check_health: CheckHealth::Working,
            actions: Actions::default(),
            keys: Sendable::default(),
            palette: Palette::DEFAULT,
            config_path: PathBuf::new(),
            catalogued: None,
            catalogue_warnings: Vec::new(),
            snapshots: 0,
            activities: None,
            clock,
            size: Rect::default(),
            agents: HashMap::new(),
            changes_view: ChangesView::default(),
            changes_tab: ChangesTab::default(),
            changes_drill: None,
            activity_tab: ActivityTab::default(),
            acknowledged: None,
            last_bell: None,
            bell_due: None,
            elsewhere_due: None,
            terminal: TerminalFocus::Focused,
            visibility: Visibility::Active,
            closed: HashSet::new(),
            facts_reads: FactsEpoch::ORIGIN,
            diff_view: crate::review::DiffView::default(),
            opened: None,
            activity_files: None,
            reply: None,
            peek: None,
            docs: Documents::default(),
            screen: Screen::Split,
            broadcast: Broadcast::Idle,
            pulls: crate::switcher::ForgeIndex::default(),
            pull_checks: HashMap::new(),
            repo_refs: HashMap::new(),
        }
    }

    pub fn repo_refs(&self, root: &RepoRoot) -> Option<&RepoRefs> {
        self.repo_refs.get(root)?.refs().map(Arc::as_ref)
    }

    pub fn tips(&self, root: &RepoRoot, range: &DiffRange) -> Tips {
        match range {
            DiffRange::Branch(range) => {
                self.repo_refs(root).map_or_default(|refs| refs.tips(range))
            }
            DiffRange::Commit(_) => Tips::default(),
        }
    }

    /// The rows of [3] Branches as they were last drawn.
    pub fn branch_list(&self, entry: &Entry) -> BranchList {
        let room = match self.areas.changes_panel.height {
            0 => Room::Any,
            height => Room::Rows(usize::from(height).saturating_sub(2)),
        };
        self.branch_list_in(entry, room)
    }

    pub fn branch_list_in(&self, entry: &Entry, room: Room) -> BranchList {
        self.tracked(entry.name())
            .and_then(|t| Some((t, &t.branches.as_ref()?.tree)))
            .map_or_else(BranchList::default, |(t, tree)| {
                tree.list(&t.branch_folds, t.branch_spot.as_ref(), room)
            })
    }

    /// As it was when the model last settled. None until the repo's refs
    /// are read.
    pub fn branch_tree(&self, entry: &Entry) -> Option<&BranchTree> {
        Some(&self.tracked(entry.name())?.branches.as_ref()?.tree)
    }

    pub fn stacking(&self, entry: &Entry) -> Stacking {
        let known = self.tracked(entry.name()).and_then(|t| t.branches.as_ref());
        Stacking {
            head: entry.head().and_then(|head| head.branch()).cloned(),
            bases: known.map_or_default(|known| {
                let default = match &known.from.refs.trunk {
                    Trunk::OnOrigin(default) => Some(default.into()),
                    Trunk::Assumed => None,
                };
                let mut bases = known.tree.bases();
                bases.retain(|_, base| Some(&*base) != default.as_ref());
                bases
            }),
        }
    }

    /// Builds the tree of each agent whose repo's refs or pull requests, or
    /// whose own branches, changed since it was.
    pub(crate) fn refresh_branches(&mut self) {
        let mut changed = Vec::new();
        for (repo, entry) in self.snapshot().iter().flat_map(|s| s.entries()) {
            let cached = self.tracked(entry.name()).and_then(|t| t.branches.as_ref());
            let Some(from) = self.branches_from(repo, entry) else {
                if cached.is_some() {
                    changed.push((entry.name().clone(), None));
                }
                continue;
            };
            if cached.is_some_and(|c| c.from == from) {
                continue;
            }
            let others = repo.entries().iter().filter(|e| e.name() != entry.name());
            let other_heads = others.filter_map(|e| e.head()?.branch().cloned()).collect();
            let tree = BranchTree::build(
                from.head.as_ref(),
                &from.created,
                &from.refs,
                &other_heads,
                &from.pulls,
            );
            changed.push((entry.name().clone(), Some(CachedBranches { from, tree })));
        }
        for (name, branches) in changed {
            self.track(&name).branches = branches;
        }
    }

    fn branches_from(&self, repo: &Repo, entry: &Entry) -> Option<BranchesFrom> {
        let root = repo.key().root()?;
        let compared = || self.facts(entry.name())?.ok()?.compared.branch();
        let head = entry.head().and_then(agent_core::model::Head::branch);
        let tracked = self.tracked(entry.name());
        Some(BranchesFrom {
            snapshots: self.snapshots,
            head: head.or_else(compared).cloned(),
            created: tracked.map_or_else(Vec::new, |t| t.created_branches.clone()),
            refs: self.repo_refs.get(root)?.refs()?.clone(),
            pulls: self.pulls.all_for_repo(root),
        })
    }

    pub fn branch_view(&self, entry: &Entry) -> BranchView {
        self.repo_root(entry)
            .zip(self.branch_list(entry).selected())
            .map_or(BranchView::Head, |(root, row)| {
                self.view_of(entry, root, row)
            })
    }

    /// The branch the cursor of [3] Branches is on, and the tree it is in.
    fn pointed_branch(&self, entry: &Entry) -> Option<(&BranchTree, BranchName)> {
        let name = self.branch_list(entry).selected()?.name()?.clone();
        Some((self.branch_tree(entry)?, name))
    }

    /// The whole stack, while [0] and `⏎` are about that and not the
    /// selected branch.
    fn shown_stack(&self, entry: &Entry) -> Option<StackKey> {
        let Shows::WholeStack { through } = &self.tracked(entry.name())?.branch_shows else {
            return None;
        };
        let (tree, name) = self.pointed_branch(entry)?;
        let stack = tree
            .same_stack(through, &name)
            .then(|| tree.whole_stack(&name))?;
        Some(StackKey {
            agent: entry.name().clone(),
            repo: self.repo_root(entry)?.clone(),
            stack: stack.ok()?,
        })
    }

    /// What `S` has [0] and `⏎` go to, or why nothing.
    pub fn other_shows(&self) -> Result<Shows, NoStack> {
        let entry = self.selected_entry().ok_or(NoStack::Single)?;
        if self.shown_stack(entry).is_some() {
            return Ok(Shows::Branch);
        }
        let (tree, through) = self.pointed_branch(entry).ok_or(NoStack::Single)?;
        tree.whole_stack(&through)?;
        Ok(Shows::WholeStack { through })
    }

    /// The forge's page for the stack the selected branch is in, while [0]
    /// shows the whole stack.
    pub fn stack_link(&self) -> Option<&WebLink> {
        let Hover::WholeStack(_) = self.hover()? else {
            return None;
        };
        self.selected_branch_pr()?.stack.as_ref()
    }

    fn follow_stack(&mut self) {
        let Some(entry) = self.selected_entry() else {
            return;
        };
        let name = entry.name().clone();
        let Some(Shows::WholeStack { through }) = self.tracked(&name).map(|t| &t.branch_shows)
        else {
            return;
        };
        let pointed = self.pointed_branch(entry);
        let within = pointed.filter(|(tree, branch)| tree.same_stack(through, branch));
        let shows = within.map_or(Shows::Branch, |(_, through)| Shows::WholeStack { through });
        self.track(&name).branch_shows = shows;
    }

    fn repo_root(&self, entry: &Entry) -> Option<&RepoRoot> {
        self.snapshot()?.entry(entry.name())?.0.key().root()
    }

    fn view_of(&self, entry: &Entry, root: &RepoRoot, row: &BranchRow) -> BranchView {
        let b = match row {
            BranchRow::Trunk(b)
            | BranchRow::Branch(b, _)
            | BranchRow::Stack {
                lowest: Rung::Owned(b),
                ..
            } => b,
            BranchRow::Missing(missing, _)
            | BranchRow::Stack {
                lowest: Rung::Missing(missing),
                ..
            } => return BranchView::Missing(missing.clone()),
            BranchRow::Finished { .. } => return BranchView::Finished,
        };
        if b.is_head {
            return BranchView::Head;
        }
        match b.standing.base() {
            Ok(base) => {
                let range = BranchRange {
                    base: base.clone(),
                    head: b.name.clone(),
                };
                BranchView::Range(RangeBranchKey {
                    agent: entry.name().clone(),
                    repo: root.clone(),
                    tips: self.tips(root, &DiffRange::Branch(range.clone())),
                    range,
                })
            }
            Err(why) => BranchView::Unbased(b.name.clone(), why.clone()),
        }
    }

    pub fn selected_branch_row(&self) -> Option<BranchRow> {
        self.branch_list(self.selected_entry()?).selected().cloned()
    }

    /// What `-` and `=` act on under the cursor, and whether it is folded.
    /// None where there is nothing to fold.
    pub fn branch_fold(&self) -> Option<(Foldable, Fold)> {
        let row = self.selected_branch_row()?;
        let fold = match &row {
            BranchRow::Finished { fold, .. } => *fold,
            BranchRow::Stack { .. } => Fold::Closed,
            BranchRow::Trunk(_) | BranchRow::Branch(..) | BranchRow::Missing(..) => Fold::Open,
        };
        let tree = self.branch_tree(self.selected_entry()?)?;
        Some((tree.foldable(&row.spot())?, fold))
    }

    /// Folding leaves the cursor on the row they fold into.
    pub fn fold_branches(&mut self, what: Foldable, to: Fold) {
        let Some(name) = self.selected_entry().map(|e| e.name().clone()) else {
            return;
        };
        let tracked = self.track(&name);
        let folded = match what {
            Foldable::Stack(lowest) => {
                match to {
                    Fold::Closed => tracked.branch_folds.stacks.insert(lowest.clone()),
                    Fold::Open => tracked.branch_folds.stacks.remove(&lowest),
                };
                BranchSpot::Branch(lowest)
            }
            Foldable::Finished => {
                tracked.branch_folds.finished = to;
                BranchSpot::Finished
            }
        };
        if to == Fold::Closed {
            tracked.branch_spot = Some(folded);
        }
        self.sync_branch_row();
    }

    pub fn selected_branch_pr(&self) -> Option<&agent_core::ports::BranchPullRequest> {
        let (repo, _) = self.selected().and_then(|(r, e)| Some((r, e?)))?;
        let root = repo.key().root()?;
        let row = self.selected_branch_row()?;
        self.pulls.for_branch(root, row.name()?)
    }

    pub fn branch_is_head(&self) -> bool {
        self.selected_branch_row()
            .is_some_and(|row| row.branch().is_some_and(|b| b.is_head))
    }

    /// True when `[3]` is showing a file tree (`Files` tab or drilled into a
    /// branch/stack/commit).
    pub fn changes_lists_files(&self) -> bool {
        self.changes_drill.is_some() || self.changes_tab == ChangesTab::Files
    }

    pub fn changes_tab(&self) -> ChangesTab {
        self.changes_tab
    }

    pub fn changes_drill(&self) -> Option<&ChangesDrill> {
        self.changes_drill.as_ref()
    }

    /// True when `[3]`'s file list is on the checked-out HEAD (uncommitted
    /// files, opened uncommitted file from `[0]`, or drilled into the HEAD branch).
    pub fn changes_on_head(&self) -> bool {
        if matches!(self.opened, Some(Opened::File { .. })) {
            return true;
        }
        match &self.changes_drill {
            None => self.changes_tab == ChangesTab::Files,
            Some(ChangesDrill::Head { .. }) => true,
            Some(ChangesDrill::Range { .. } | ChangesDrill::Commit { .. }) => false,
        }
    }

    fn tree_source(&self) -> TreeSource {
        match &self.changes_drill {
            None => TreeSource::Uncommitted,
            Some(drill) => drill
                .diff_range()
                .map_or(TreeSource::HeadBranch, |(_, range)| {
                    TreeSource::Range(range)
                }),
        }
    }

    pub fn harness_mix(&self) -> HarnessMix {
        let Some(snapshot) = self.snapshot() else {
            return HarnessMix::Uniform;
        };
        let mut first: Option<&HarnessId> = None;
        for (_, entry) in snapshot.entries() {
            let Some(id) = entry.harness() else {
                continue;
            };
            match first {
                None => first = Some(id),
                Some(seen) if seen != id => return HarnessMix::Mixed,
                Some(_) => {}
            }
        }
        HarnessMix::Uniform
    }

    pub fn harness_label(&self) -> &str {
        self.harness_label_of(&self.harness)
    }

    pub fn harness_label_of<'a>(&'a self, id: &'a HarnessId) -> &'a str {
        self.harnesses
            .iter()
            .find(|(h, _)| h == id)
            .map_or_else(|| id.as_str(), |(_, label)| label.as_str())
    }

    pub fn harness_tag(&self, id: &HarnessId) -> agent_core::ports::HarnessTag {
        self.harness_tags
            .get(id)
            .copied()
            .unwrap_or_else(|| agent_core::ports::HarnessTag::from_id(id))
    }

    pub fn has_icon(&self, id: &HarnessId) -> bool {
        self.harness_icons.contains(id)
    }

    pub fn uses_harness_icons(&self) -> bool {
        !self.harness_icons.is_empty()
    }

    pub fn default_harness_status(&self) -> DefaultHarness {
        match &self.detected_harnesses {
            DetectedHarnesses::Pending => DefaultHarness::Installed,
            DetectedHarnesses::None => DefaultHarness::Missing,
            DetectedHarnesses::One(_) | DetectedHarnesses::Many { .. } => {
                if self.detected_harnesses.contains(&self.harness) {
                    DefaultHarness::Installed
                } else {
                    DefaultHarness::Missing
                }
            }
        }
    }

    /// Harnesses shown in pickers: detected installed ones once known, else
    /// all registered harnesses while detection is pending.
    pub fn selectable_harnesses(&self) -> Vec<(HarnessId, String)> {
        match &self.detected_harnesses {
            DetectedHarnesses::Pending => self.harnesses.clone(),
            DetectedHarnesses::None => Vec::new(),
            DetectedHarnesses::One(_) | DetectedHarnesses::Many { .. } => self
                .detected_harnesses
                .installed()
                .into_iter()
                .map(|id| (id.clone(), self.harness_label_of(id).to_owned()))
                .collect(),
        }
    }

    pub fn has_harness_picker(&self) -> bool {
        match &self.detected_harnesses {
            DetectedHarnesses::Pending => self.harnesses.len() > 1,
            other => other.has_picker(),
        }
    }

    pub fn harness_fields(&self) -> HarnessFields {
        if self.has_harness_picker() {
            HarnessFields::Included
        } else {
            HarnessFields::Omitted
        }
    }

    pub fn active_default_harness(&self) -> Option<&HarnessId> {
        match &self.detected_harnesses {
            DetectedHarnesses::Pending => Some(&self.harness),
            DetectedHarnesses::None => None,
            DetectedHarnesses::One(_) | DetectedHarnesses::Many { .. } => {
                if self.detected_harnesses.contains(&self.harness) {
                    Some(&self.harness)
                } else {
                    self.detected_harnesses.first()
                }
            }
        }
    }

    /// The harness `form` will use for launch and name suggestions.
    pub fn form_harness<'a>(&'a self, form: &'a NewAgent) -> &'a HarnessId {
        form.harness
            .chosen()
            .or_else(|| self.active_default_harness())
            .unwrap_or(&self.harness)
    }

    /// The harness the one-off composer will launch with, or `None` when no
    /// harness is installed.
    pub fn errand_harness(&self) -> Option<&HarnessId> {
        if matches!(self.detected_harnesses, DetectedHarnesses::None) {
            return None;
        }
        self.errand
            .harness()
            .or_else(|| self.active_default_harness())
    }

    pub fn harness_rows(&self, field: &HarnessField) -> HarnessRows {
        let query = field.text().trim().to_ascii_lowercase();
        let mut ranked: Vec<(u8, (HarnessId, String))> = self
            .selectable_harnesses()
            .into_iter()
            .filter_map(|(id, label)| {
                if query.is_empty() {
                    return Some((0, (id, label)));
                }
                let matches = label.to_ascii_lowercase().contains(&query)
                    || id.as_str().to_ascii_lowercase().contains(&query);
                if !matches {
                    return None;
                }
                let rank = match_rank(&label, &query).min(match_rank(id.as_str(), &query));
                Some((rank, (id, label)))
            })
            .collect();
        ranked.sort_by_key(|(rank, _)| *rank);
        let rows: Vec<(HarnessId, String)> = ranked.into_iter().map(|(_, item)| item).collect();
        let at = if let Some(chosen) = field.chosen() {
            rows.iter().position(|(id, _)| id == chosen)
        } else if !query.is_empty() && !rows.is_empty() {
            Some(0)
        } else {
            self.active_default_harness()
                .and_then(|def| rows.iter().position(|(id, _)| id == def))
                .or_else(|| (!rows.is_empty()).then_some(0))
        };
        HarnessRows { rows, at }
    }

    pub fn highlighted_harness(&self, field: &HarnessField) -> Option<HarnessId> {
        let rows = self.harness_rows(field);
        rows.at
            .and_then(|i| rows.rows.get(i))
            .map(|(id, _)| id.clone())
    }

    pub fn set_harness(&mut self, id: HarnessId) {
        self.harness = id;
    }

    pub fn snapshot(&self) -> Option<&Snapshot> {
        match &self.load {
            Load::Ready { snapshot, .. } => Some(snapshot),
            Load::Pending => None,
        }
    }

    fn selection(&self) -> Option<&Selection> {
        match &self.load {
            Load::Ready { selection, .. } => selection.as_ref(),
            Load::Pending => None,
        }
    }

    /// The highlighted row of [1].
    pub fn cursor(&self) -> Option<&Cursor> {
        self.selection().and_then(Selection::row)
    }

    /// What [0], [2] and [3] show and the keys act on: the highlighted row,
    /// or what a tab listing nothing kept.
    pub fn subject(&self) -> Option<&Cursor> {
        self.selection().map(Selection::cursor)
    }

    pub fn ticket(&mut self) -> Ticket {
        self.next_ticket += 1;
        Ticket(self.next_ticket)
    }

    /// A ticket for a new look for other windows. Only the newest look's
    /// answer counts, so asking again drops the answers still on their way.
    pub fn start_look(&mut self) -> Ticket {
        let ticket = self.ticket();
        self.latest_look = Some(ticket);
        ticket
    }

    /// A ticket for a new scrollback read. Only the newest read opens the
    /// editor.
    pub fn start_scrollback(&mut self) -> Ticket {
        let ticket = self.ticket();
        self.latest_scrollback = Some(ticket);
        ticket
    }

    pub fn is_latest_scrollback(&self, ticket: Ticket) -> bool {
        self.latest_scrollback == Some(ticket)
    }

    pub fn is_latest_look(&self, ticket: Ticket) -> bool {
        self.latest_look == Some(ticket)
    }

    #[cfg(test)]
    pub fn current_look(&self) -> Option<Ticket> {
        self.latest_look
    }

    /// Whether `name` is a live agent a client may attach to, as opposed to
    /// one that exited, which attaching would resurrect.
    pub fn attachable(&self, name: &SessionName) -> bool {
        self.snapshot()
            .and_then(|s| s.entry(name))
            .is_some_and(|(_, e)| self.reach(e).is_attach())
    }

    /// Whether the user is still looking at `name` in NAV with nothing open
    /// over the list: on its row, no overlay, no peek, and the keys in the
    /// panel they were in.
    fn holds(&self, name: &SessionName, from: Seat) -> bool {
        matches!(self.overlay, Overlay::None)
            && self.peek.is_none()
            && self.panel.seat() == from
            && self.selected_entry().is_some_and(|e| e.name() == name)
    }

    /// `then` as it stands now that the check for `name` is back.
    pub fn settled(&self, name: &SessionName, then: Checked) -> Checked {
        match then {
            Checked::Enter { from } if self.holds(name, from) => then,
            Checked::Enter { .. } | Checked::Preview => Checked::Preview,
        }
    }

    /// What the connection arriving for `ticket` does: what the pane was
    /// waiting to do if the user is still where they asked, else `Preview`.
    pub fn arrival(&self, ticket: Ticket) -> Arrival {
        let Pane::Connecting {
            name,
            ticket: pending,
            landing,
        } = &self.pane
        else {
            return Arrival {
                landing: Landing::Preview,
            };
        };
        let kept = match landing {
            Landing::Enter { from } | Landing::MoveHere { from } => {
                *pending == ticket && self.holds(name, *from)
            }
            Landing::Preview => false,
        };
        if kept {
            return Arrival {
                landing: landing.clone(),
            };
        }
        Arrival {
            landing: Landing::Preview,
        }
    }

    pub fn touch_mru(&mut self, name: &SessionName) {
        self.mru.retain(|n| n != name);
        self.mru.insert(0, name.clone());
    }

    pub fn catalogue(&self) -> &[Searched] {
        self.catalogued.as_deref().unwrap_or_default()
    }

    /// Every repo an agent can be started in without typing a path.
    pub fn known_repos(&self) -> Vec<RepoRoot> {
        repo_matches(self.snapshot(), self.catalogue(), "")
    }

    /// Neither the snapshot nor the catalogue has a repo. Never so before the
    /// first of each.
    pub fn no_repo_known(&self) -> bool {
        self.snapshot().is_some() && self.catalogued.is_some() && self.known_repos().is_empty()
    }

    pub fn selected(&self) -> Option<(&Repo, Option<&Entry>)> {
        let snapshot = self.snapshot()?;
        let cursor = self.subject()?;
        let repo = cursor.repo(snapshot)?;
        Some((repo, cursor.entry_name().and_then(|n| repo.entry(n))))
    }

    pub fn selected_entry(&self) -> Option<&Entry> {
        self.selected().and_then(|(_, e)| e)
    }

    /// The selected agent's files in the scope [3] shows, as last read.
    /// The changed files under `folder` in the order [3]'s tree lists them:
    /// folders first, then files by name.
    pub fn folder_files(&self, folder: &Path) -> Vec<Change> {
        let under: Vec<Change> = self
            .changes()
            .iter()
            .filter(|c| c.path.starts_with(folder))
            .cloned()
            .collect();
        crate::tree::build(&under, crate::tree::ChangesView::Tree, &HashSet::new())
            .into_iter()
            .filter_map(|row| match row.node {
                crate::tree::Node::File(i) => under.get(i).cloned(),
                crate::tree::Node::Folder { .. } => None,
            })
            .collect()
    }

    pub fn range_read(&self, agent: &SessionName, range: &DiffRange) -> Option<&RangeRead> {
        self.tracked(agent)?.range_changes.get(range)
    }

    pub fn changes(&self) -> &[Change] {
        let Some(entry) = self.selected_entry() else {
            return &[];
        };
        match &self.changes_drill {
            Some(ChangesDrill::Head { .. }) => match self.facts(entry.name()) {
                Some(Ok(facts)) => &facts.changed,
                Some(Err(_)) | None => &[],
            },
            Some(drill) => drill
                .diff_range()
                .and_then(|(_, range)| self.range_read(entry.name(), &range)?.files())
                .map_or(&[], |read| &read.files),
            None if self.changes_tab == ChangesTab::Files => match self.facts(entry.name()) {
                Some(Ok(facts)) => &facts.pending,
                Some(Err(_)) | None => &[],
            },
            None => &[],
        }
    }

    /// Moves within the focused panel: the selection in [1], the scroll in
    /// [2], the file cursor in [3]. [2] is clamped when it's drawn, since
    /// only the view knows how long it is.
    /// One row at a time wraps around the list. A page at a time stops at
    /// the ends, since it's for reading through, not cycling.
    pub fn move_in_panel(&mut self, delta: isize) {
        self.move_in_panel_by(delta, Wrap::Around);
    }

    pub fn page_in_panel(&mut self, delta: isize) {
        self.move_in_panel_by(delta, Wrap::Clamp);
    }

    fn move_in_panel_by(&mut self, delta: isize, wrap: Wrap) {
        match &self.panel {
            Panel::Main(..) => {}
            Panel::Agents => self.move_cursor_by(delta, wrap),
            Panel::Agent { .. } => {
                self.point_at_row(|at, last| at.saturating_add_signed(delta).min(last));
            }
            Panel::Changes { file } => {
                let next = file.saturating_add_signed(delta);
                if self.changes_lists_files() {
                    self.panel = Panel::Changes {
                        file: next.min(self.change_rows().saturating_sub(1)),
                    };
                } else {
                    match self.changes_tab {
                        ChangesTab::Files => {}
                        ChangesTab::Branches => {
                            let at = self.selected_entry().map_or(0, |e| self.branch_list(e).at);
                            self.set_branch_row(at.saturating_add_signed(delta));
                        }
                        ChangesTab::Commits => self.set_commit_row(next),
                    }
                }
            }
        }
    }

    pub fn activity_tab(&self) -> ActivityTab {
        self.activity_tab
    }

    pub fn toggle_activity_tab(&mut self) {
        self.activity_tab = self.activity_tab.toggled();
        let row = match (self.selected_entry(), self.activity_list().selected_spot()) {
            (Some(entry), Some(spot)) => spot.row(entry.name()),
            _ => ActivityRow::Main,
        };
        if let Panel::Agent { offset, row: r } = &mut self.panel {
            *offset = 0;
            *r = row;
        }
        self.hold_activity_row();
    }

    pub fn cycle_changes_tab(&mut self, direction: Direction) {
        if self.changes_list() == ChangesList::Nothing || self.changes_drill.is_some() {
            return;
        }
        let next_tab = self.changes_tab.cycle(direction);
        self.changes_tab = next_tab;
        self.opened = None;
        match next_tab {
            ChangesTab::Branches => self.sync_branch_row(),
            ChangesTab::Files | ChangesTab::Commits => {
                if let Panel::Changes { file } = &mut self.panel {
                    *file = 0;
                }
            }
        }
    }

    /// Drills from `[3] Branches` or `[3] Commits` into that target's changed
    /// file tree. Returns `Some((repo, range))` when the file list needs to be
    /// fetched off the UI thread.
    pub fn drill_into_selected(&mut self) -> Option<(RepoRoot, DiffRange)> {
        if self.changes_drill.is_some() {
            return None;
        }
        let Listed::Changes { file } = self.panel.list() else {
            return None;
        };
        let entry = self.selected_entry()?.clone();
        let root = self.repo_root(&entry)?;
        let drill = match self.changes_tab {
            ChangesTab::Files => return None,
            ChangesTab::Branches => self.build_branch_drill(&entry)?,
            ChangesTab::Commits => self.build_commit_drill(&entry, root, file)?,
        };
        let fetch = drill
            .diff_range()
            .map(|(root, range)| (root.clone(), range));
        self.changes_drill = Some(drill);
        self.panel = Panel::Changes { file: 0 };
        self.opened = None;
        self.refresh_tree();
        fetch
    }

    /// `None` for a branch with nothing to compare it with.
    fn build_branch_drill(&self, entry: &Entry) -> Option<ChangesDrill> {
        if let Some(key) = self.shown_stack(entry) {
            return Some(ChangesDrill::Range {
                agent: key.agent,
                repo: key.repo,
                range: key.stack.range,
                of: RangeOf::WholeStack,
            });
        }
        match self.branch_view(entry) {
            BranchView::Head => {
                let list = self.branch_list(entry);
                Some(ChangesDrill::Head {
                    agent: entry.name().clone(),
                    label: list.selected()?.branch()?.name.to_string(),
                })
            }
            BranchView::Range(key) => Some(ChangesDrill::Range {
                agent: key.agent,
                repo: key.repo,
                range: key.range,
                of: RangeOf::Branch,
            }),
            BranchView::Unbased(..) | BranchView::Missing(_) | BranchView::Finished => None,
        }
    }

    fn build_commit_drill(
        &self,
        entry: &Entry,
        root: &RepoRoot,
        file: usize,
    ) -> Option<ChangesDrill> {
        let commits = self.branch_commits(entry)?;
        let return_row = file.min(commits.len().checked_sub(1)?);
        Some(ChangesDrill::Commit {
            agent: entry.name().clone(),
            repo: root.clone(),
            commit: commits.get(return_row)?.clone(),
            return_row,
        })
    }

    /// Pops `[3]`'s drill-down back to `Branches` or `Commits`, restoring the
    /// previous cursor row.
    pub fn pop_drill(&mut self) -> bool {
        let Some(drill) = self.changes_drill.take() else {
            return false;
        };
        self.opened = None;
        match drill {
            ChangesDrill::Head { .. } | ChangesDrill::Range { .. } => self.sync_branch_row(),
            ChangesDrill::Commit { return_row, .. } => self.set_changes_file(return_row),
        }
        true
    }

    /// Puts [3]'s cursor on the row its branch has now.
    pub fn sync_branch_row(&mut self) {
        if self.changes_drill.is_some()
            || self.changes_tab != ChangesTab::Branches
            || !matches!(self.panel.list(), Listed::Changes { .. })
        {
            return;
        }
        let Some(entry) = self.selected_entry() else {
            return;
        };
        let name = entry.name().clone();
        let list = self.branch_list(entry);
        if let Some(row) = list.selected() {
            let tracked = self.track(&name);
            tracked.branch_spot.get_or_insert_with(|| row.spot());
        }
        self.set_changes_file(list.at);
    }

    pub fn set_branch_row(&mut self, row: usize) {
        let Some(entry) = self.selected_entry() else {
            return;
        };
        let name = entry.name().clone();
        let list = self.branch_list(entry);
        let last = list.rows.len().saturating_sub(1);
        if let Some(row) = list.rows.get(row.min(last)) {
            self.track(&name).branch_spot = Some(row.spot());
        }
        self.sync_branch_row();
    }

    pub fn set_commit_row(&mut self, row: usize) {
        let len = self
            .selected_entry()
            .and_then(|e| self.branch_commits(e))
            .map_or(0, <[Commit]>::len);
        let clamped = row.min(len.saturating_sub(1));
        self.set_changes_file(clamped);
    }

    pub fn branch_log_key(&self, entry: &Entry) -> Option<(Key, agent_core::model::Checkout)> {
        let checkout = entry.checkout()?;
        let name = entry.name().clone();
        match self.branch_view(entry) {
            BranchView::Range(key) => return Some((Key::RangeBranch(key), checkout)),
            BranchView::Unbased(..) | BranchView::Missing(_) => return None,
            BranchView::Head | BranchView::Finished => {}
        }
        let epoch = self.tracked(&name)?.facts.as_ref()?.epoch;
        let Some(Ok(facts)) = self.facts(&name) else {
            return None;
        };
        Some((
            Key::Branch(BranchKey {
                name,
                ahead: facts.ahead,
                behind: facts.behind,
                dirty: facts.dirty(),
                compared: facts.compared.clone(),
                epoch,
            }),
            checkout,
        ))
    }

    /// What the commits [3] lists are of: a branch, or a short sha when a
    /// commit is checked out.
    pub fn commits_of(&self, entry: &Entry) -> Option<String> {
        Some(match self.branch_view(entry) {
            BranchView::Range(key) => key.range.head.to_string(),
            BranchView::Unbased(branch, _) => branch.to_string(),
            BranchView::Missing(missing) => missing.name.to_string(),
            BranchView::Head | BranchView::Finished => {
                self.facts(entry.name())?.ok()?.compared.head().to_string()
            }
        })
    }

    pub fn branch_commits(&self, entry: &Entry) -> Option<&[Commit]> {
        let (key, _) = self.branch_log_key(entry)?;
        match self.docs.get(&key)?.as_ref() {
            Ok(crate::document::Doc::Branch(log)) => Some(log.commits.as_slice()),
            _ => None,
        }
    }

    pub fn branch_log_error(&self, entry: &Entry) -> Option<&Cause> {
        let (key, _) = self.branch_log_key(entry)?;
        self.docs.get(&key)?.as_ref().as_ref().err()
    }

    /// Half the rows of [0], at least one.
    pub fn doc_half_page(&self) -> isize {
        let rows = self.areas.main.as_ref().map_or(0, |main| main.height);
        isize::try_from(rows / 2).unwrap_or(isize::MAX).max(1)
    }

    /// Half the focused panel's rows, at least one.
    pub fn half_page(&self) -> isize {
        isize::try_from(self.areas.page / 2)
            .unwrap_or(isize::MAX)
            .max(1)
    }

    pub fn panel_to_edge(&mut self, edge: Edge) {
        match &self.panel {
            Panel::Main(..) => {}
            Panel::Agents => self.move_to_edge(edge),
            Panel::Agent { .. } => {
                self.point_at_row(|_, last| match edge {
                    Edge::First => 0,
                    Edge::Last => last,
                });
            }
            Panel::Changes { .. } => {
                if self.changes_lists_files() {
                    self.panel = Panel::Changes {
                        file: match edge {
                            Edge::First => 0,
                            Edge::Last => self.change_rows().saturating_sub(1),
                        },
                    };
                } else {
                    match self.changes_tab {
                        ChangesTab::Files => {}
                        ChangesTab::Branches => {
                            let last = self
                                .selected_entry()
                                .map_or(0, |e| self.branch_list(e).rows.len().saturating_sub(1));
                            let next = match edge {
                                Edge::First => 0,
                                Edge::Last => last,
                            };
                            self.set_branch_row(next);
                        }
                        ChangesTab::Commits => {
                            let last = self
                                .selected_entry()
                                .and_then(|e| self.branch_commits(e))
                                .map_or(0, |c| c.len().saturating_sub(1));
                            let next = match edge {
                                Edge::First => 0,
                                Edge::Last => last,
                            };
                            self.set_commit_row(next);
                        }
                    }
                }
            }
        }
    }

    /// The rows [3]'s cursor moves over in its current tab or drill-down.
    pub fn change_rows(&self) -> usize {
        if self.changes_lists_files() {
            return self.change_list().len();
        }
        match self.changes_tab {
            ChangesTab::Files => self.change_list().len(),
            ChangesTab::Branches => self
                .selected_entry()
                .map_or(0, |e| self.branch_list(e).rows.len()),
            ChangesTab::Commits => self
                .selected_entry()
                .and_then(|e| self.branch_commits(e))
                .map_or(0, <[Commit]>::len),
        }
    }

    /// The folders and files [3] lists under the readiness row: the tree
    /// built when the model last settled, or built now if it hasn't.
    pub fn change_list(&self) -> Arc<Vec<TreeRow>> {
        let Some(name) = self.selected_entry().map(Entry::name) else {
            return Arc::new(Vec::new());
        };
        let Some(tracked) = self.agents.get(name) else {
            return Arc::new(Vec::new());
        };
        match &tracked.tree {
            Some(cached) if self.tree_fresh(name) => cached.rows.clone(),
            _ => Arc::new(tree::build(
                self.changes(),
                self.changes_view,
                &tracked.collapsed,
            )),
        }
    }

    /// The windows besides this TUI's showing `name`, as the newest look
    /// found them.
    pub fn company(&self, name: &SessionName) -> &Company {
        static ALONE: Company = Company::Alone;
        self.agents.get(name).map_or(&ALONE, |t| &t.company)
    }

    /// Notes what a look found of `name`. An agent nothing is known of
    /// isn't tracked just to be alone.
    pub fn record_company(&mut self, name: &SessionName, company: Company) {
        if company == Company::Alone && !self.agents.contains_key(name) {
            return;
        }
        let tracked = self.track(name);
        tracked.company = company;
        tracked.look_health = CheckHealth::Working;
    }

    /// Notes that a look couldn't ask `name`, which leaves what was known of
    /// its windows, and gives how the look before it went.
    pub fn look_failed(&mut self, name: &SessionName) -> CheckHealth {
        std::mem::replace(&mut self.track(name).look_health, CheckHealth::Failing)
    }

    /// Whether `name` is known to be shown in another window, which the pane
    /// leaves alone or squishes.
    pub fn elsewhere(&self, name: &SessionName) -> bool {
        let held = self.pane.held_elsewhere() == Some(name);
        let connected = self.pane.connection().is_some_and(|c| &c.name == name);
        (held || connected) && self.company(name).is_elsewhere()
    }

    /// The connection in NAV to a session another window shows: it squishes
    /// that window, and the pane gives it up as soon as no peek needs it.
    fn nav_client_elsewhere(&self) -> Option<&Connection> {
        self.pane
            .connection()
            .filter(|c| c.mode == Mode::Nav && self.company(&c.name).is_elsewhere())
    }

    /// The session the peek float is over.
    pub fn peek_name(&self) -> Option<&SessionName> {
        match &self.peek {
            Some(Peek::Pane) => self.pane.session(),
            Some(Peek::Watch(watch)) => Some(&watch.name),
            None => None,
        }
    }

    pub fn peek_over(&self, name: &SessionName) -> bool {
        self.peek_name() == Some(name)
    }

    /// The one writer of the pane, which closes a float showing it once the
    /// pane is on another session or none.
    pub fn set_pane(&mut self, pane: Pane) {
        if matches!(self.peek, Some(Peek::Pane)) && self.pane.session() != pane.session() {
            self.peek = None;
        }
        self.pane = pane;
    }

    /// Makes the pending entry for `name` a preview.
    pub fn downgrade_pending(&mut self, name: &SessionName) {
        self.pane.downgrade_to_preview(name);
    }

    /// Stops waiting for `ticket`'s connection, if the pane still is.
    pub fn abandon(&mut self, ticket: Ticket) {
        if self.pane.awaiting(ticket).is_some() {
            self.set_pane(Pane::Empty);
        }
    }

    pub fn watch_mut(&mut self) -> Option<&mut Watch> {
        match &mut self.peek {
            Some(Peek::Watch(watch)) => Some(watch),
            Some(Peek::Pane) | None => None,
        }
    }

    /// Closes the float and hands back its watcher.
    pub fn take_watcher(&mut self) -> Option<(SessionName, Watcher)> {
        match self.peek.take() {
            Some(Peek::Watch(Watch {
                name,
                view: WatchView::Watched(watcher),
            })) => Some((name, *watcher)),
            other => {
                self.peek = other;
                None
            }
        }
    }

    /// Whether the pane's client squishes another window only for the peek
    /// over it, which a watcher can serve instead.
    pub fn peek_client_squishes(&self) -> bool {
        matches!(self.peek, Some(Peek::Pane)) && self.nav_client_elsewhere().is_some()
    }

    /// The session whose client the pane should give up now: one shared with
    /// another window while no peek is over it.
    pub fn client_to_release(&self) -> Option<SessionName> {
        self.nav_client_elsewhere()
            .filter(|c| !self.peek_over(&c.name))
            .map(|c| c.name.clone())
    }

    /// The windows that squish what the TUI types into, while it is typing
    /// into `name` and another window shows it.
    pub fn squished(&self, name: &SessionName) -> Option<&Windows> {
        self.pane
            .connection()
            .filter(|c| &c.name == name && c.mode == Mode::Agent)
            .and_then(|_| self.company(name).windows())
    }

    /// What is known about `name`, if anything is.
    pub fn tracked(&self, name: &SessionName) -> Option<&Tracked> {
        self.agents.get(name)
    }

    pub fn tracked_mut(&mut self, name: &SessionName) -> Option<&mut Tracked> {
        self.agents.get_mut(name)
    }

    /// `name`'s record, started if there is none.
    pub fn track(&mut self, name: &SessionName) -> &mut Tracked {
        self.agents.entry(name.clone()).or_default()
    }

    /// What is known about `name`'s subagent `id`, if it is being watched.
    pub fn watched(&self, (name, id): &SubagentKey) -> Option<&Watched> {
        self.agents.get(name)?.subagents.get(id)
    }

    /// What reading the output of `name`'s command `id` has found.
    pub fn command_output(&self, name: &SessionName, id: &TaskId) -> Option<&OutputWatch> {
        self.agents.get(name)?.command_outputs.get(id)
    }

    /// The log [0] reads, when it reads one.
    pub fn open_log(&self) -> Option<LogKey> {
        match self.hover()? {
            Hover::Subagent(name, id) => Some(LogKey::Subagent((name, id))),
            Hover::Activity(name) => Some(LogKey::Activity(name)),
            _ => None,
        }
    }

    /// What [0] lists for the log `key` names, once it was read.
    pub fn contents(&self, key: &LogKey) -> Option<crate::log::Contents<'_>> {
        use crate::log::{Contents, Source};
        match key {
            LogKey::Subagent(subagent) => {
                let Some(Ok(Some(detail))) = self.watched(subagent)?.watch.log.as_ref() else {
                    return None;
                };
                Some(Contents {
                    entries: crate::log::entries(detail),
                    source: Source::Subagent(detail),
                    running: !matches!(detail.outcome, agent_core::ports::Outcome::Finished { .. }),
                })
            }
            LogKey::Activity(name) => {
                let detail = self.activity_detail(name)?;
                let closing = self.closing(name);
                let touched = self
                    .activity_files(name)
                    .map_or(&[][..], ActivityFiles::listed);
                Some(Contents {
                    entries: crate::log::activity_entries(&detail.log, closing, touched).flat(),
                    source: Source::Activity {
                        detail,
                        closing,
                        touched,
                        jump: self.activity_jump(),
                    },
                    running: self.activity_running(name),
                })
            }
        }
    }

    /// What a reply to the entry under [0]'s cursor would quote: a log entry,
    /// or a check or a thread of a branch.
    fn reply_target(&self) -> Option<ReplyTo> {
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
        if matches!(
            self.hover(),
            Some(Hover::Branch(_) | Hover::RangeBranch(_) | Hover::Unbased(..))
        ) {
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

    /// What is to be asked about the selected branch. None while a message is
    /// being written, which `s` opens again instead.
    fn branch_request(&self) -> Option<ReplyTo> {
        let (Hover::Branch(_) | Hover::RangeBranch(_) | Hover::Unbased(..)) = self.hover()? else {
            return None;
        };
        let to = self.selected_entry()?.name().clone();
        let compose = self.tracked(&to).and_then(|t| t.compose.as_ref());
        if compose.is_some_and(Compose::holds_work) {
            return None;
        }
        let row = self.selected_branch_row()?;
        let branch = row.branch()?;
        let request = branch.standing.lost()?.request(&branch.name)?;
        Some(ReplyTo {
            to,
            content: Content::Asked(request),
        })
    }

    pub fn refresh_reply(&mut self) {
        self.reply = match self.peek {
            Some(_) => None,
            None => (self.main_focused().then(|| self.reply_target()).flatten())
                .or_else(|| self.branch_request()),
        };
    }

    /// The description of a subagent of the selected agent, as its row says it.
    pub fn subagent_label(&self, id: &AgentId) -> Option<&str> {
        self.subagent_rows()
            .into_iter()
            .find(|(listed, _)| *listed == id)
            .and_then(|(_, s)| s.label())
    }

    /// The cursor and folds of the log `key` names.
    pub fn nav(&self, key: &LogKey) -> Option<&Nav> {
        match key {
            LogKey::Subagent(key) => self.watched(key).map(|w| &w.watch.nav),
            LogKey::Activity(name) => self.agents.get(name).map(|t| &t.activity_view.watch.nav),
        }
    }

    pub fn nav_mut(&mut self, key: &LogKey) -> Option<&mut Nav> {
        match key {
            LogKey::Subagent((name, id)) => self
                .agents
                .get_mut(name)?
                .subagents
                .get_mut(id)
                .map(|w| &mut w.watch.nav),
            LogKey::Activity(name) => self
                .agents
                .get_mut(name)
                .map(|t| &mut t.activity_view.watch.nav),
        }
    }

    /// Whether `name` is at work on its activity, so its log grows: working,
    /// delegating or waiting on an answer.
    pub fn activity_running(&self, name: &SessionName) -> bool {
        self.activity(name)
            .is_some_and(|a| a.waiting().is_some() || a.state.is_going())
    }

    /// What `name` is asking about, matched by tool id to its activity. `None`
    /// when it asks nothing or the activity hasn't caught up with the ask.
    pub fn asking(&self, name: &SessionName) -> Option<Asking> {
        let ask = self.activity(name)?.waiting()?.oldest;
        if let Asker::Subagent(id) = ask.asker {
            return Some(Asking::Subagent(id.clone()));
        }
        let call = ask.call?;
        let detail = self.activity_detail(name)?;
        if let Progress::Running { asked: Some(asked) } = &detail.progress
            && asked.call == *call
        {
            return Some(Asking::Choice {
                call: call.clone(),
                questions: asked.questions.clone(),
            });
        }
        detail
            .log
            .log
            .iter()
            .find_map(|e| match e {
                agent_core::ports::LogEntry::Called(c) if c.id == *call => Some(c),
                _ => None,
            })
            .filter(|c| c.kind != CallKind::Ask)
            .map(|c| Asking::Permission { call: c.id.clone() })
    }

    /// What `name` ended its activity with, once it has: the message its hook
    /// reported, or else the transcript's last line. It is shown apart from
    /// the activity's log.
    pub fn closing(&self, name: &SessionName) -> Option<&str> {
        let reported = || match &self.activity_detail(name)?.log.outcome {
            agent_core::ports::Outcome::Finished { report } => report.as_deref(),
            _ => None,
        };
        match &self.activity(name)?.state {
            State::Done { summary } => summary.as_deref().or_else(reported),
            State::Idle | State::Exited => reported(),
            State::Working { .. }
            | State::Delegating
            | State::Failed { .. }
            | State::Interrupted => None,
        }
    }

    /// Whether [0] has a log of `name`'s activity to move over, as opposed to the
    /// hooks' account of it.
    pub fn activity_has_log(&self, name: &SessionName) -> bool {
        self.activity_detail(name)
            .is_some_and(|t| t.log.prompt.is_some() || !t.log.log.is_empty())
    }

    /// `name`'s current activity as last read, if it was read and found.
    pub fn activity_detail(&self, name: &SessionName) -> Option<&ActivityDetail> {
        match self.agents.get(name)?.activity_view.watch.log.as_ref()? {
            Ok(Some(detail)) => Some(detail),
            Ok(None) | Err(_) => None,
        }
    }

    /// `name`'s git facts, or why they couldn't be read, as last read.
    pub fn facts(&self, name: &SessionName) -> Option<Result<&WorktreeFacts, &Cause>> {
        let read = self.agents.get(name)?.facts.as_ref()?;
        Some(read.result.as_ref().map(|i| &i.facts))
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

    /// The marked agents the snapshot lists, in its order.
    pub fn marks(&self) -> Option<Marks> {
        let snapshot = self.snapshot()?;
        Marks::of(
            snapshot
                .entries()
                .map(|(_, entry)| entry.name())
                .filter(|name| self.mark(name) == Mark::Marked)
                .cloned(),
        )
    }

    pub fn mark(&self, name: &SessionName) -> Mark {
        self.tracked(name).map_or(Mark::Unmarked, |t| t.mark)
    }

    pub fn unmark<'a>(&mut self, names: impl IntoIterator<Item = &'a SessionName>) {
        for name in names {
            if let Some(tracked) = self.agents.get_mut(name) {
                tracked.mark = Mark::Unmarked;
            }
        }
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
            restarts: self.restarts.as_ref().map_or(0, Batch::queued),
        }
    }

    /// Records `name`'s freshly read facts: the epoch moves on, the
    /// closed folders that no longer exist are forgotten, and [3]'s cursor
    /// stays on the row it was on.
    pub fn set_facts(&mut self, name: &SessionName, read: Result<Inspected, Cause>) {
        let selected = self.selected_entry().is_some_and(|e| e.name() == name);
        let anchor = selected.then(|| self.changes_anchor()).flatten();
        self.facts_reads = self.facts_reads.next();
        let epoch = self.facts_reads;
        let tracked = self.track(name);
        match &read {
            Ok(read) => {
                let mut existing = tree::folders(&read.facts.changed);
                existing.extend(tree::folders(&read.facts.pending));
                tracked.collapsed.retain(|p| existing.contains(p));
                tracked.baseline.follow(&read.facts);
            }
            Err(_) => tracked.collapsed.clear(),
        }
        tracked.facts = Some(FactsRead {
            epoch,
            result: read,
        });
        if let Some(anchor) = anchor {
            self.refresh_tree();
            self.restore_changes_anchor(&anchor);
        }
    }

    /// Facts as if they had been read, for tests that don't care how.
    #[cfg(test)]
    pub fn set_test_facts(&mut self, name: &SessionName, facts: Result<WorktreeFacts, Cause>) {
        self.set_facts(name, facts.map(Inspected::of));
    }

    /// What [3]'s row `row` is, none when [3] isn't listing files.
    pub fn change_row(&self, row: usize) -> Option<TreeRow> {
        if !self.changes_lists_files() {
            return None;
        }
        self.change_list().get(row).cloned()
    }

    /// The file on [3]'s row `row`, none for folders or non-file tabs.
    pub fn change_at(&self, row: usize) -> Option<&Change> {
        match self.change_row(row)?.node {
            Node::File(i) => self.changes().get(i),
            Node::Folder { .. } => None,
        }
    }

    /// The folder under [3]'s cursor.
    pub fn folder_under_cursor(&self) -> Option<TreeRow> {
        let Listed::Changes { file } = self.panel.list() else {
            return None;
        };
        let row = file.min(self.change_rows().checked_sub(1)?);
        self.change_row(row)
            .filter(|r| matches!(r.node, Node::Folder { .. }))
    }

    /// Moves [3]'s cursor to the next or previous file row, over folders and
    /// the branch row, while [0] keeps the keys. `false` when there is none.
    pub fn step_file(&mut self, direction: Direction) -> bool {
        let Listed::Changes { file } = self.panel.list() else {
            return false;
        };
        let rows = self.change_rows();
        let mut at = file.min(rows.saturating_sub(1));
        loop {
            at = match direction {
                Direction::Forward => at + 1,
                Direction::Back => match at.checked_sub(1) {
                    Some(at) => at,
                    None => return false,
                },
            };
            if at >= rows {
                return false;
            }
            if self.change_at(at).is_some() {
                self.set_changes_file(at);
                return true;
            }
        }
    }

    fn set_changes_file(&mut self, to: usize) {
        match &mut self.panel {
            Panel::Changes { file } | Panel::Main(Origin::Changes { file }, _) => *file = to,
            _ => {}
        }
    }

    /// Moves [3]'s cursor to the row for `path`, or the nearest row that
    /// stands for it: the first under it, or the folder that holds it.
    /// Whether there was one.
    fn point_changes_at(&mut self, path: &Path) -> bool {
        let row = self.changes_row_of(path);
        if let Some(row) = row {
            self.set_changes_file(row);
        }
        row.is_some()
    }

    /// The row of [3] that stands for `path`: its own, the first under it, or
    /// the folder that holds it.
    fn changes_row_of(&self, path: &Path) -> Option<usize> {
        let list = self.change_list();
        list.iter()
            .position(|r| r.path == path)
            .or_else(|| list.iter().position(|r| r.path.starts_with(path)))
            .or_else(|| {
                list.iter().position(|r| {
                    path.starts_with(&r.path) && matches!(r.node, Node::Folder { .. })
                })
            })
    }

    /// What [3]'s cursor is on, if [3] has it.
    pub fn changes_anchor(&self) -> Option<RowId> {
        let (Panel::Changes { file } | Panel::Main(Origin::Changes { file }, _)) = self.panel
        else {
            return None;
        };
        if !self.changes_lists_files() {
            return None;
        }
        let row = file.min(self.change_rows().checked_sub(1)?);
        self.change_row(row).map(|r| RowId::Path(r.path))
    }

    /// Puts [3]'s cursor back on `anchor` after the list changed under it,
    /// or on the nearest row when it's gone.
    pub fn restore_changes_anchor(&mut self, anchor: &RowId) {
        let (Panel::Changes { file } | Panel::Main(Origin::Changes { file }, _)) = self.panel
        else {
            return;
        };
        let RowId::Path(path) = anchor;
        if !self.point_changes_at(path) {
            let last = self.change_rows().saturating_sub(1);
            self.set_changes_file(file.min(last));
        }
    }

    /// The path of the row [3]'s cursor is on, if it's a file or folder.
    fn changes_cursor_path(&self) -> Option<PathBuf> {
        let Listed::Changes { file } = self.panel.list() else {
            return None;
        };
        let row = file.min(self.change_rows().checked_sub(1)?);
        self.change_row(row).map(|r| r.path)
    }

    /// Moves the keys from the activity at `spot` to [3] on `file`, so [0] shows
    /// its diff. Uncommitted files open in `[3] Files`; committed branch files
    /// drill into the HEAD branch. `Esc` comes back to the activity.
    pub fn open_diff(&mut self, spot: ActivitySpot, file: &Path) -> Result<(), Missing> {
        self.require_room()?;
        let name = spot.agent.clone();
        let Some(Ok(facts)) = self.facts(&name) else {
            return Err(Missing::File(file.to_path_buf()));
        };
        let in_pending = facts.pending.iter().any(|c| c.path == file);
        let in_branch = facts.changed.iter().any(|c| c.path == file);
        if in_pending {
            self.changes_tab = ChangesTab::Files;
            self.changes_drill = None;
        } else if in_branch {
            let label = facts.compared.head().to_string();
            self.changes_tab = ChangesTab::Branches;
            self.changes_drill = Some(ChangesDrill::Head {
                agent: name.clone(),
                label,
            });
            self.track(&name).branch_spot = None;
        } else {
            return Err(Missing::File(file.to_path_buf()));
        }
        let above: Vec<PathBuf> = file.ancestors().skip(1).map(Path::to_path_buf).collect();
        self.track(&name).open_folders(&above);
        self.refresh_tree();
        let row = self
            .changes_row_of(file)
            .ok_or_else(|| Missing::File(file.to_path_buf()))?;
        self.panel = Panel::Main(Origin::Changes { file: row }, Some(spot));
        self.opened = None;
        Ok(())
    }

    /// Whether [3] is shown at this height, which the keys that move to it
    /// need.
    pub fn require_room(&self) -> Result<(), Missing> {
        match self.work_room {
            WorkRoom::Fits => Ok(()),
            WorkRoom::TooShort => Err(Missing::Room),
        }
    }

    /// Where the activity in [0] is, if the keys are on it.
    pub fn activity_spot(&self) -> Option<ActivitySpot> {
        let Panel::Main(Origin::Activity { offset, row }, _) = &self.panel else {
            return None;
        };
        Some(ActivitySpot {
            agent: self.selected_entry()?.name().clone(),
            offset: *offset,
            row: row.clone(),
            tab: self.changes_tab,
            drill: self.changes_drill.clone().map(Box::new),
        })
    }

    /// Where `name`'s checkout is, for telling paths in it from others.
    pub fn roots(&self, name: &SessionName) -> Option<Roots> {
        let (_, entry) = self.snapshot()?.entry(name)?;
        let real = match &self.tracked(name)?.facts.as_ref()?.result {
            Ok(read) => read.real_root.clone(),
            Err(_) => None,
        };
        Some(Roots::new(entry.path()?, real))
    }

    /// Works out what the activity in [0] has that takes more than a lookup,
    /// once per message: the files it touched and where `⏎` would go.
    fn read_activity_files(&self, name: &SessionName) -> Option<ActivityFiles> {
        let detail = self.activity_detail(name)?;
        let roots = self.roots(name)?;
        let tracked = self.tracked(name)?;
        let facts = tracked
            .facts
            .as_ref()
            .and_then(|r| r.result.as_ref().ok())
            .map(|i| &i.facts);
        let touched = touched::files(&detail.log, &roots, facts, &tracked.baseline);
        let running = self.activity_running(name);
        let shown = if running {
            Shown::Counted
        } else {
            Shown::Listed
        };
        let mut files = ActivityFiles {
            agent: name.clone(),
            touched,
            shown,
            jump: None,
        };
        let entries =
            crate::log::activity_entries(&detail.log, self.closing(name), files.listed()).flat();
        files.jump = tracked
            .activity_view
            .watch
            .nav
            .at(running, &entries)
            .and_then(|at| entries.get(at))
            .and_then(|(entry, _)| crate::log::jump_of(entry, &roots));
        Some(files)
    }

    /// What the activity in [0] has that takes more than a lookup, when it
    /// is `name`'s.
    pub fn activity_files(&self, name: &SessionName) -> Option<&ActivityFiles> {
        self.activity_files.as_ref().filter(|f| &f.agent == name)
    }

    /// The files `name`'s activity touched, when it is the activity in [0].
    #[cfg(test)]
    pub fn touched(&self, name: &SessionName) -> Option<&[TouchedFile]> {
        Some(&self.activity_files(name)?.touched)
    }

    /// The files the activity lists as rows, when it is the activity in [0].
    #[cfg(test)]
    pub fn listed(&self, name: &SessionName) -> Option<&[TouchedFile]> {
        Some(self.activity_files(name)?.listed())
    }

    /// Where `⏎` would take [0] from the entry under the activity's cursor.
    pub fn activity_jump(&self) -> Option<&crate::log::Jump> {
        self.activity_files.as_ref()?.jump.as_ref()
    }

    /// Switches [3] between the tree and the flat list, keeping the cursor
    /// on the same file.
    pub fn toggle_changes_view(&mut self) {
        if self.changes_list() == ChangesList::Nothing {
            return;
        }
        let was = self.changes_cursor_path();
        self.changes_view = self.changes_view.toggled();
        if let Some(path) = was {
            self.point_changes_at(&path);
        }
    }

    /// Whether [3] has anything to list, and so tabs, a tree and folds.
    pub fn changes_list(&self) -> ChangesList {
        match self.selected_entry().map(Entry::kind) {
            Some(EntryKind::NoRepo { .. }) => ChangesList::Nothing,
            Some(
                EntryKind::Main { .. }
                | EntryKind::Agent { .. }
                | EntryKind::Adopted { .. }
                | EntryKind::Orphan { .. },
            )
            | None => ChangesList::Files,
        }
    }

    /// Opens or closes the folder under [3]'s cursor. A chain row closes
    /// at its deepest folder and opens every folder it stands for.
    pub fn toggle_folder(&mut self) {
        let Some(folder) = self.folder_under_cursor() else {
            return;
        };
        let Some(name) = self.selected_entry().map(|e| e.name().clone()) else {
            return;
        };
        let tracked = self.track(&name);
        if matches!(folder.node, Node::Folder { open: false }) {
            tracked.open_folders(&folder.chain);
        } else {
            tracked.collapsed.insert(folder.path);
        }
        self.refresh_tree();
    }

    /// Closes every folder of the selected agent, or opens them all, and
    /// keeps the cursor on the row it was on, or the folder that holds it.
    pub fn fold_all(&mut self, close: bool) {
        if self.changes_list() == ChangesList::Nothing {
            return;
        }
        let Some(name) = self.selected_entry().map(|e| e.name().clone()) else {
            return;
        };
        let was = self.changes_cursor_path();
        let all = if close {
            tree::folders(self.changes())
        } else {
            HashSet::new()
        };
        self.track(&name).collapsed = all;
        self.refresh_tree();
        if let Some(path) = was {
            self.point_changes_at(&path);
        }
    }

    /// What [3]'s cursor is on and the checkout it's in, unless the keys are
    /// going to the agent.
    fn changes_hover(&self) -> Option<(Hover, agent_core::model::Checkout)> {
        let Listed::Changes { file } = self.panel.list() else {
            return None;
        };
        if matches!(self.focus(), Focus::Agent(_)) {
            return None;
        }
        let entry = self.selected_entry()?;
        let checkout = entry.checkout()?;
        let name = entry.name().clone();
        if self.panel.in_main()
            && let Some(opened) = &self.opened
        {
            return self
                .opened_hover(opened, &name)
                .map(|hover| (hover, checkout));
        }
        if let Some(drill) = &self.changes_drill {
            return self
                .drill_hover(drill, &name, file)
                .map(|hover| (hover, checkout));
        }
        match self.changes_tab {
            ChangesTab::Files => {
                let row = file.min(self.change_rows().checked_sub(1)?);
                let epoch = self.tracked(&name)?.facts.as_ref()?.epoch;
                let folder = self.folder_under_cursor().map(|r| r.path);
                let hover = match (self.change_at(row), folder) {
                    (Some(change), _) => Hover::Diff(DiffKey {
                        name,
                        change: change.clone(),
                        base: DiffBase::Head,
                        epoch,
                    }),
                    (None, Some(path)) => Hover::Folder(FolderKey {
                        files: self.folder_files(&path),
                        name,
                        path,
                        of: FolderOf::Checkout {
                            base: DiffBase::Head,
                            epoch,
                        },
                    }),
                    (None, None) => return None,
                };
                Some((hover, checkout))
            }
            ChangesTab::Branches => {
                if let Some(key) = self.shown_stack(entry) {
                    return Some((Hover::WholeStack(Box::new(key)), checkout));
                }
                match self.branch_view(entry) {
                    BranchView::Range(key) => return Some((Hover::RangeBranch(key), checkout)),
                    BranchView::Unbased(branch, why) => {
                        return Some((Hover::Unbased(name, branch, why), checkout));
                    }
                    BranchView::Missing(missing) => {
                        return Some((Hover::Missing(name, missing), checkout));
                    }
                    BranchView::Finished => return Some((Hover::Finished(name), checkout)),
                    BranchView::Head => {}
                }
                let epoch = self.tracked(&name)?.facts.as_ref()?.epoch;
                let Some(Ok(facts)) = self.facts(&name) else {
                    return None;
                };
                Some((
                    Hover::Branch(BranchKey {
                        name,
                        ahead: facts.ahead,
                        behind: facts.behind,
                        dirty: facts.dirty(),
                        compared: facts.compared.clone(),
                        epoch,
                    }),
                    checkout,
                ))
            }
            ChangesTab::Commits => {
                let commits = self.branch_commits(entry)?;
                let commit = commits.get(file.min(commits.len().checked_sub(1)?))?;
                Some((
                    Hover::Commit(CommitKey {
                        name,
                        commit: commit.clone(),
                    }),
                    checkout,
                ))
            }
        }
    }

    fn opened_hover(&self, opened: &Opened, name: &SessionName) -> Option<Hover> {
        let epoch = self.tracked(name)?.facts.as_ref()?.epoch;
        Some(match opened {
            Opened::Commit(commit) => Hover::Commit(CommitKey {
                name: name.clone(),
                commit: commit.clone(),
            }),
            Opened::File { path, state } => Hover::Diff(DiffKey {
                name: name.clone(),
                change: Change::listed(&Uncommitted {
                    path: path.clone(),
                    state: *state,
                }),
                base: DiffBase::Head,
                epoch,
            }),
        })
    }

    fn drill_hover(&self, drill: &ChangesDrill, name: &SessionName, file: usize) -> Option<Hover> {
        let row = file.min(self.change_rows().checked_sub(1)?);
        let folder = self.folder_under_cursor().map(|r| r.path);
        let change = self.change_at(row).cloned();
        match drill {
            ChangesDrill::Head { .. } => {
                let epoch = self.tracked(name)?.facts.as_ref()?.epoch;
                let base = DiffBase::from(&self.facts(name)?.ok()?.compared);
                match (change, folder) {
                    (Some(change), _) => Some(Hover::Diff(DiffKey {
                        name: name.clone(),
                        change,
                        base,
                        epoch,
                    })),
                    (None, Some(path)) => Some(Hover::Folder(FolderKey {
                        files: self.folder_files(&path),
                        name: name.clone(),
                        path,
                        of: FolderOf::Checkout { base, epoch },
                    })),
                    (None, None) => None,
                }
            }
            ChangesDrill::Range { .. } | ChangesDrill::Commit { .. } => {
                let (repo, range) = drill.diff_range()?;
                let (agent, repo, tips) = (name.clone(), repo.clone(), self.tips(repo, &range));
                let read = self.range_read(name, &range)?.files()?.read.clone();
                match (change, folder) {
                    (Some(change), _) => Some(Hover::RangeDiff(RangeDiffKey {
                        agent,
                        repo,
                        read,
                        tips,
                        change,
                    })),
                    (None, Some(path)) => Some(Hover::Folder(FolderKey {
                        files: self.folder_files(&path),
                        name: agent,
                        path,
                        of: FolderOf::Range { repo, read, tips },
                    })),
                    (None, None) => None,
                }
            }
        }
    }

    /// The document a read has to produce for what the cursor is on, and
    /// the checkout to read it in.
    pub fn hovered_document(&self) -> Option<(Key, agent_core::model::Checkout)> {
        let (hover, checkout) = self.changes_hover()?;
        let key = match hover {
            Hover::Diff(key) => Key::Diff(key),
            Hover::Branch(key) => Key::Branch(key),
            Hover::Folder(key) => Key::Folder(key),
            Hover::Commit(key) => Key::Commit(key),
            Hover::RangeDiff(key) => Key::RangeDiff(key),
            Hover::RangeBranch(key) => Key::RangeBranch(key),
            Hover::WholeStack(_)
            | Hover::Unbased(..)
            | Hover::Missing(..)
            | Hover::Finished(_)
            | Hover::Activity(_)
            | Hover::Subagent(..)
            | Hover::Command(..)
            | Hover::Repo(_) => return None,
        };
        Some((key, checkout))
    }

    /// Which item of its panel the cursor is on, of how many, for [0]'s
    /// title while the sidebar is out of sight.
    pub fn position(&self) -> Option<(usize, usize)> {
        match self.panel.list() {
            Listed::Agents => None,
            Listed::Changes { file } => {
                let rows = self.change_rows();
                Some((file.min(rows.checked_sub(1)?) + 1, rows))
            }
            Listed::Agent { .. } => {
                let list = self.activity_list();
                let count = list.count();
                (count > 0).then(|| (list.position() + 1, count))
            }
        }
    }

    /// Whether the keys go to the document in [0].
    pub fn main_focused(&self) -> bool {
        self.panel.in_main()
    }

    /// Whether the peek float is showing an agent's terminal. The keys
    /// never reach it.
    pub fn peeking(&self) -> bool {
        self.peek.is_some() && !matches!(self.focus(), Focus::Agent(_))
    }

    /// Whether [0] shows a document that scrolls, as opposed to the
    /// terminal or a summary that fits.
    pub fn shows_document(&self) -> bool {
        !matches!(
            self.hover(),
            None | Some(Hover::Repo(_) | Hover::Missing(..))
        )
    }

    /// Whether the terminal is being looked at: [0] shows it, or the peek
    /// float does.
    pub fn terminal_visible(&self) -> bool {
        self.peeking() || self.hover().is_none()
    }

    /// The agent whose terminal [0] shows, if it shows one.
    pub fn visible_session(&self) -> Option<&SessionName> {
        self.pane.session().filter(|_| self.terminal_visible())
    }

    /// Scrolls so the diff cursor's lines show, as the last draw laid the
    /// document out.
    pub fn reveal_line(&mut self) {
        let Some(main) = self.areas.main.as_ref().filter(|main| main.diff.is_some()) else {
            return;
        };
        let (from, to) = self.diff_view.span();
        let lines = self.docs.lines();
        let (Some(first), Some(last)) = (lines.get(from), lines.get(to)) else {
            return;
        };
        let height = main.height;
        self.docs.reveal(first.row, last.row + last.height, height);
    }

    /// Puts the keys in [0] with the cursor on what shows, so the first key
    /// moves from there rather than from wherever it was left or from an
    /// end the screen isn't at.
    pub fn focus_document(&mut self) {
        self.panel.focus_document();
        let Some(main) = &self.areas.main else {
            return;
        };
        let placed = self.docs.placed(main.total, main.height, main.tails);
        let key = main.nav.clone();
        let on = key
            .as_ref()
            .and_then(|key| self.nav(key))
            .and_then(|nav| nav.cursor.clone());
        let entry = main.entry_to_start_on(&self.docs, on.as_ref());
        if main.diff.is_some() {
            let lines = self.docs.lines();
            let showing = |l: &crate::review::LineInfo| {
                l.row < placed.top + main.height && l.row + l.height > placed.top
            };
            if !lines.get(self.diff_view.cursor).is_some_and(showing) {
                let at = lines
                    .iter()
                    .position(|l| l.selectable() && l.row + l.height > placed.top);
                if let Some(at) = at {
                    self.diff_view.cursor = at;
                    self.diff_view.anchor = None;
                }
            }
        }
        if let (Some(key), Some(entry)) = (key, entry)
            && let Some(nav) = self.nav_mut(&key)
        {
            nav.cursor = Some(entry);
        }
    }

    /// Moves the cursor onto the first line or entry on screen after a page
    /// scroll, as the last draw laid the document out.
    pub fn follow_page(&mut self) {
        let Some(main) = &self.areas.main else {
            return;
        };
        let top = main.top(&self.docs);
        let entry = main.entry_at(top);
        let key = main.nav.clone();
        if main.diff.is_some() {
            let lines = self.docs.lines();
            let at = lines
                .iter()
                .position(|l| l.selectable() && l.row + l.height > top)
                .or_else(|| crate::review::last(lines));
            if let Some(at) = at {
                self.diff_view.cursor = at;
                self.diff_view.anchor = None;
            }
        }
        if let Some(key) = key
            && let Some(nav) = self.nav_mut(&key)
        {
            nav.cursor = entry;
        }
    }

    pub fn fit_sidebar(&mut self, list: Rect) {
        self.areas.sidebar = list;
    }

    /// Brings what follows the cursor and the facts up to date, so a draw
    /// only reads: [0] points at what the cursor is on, and [3]'s tree is
    /// built.
    pub fn settle(&mut self) {
        self.admit_arrivals();
        self.refresh_branches();
        self.follow_stack();
        if let Some(drill) = &self.changes_drill
            && self
                .selected_entry()
                .is_none_or(|e| e.name() != drill.agent())
        {
            self.changes_drill = None;
        }
        let hover = self.hover();
        if hover.is_none() {
            self.panel.leave_document();
        }
        if let Some(spot) = self.panel.back()
            && self
                .selected_entry()
                .is_none_or(|e| e.name() != &spot.agent)
        {
            self.panel.forget_back();
        }
        self.sync_branch_row();
        self.docs.settle(hover.as_ref(), self.clock.mono());
        self.refresh_tree();
        self.activity_files = match &hover {
            Some(Hover::Activity(name)) => self.read_activity_files(name),
            _ => None,
        };
        self.refresh_reply();
    }

    /// Builds the selected agent's tree if its facts, the view, the source
    /// or its folds changed since it was.
    pub(crate) fn refresh_tree(&mut self) {
        let Some(name) = self.selected_entry().map(|e| e.name().clone()) else {
            return;
        };
        if !self.changes_lists_files() || self.tree_fresh(&name) {
            return;
        }
        let Some(tracked) = self.agents.get(&name) else {
            return;
        };
        let cached = CachedTree {
            epoch: tracked.facts.as_ref().map(|f| f.epoch),
            view: self.changes_view,
            source: self.tree_source(),
            collapsed: tracked.collapsed.clone(),
            rows: Arc::new(tree::build(
                self.changes(),
                self.changes_view,
                &tracked.collapsed,
            )),
        };
        if let Some(tracked) = self.agents.get_mut(&name) {
            tracked.tree = Some(cached);
        }
    }

    fn tree_fresh(&self, name: &SessionName) -> bool {
        let source = self.tree_source();
        self.agents
            .get(name)
            .and_then(|t| Some((t, t.tree.as_ref()?)))
            .is_some_and(|(t, c)| {
                c.epoch == t.facts.as_ref().map(|f| f.epoch)
                    && c.view == self.changes_view
                    && c.source == source
                    && c.collapsed == t.collapsed
            })
    }

    /// The selected agent's checkout and the file under [3]'s cursor in it.
    pub fn file_under_cursor(&self) -> Option<(PathBuf, PathBuf)> {
        self.change_under_cursor()
            .map(|(root, change)| (root, change.path))
    }

    /// The selected agent's checkout and the [`Change`] under [3]'s cursor.
    pub fn change_under_cursor(&self) -> Option<(PathBuf, Change)> {
        let Listed::Changes { file } = self.panel.list() else {
            return None;
        };
        let root = self.selected_entry()?.path()?;
        let row = file.min(self.change_rows().checked_sub(1)?);
        self.change_at(row)
            .cloned()
            .map(|c| (root.to_path_buf(), c))
    }

    pub fn activity(&self, name: &SessionName) -> Option<&Activity> {
        self.activities.as_ref()?.get(name)
    }

    pub fn status(&self, entry: &Entry) -> AgentStatus {
        if let Some(underway) = self.underway(entry.name()) {
            return AgentStatus::Busy(underway);
        }
        match entry.state() {
            EntryState::Idle(_) | EntryState::Unhostable(_) => return AgentStatus::NoSession,
            EntryState::Exited(_) => return AgentStatus::Exited,
            EntryState::Live => {}
        }
        let Some(activity) = self.activity(entry.name()) else {
            return AgentStatus::Idle;
        };
        let since = activity.since;
        if let Some(open) = activity.waiting() {
            return AgentStatus::Asking {
                question: open.oldest.text.to_string(),
                more: open.more,
                since: open.oldest.since,
            };
        }
        if let Some(boot) = activity.boot(self.clock.wall()) {
            return AgentStatus::Starting {
                since: boot.since(),
            };
        }
        match &activity.state {
            State::Idle | State::Exited => AgentStatus::Idle,
            State::Working { .. } | State::Delegating => {
                let pulse = if activity.stale(self.clock.wall()) {
                    Pulse::Stale
                } else {
                    Pulse::Steady
                };
                let doing = match (&activity.state, activity.current_tool()) {
                    (State::Delegating, _) => {
                        match (
                            NonZeroUsize::new(activity.running(self.clock.wall())),
                            NonZeroUsize::new(activity.lost(self.clock.wall())),
                        ) {
                            (Some(running), _) => Doing::Delegating(running),
                            (None, Some(lost)) => Doing::Lost(lost),
                            (None, None) => Doing::HandingBack,
                        }
                    }
                    (_, Some(tool)) => Doing::Tool {
                        name: tool.name.clone(),
                        target: tool.target.as_deref().map(Target::of),
                    },
                    (_, None) => Doing::Thinking,
                };
                AgentStatus::Working {
                    doing,
                    since,
                    pulse,
                }
            }
            State::Failed { reason } => AgentStatus::Failed {
                failure: Failure::of(reason),
                since,
            },
            State::Done { summary } => AgentStatus::Done {
                summary: summary.clone(),
                since,
            },
            State::Interrupted => AgentStatus::Interrupted { since },
        }
    }

    /// The agent `s` may message: it's live, isn't the one this TUI runs in,
    /// and reports through hooks, which is the only way to know when a menu
    /// is open in it.
    pub fn reachable<'a>(&'a self, entry: &'a Entry) -> Result<Reachable<'a>, Unreachable> {
        let EntryState::Live = entry.state() else {
            return Err(Unreachable::NotRunning);
        };
        match self.reach(entry) {
            Reach::Own => return Err(Unreachable::Own),
            Reach::Busy(underway) => return Err(Unreachable::Busy(underway)),
            Reach::Other { .. } => {}
        }
        self.activity(entry.name()).ok_or(Unreachable::Unreported)?;
        Ok(Reachable { name: entry.name() })
    }

    /// Why text typed now into `name` could land somewhere other than its
    /// prompt, if it could.
    pub fn hold(&self, name: &SessionName) -> Option<Hold> {
        self.activity(name)?.hold(self.clock.wall())
    }

    /// How subagent `id` of `by` stands now. One its activity no longer lists
    /// is a copy held for [2]'s cursor, with no question open.
    pub fn liveness<'a>(
        &'a self,
        by: &SessionName,
        id: &AgentId,
        subagent: &'a Subagent,
    ) -> agent_core::activity::Liveness<'a> {
        let now = self.clock.wall();
        self.activity(by)
            .and_then(|activity| activity.liveness(id, now))
            .unwrap_or_else(|| subagent.liveness(now, agent_core::activity::Waiting::Off))
    }

    /// The activity of a live agent. A session that has ended has none to show.
    fn live_activity(&self, entry: &Entry) -> Option<&Activity> {
        let EntryState::Live = entry.state() else {
            return None;
        };
        self.activity(entry.name())
    }

    /// The background commands a live agent has running, as of its latest
    /// listing.
    pub fn commands(&self, entry: &Entry) -> Option<Commands<'_>> {
        Commands::listed(self.live_activity(entry)?.commands()?)
    }

    /// The selected agent's subagents, oldest first, as [2] lists them.
    pub fn subagent_rows(&self) -> Vec<(&AgentId, &Subagent)> {
        let Some(entry) = self.selected_entry() else {
            return Vec::new();
        };
        let Some(activity) = self.live_activity(entry) else {
            return Vec::new();
        };
        let mut rows: Vec<_> = activity.subagents.iter().collect();
        if let Some(ActivityRow::Subagent { by, id }) = self.panel.activity_row()
            && by == entry.name()
            && !activity.subagents.contains_key(id)
            && let Some(held) = self
                .agents
                .get(by)
                .and_then(|t| t.subagents.get(id))
                .and_then(|w| w.held.as_ref())
        {
            rows.push((id, held));
        }
        rows.sort_by_key(|(_, s)| s.since);
        rows
    }

    /// Keeps the subagent or command under [2]'s cursor as its agent last
    /// listed it, marks it finished once the activity drops it, and forgets
    /// every held row but that one: the cursor leaving it, its agent or its
    /// live session ends the hold.
    pub fn hold_activity_row(&mut self) {
        let on = self.panel.activity_row().cloned();
        let live = self
            .selected_entry()
            .filter(|e| matches!(e.state(), EntryState::Live))
            .map(|e| e.name().clone());
        let held_subagent = match &on {
            Some(ActivityRow::Subagent { by, id }) if live.as_ref() == Some(by) => {
                Some(self.activity(by).and_then(|a| a.subagents.get(id)).cloned())
            }
            _ => None,
        };
        let held_command = match &on {
            Some(ActivityRow::Command { by, id }) if live.as_ref() == Some(by) => Some(
                self.activity(by)
                    .and_then(Activity::commands)
                    .and_then(Commands::listed)
                    .and_then(|commands| {
                        let slot = commands.iter().position(|item| item.id == id)?;
                        Some(HeldCommand::of(commands.get(id)?, slot))
                    }),
            ),
            _ => None,
        };
        let now = self.clock.wall();
        let command_named = match (&on, &held_command) {
            (Some(ActivityRow::Command { by, id }), Some(listed)) => {
                listed.is_some()
                    || self
                        .agents
                        .get(by)
                        .and_then(|t| t.held_command.as_ref())
                        .is_some_and(|held| held.id == *id)
            }
            _ => false,
        };
        for (name, tracked) in &mut self.agents {
            for (id, watched) in &mut tracked.subagents {
                match (&on, &held_subagent) {
                    (Some(ActivityRow::Subagent { by, id: on_id }), Some(listed))
                        if by == name && on_id == id =>
                    {
                        match listed {
                            Some(subagent) => watched.held = Some(subagent.clone()),
                            None => {
                                if let Some(held) = &mut watched.held {
                                    held.finish(now);
                                }
                            }
                        }
                    }
                    _ => watched.held = None,
                }
            }
            match (&on, &held_command) {
                (Some(ActivityRow::Command { by, id }), Some(listed)) if by == name => match listed
                {
                    Some(command) => tracked.held_command = Some(command.clone()),
                    None => {
                        if tracked.held_command.as_ref().is_some_and(|h| h.id != *id) {
                            tracked.held_command = None;
                        }
                    }
                },
                _ => tracked.held_command = None,
            }
        }
        if matches!(on, Some(ActivityRow::Command { .. }))
            && !command_named
            && let Some(stored) = self.panel.activity_row_mut()
        {
            *stored = ActivityRow::Main;
        }
    }

    /// [2] for the selected agent.
    pub fn activity_list(&self) -> ActivityList<'_> {
        let Some(entry) = self.selected_entry() else {
            return ActivityList::new(self.activity_tab, Vec::new(), None);
        };
        let stored = self.panel.activity_row();
        let held = match stored {
            Some(ActivityRow::Command { by, .. }) if by == entry.name() => self
                .live_activity(entry)
                .and_then(|_| self.agents.get(by)?.held_command.as_ref()),
            _ => None,
        };
        let commands = self.commands(entry);
        let commands = match (commands, held) {
            (Some(commands), Some(held)) => Some(commands.holding(held.item(), held.slot)),
            (None, Some(held)) => Some(Commands {
                first: held.item(),
                rest: Vec::new(),
            }),
            (commands, None) => commands,
        };
        ActivityList::new(self.activity_tab, self.subagent_rows(), commands)
            .placed(stored, entry.name())
    }

    /// Moves [2]'s cursor to the spot `to` picks from its place and the
    /// last place.
    pub fn point_at_row(&mut self, to: impl FnOnce(usize, usize) -> usize) {
        let row = {
            let list = self.activity_list();
            let spot = list.moved(to);
            self.selected_entry()
                .map_or(ActivityRow::Main, |entry| spot.row(entry.name()))
        };
        self.point_at(row);
    }

    /// Points [2]'s cursor at `row`.
    pub fn point_at(&mut self, row: ActivityRow) {
        if let ActivityRow::Subagent { by, id } = &row {
            self.track(by).subagents.entry(id.clone()).or_default();
        }
        if let Some(stored) = self.panel.activity_row_mut() {
            *stored = row;
        }
        self.hold_activity_row();
    }

    /// Points [0] at the subagent `id`, as [2]'s cursor on it would, from
    /// the activity at `spot`. `Esc` comes back to the activity.
    pub fn open_subagent(&mut self, spot: ActivitySpot, id: &AgentId) -> Result<(), Missing> {
        if !self.subagent_rows().iter().any(|(listed, _)| *listed == id) {
            return Err(Missing::Subagent);
        }
        let by = spot.agent.clone();
        self.panel = Panel::Main(
            Origin::Activity {
                offset: spot.offset,
                row: ActivityRow::Subagent {
                    by: by.clone(),
                    id: id.clone(),
                },
            },
            Some(spot),
        );
        self.track(&by).subagents.entry(id.clone()).or_default();
        self.hold_activity_row();
        Ok(())
    }

    /// The subagent [2]'s cursor is on, while [2] is focused.
    pub fn subagent_selected(&self) -> Option<(SessionName, AgentId)> {
        let Spot::Subagent(id) = self.activity_list().cursor() else {
            return None;
        };
        Some((self.selected_entry()?.name().clone(), id.clone()))
    }

    /// What the main view reads: the file under [3]'s cursor or the row
    /// under [2]'s, unless the keys are going to the agent.
    pub fn hover(&self) -> Option<Hover> {
        if matches!(self.focus(), Focus::Agent(_)) {
            return None;
        }
        match self.panel.list() {
            Listed::Agents => match self.subject() {
                Some(Cursor::Repo(key)) => Some(Hover::Repo(key.clone())),
                _ => self.elsewhere_activity(),
            },
            Listed::Changes { .. } => self.changes_hover().map(|(hover, _)| hover),
            Listed::Agent { .. } => {
                let entry = self.selected_entry()?;
                self.activity(entry.name())?;
                let name = entry.name().clone();
                match self.activity_list().selected_spot()? {
                    Spot::Subagent(id) => Some(Hover::Subagent(name, id.clone())),
                    Spot::Command(id) => Some(Hover::Command(name, id.clone())),
                    Spot::Main => Some(Hover::Activity(name)),
                }
            }
        }
    }

    /// The selected agent's activity, which [0] shows while its terminal is
    /// left to another window.
    fn elsewhere_activity(&self) -> Option<Hover> {
        let name = self.selected_entry()?.name();
        (self.pane.held_elsewhere() == Some(name)).then_some(())?;
        self.activity(name)?;
        Some(Hover::Activity(name.clone()))
    }

    /// The agent whose row shows the `⇄ … · ⏎ move here` banner: selected in
    /// [1] with [0] paused on it.
    pub fn moves_here(&self) -> Option<(&SessionName, &Windows)> {
        let selected = self.selected_entry()?.name();
        let held =
            matches!(self.panel, Panel::Agents) && self.pane.held_elsewhere() == Some(selected);
        held.then(|| self.company(selected).windows().map(|w| (selected, w)))
            .flatten()
    }

    /// How many subagents a live agent has running, if any.
    pub fn subagents(&self, entry: &Entry) -> Option<NonZeroUsize> {
        let EntryState::Live = entry.state() else {
            return None;
        };
        NonZeroUsize::new(self.activity(entry.name())?.running(self.clock.wall()))
    }

    /// Agents that need the user, in the order `a` visits them: blocked ones
    /// (asking or failed) before unseen ones, longest waiting first.
    pub fn needs_you(&self) -> Vec<SessionName> {
        let Some(snapshot) = self.snapshot() else {
            return Vec::new();
        };
        let mut waiting: Vec<_> = snapshot
            .entries()
            .filter(|(_, e)| self.own_session.as_ref() != Some(e.name()))
            .filter_map(|(_, e)| {
                self.status(e)
                    .urgency()
                    .map(|(urgency, since)| (urgency, since, e.name().clone()))
            })
            .collect();
        waiting.sort();
        waiting.into_iter().map(|(_, _, name)| name).collect()
    }

    /// The agents `a` would visit, by kind: needing the user, and not the
    /// one being typed into.
    pub fn attention(&self) -> Attention {
        let typing_into = match self.focus() {
            Focus::Agent(c) => Some(&c.name),
            Focus::Overlay(_) | Focus::Nav(_) => None,
        };
        let Some(snapshot) = self.snapshot() else {
            return Attention::default();
        };
        self.needs_you()
            .iter()
            .filter(|name| Some(*name) != typing_into)
            .fold(Attention::default(), |mut counts, name| {
                match snapshot.entry(name).map(|(_, e)| self.status(e)) {
                    Some(AgentStatus::Asking { .. }) => counts.asking += 1,
                    Some(AgentStatus::Failed { .. }) => counts.failed += 1,
                    Some(AgentStatus::Done { .. }) => counts.done += 1,
                    _ => {}
                }
                counts
            })
    }

    /// Re-checks the cursor after what it points at may have gone.
    pub fn revalidate(&mut self) {
        let repo = self.selected().map(|(r, _)| r.key().clone());
        self.reconcile(repo.as_ref());
    }

    pub fn focus(&self) -> Focus<'_> {
        match (&self.overlay, self.pane.connection()) {
            (Overlay::None, Some(c)) if c.mode == Mode::Agent => Focus::Agent(c),
            (Overlay::None, connection) => Focus::Nav(connection),
            (overlay, _) => Focus::Overlay(overlay),
        }
    }

    pub fn reach(&self, entry: &Entry) -> Reach {
        if self.own_session.as_ref() == Some(entry.name()) {
            return Reach::Own;
        }
        if let Some(underway) = self.underway(entry.name()) {
            return Reach::Busy(underway);
        }
        let starting = self.tracked(entry.name()).and_then(|t| t.starting.as_ref());
        let connected = self
            .pane
            .connection()
            .is_some_and(|c| &c.name == entry.name());
        let enter = match (entry.state(), starting) {
            (EntryState::Live, _)
            | (_, Some(Starting::Created(_) | Starting::Moved { .. } | Starting::Ran)) => {
                Enter::Attach
            }
            _ if connected => Enter::Attach,
            (_, Some(Starting::Asked(ticket))) => Enter::Await(*ticket),
            (EntryState::Exited(Revival::Restart(at)), None) => Enter::Restart(at),
            (EntryState::Exited(Revival::Resurrect), None) => Enter::Resurrect,
            (EntryState::Idle(at), None) => Enter::Start(at),
            (EntryState::Unhostable(why), None) => Enter::Refused(why),
        };
        Reach::Other {
            enter,
            kill: entry.running(self.own_session.as_ref()),
            remove: entry.removable().map(Box::new),
            restart: match (entry.presence(), entry.startable()) {
                (None, _) => Err(Unrestartable::NoSession),
                (Some(_), Err(why)) => Err(Unrestartable::Nowhere(why)),
                (Some(_), Ok(at)) => Ok(Box::new(at)),
            },
        }
    }

    /// Whether [1] lists `entry` on its own account.
    pub fn active(&self, entry: &Entry) -> bool {
        self.visibility.lists(entry)
    }

    /// Whether [1] lists `entry`: it's active, or it's what's selected, so
    /// the cursor never vanishes.
    pub fn shown(&self, entry: &Entry) -> bool {
        self.active(entry) || self.selects(entry)
    }

    fn selects(&self, entry: &Entry) -> bool {
        self.subject().and_then(Cursor::entry_name) == Some(entry.name())
    }

    /// What `repo` is a heading for in the agents tab, and whether the user
    /// closed it. `None` when it is one row there, which has nothing to close.
    fn group(&self, repo: &Repo) -> Option<(Group, Fold)> {
        let group = match (&self.view, self.sole(repo)) {
            (View::Overview, None) => repo.key().group(),
            (View::Overview, Some(_)) | (View::NeedsYou(_) | View::Focus | View::Pinned, _) => None,
        }?;
        let fold = if self.closed.contains(&group) {
            Fold::Closed
        } else {
            Fold::Open
        };
        Some((group, fold))
    }

    /// The group whose heading or row the cursor is on.
    pub fn selected_group(&self) -> Option<(Group, Fold)> {
        self.group(self.cursor()?.repo(self.snapshot()?)?)
    }

    /// Whether `repo` is a heading the user closed.
    pub fn put_away(&self, repo: &Repo) -> bool {
        matches!(self.group(repo), Some((_, Fold::Closed)))
    }

    /// The entry a repo is listed as, with no repo row: the only one [1]
    /// shows of it, when that is the main checkout, which goes by the repo's
    /// name. An agent alone in view keeps the repo row, which says whose it
    /// is, and so does a repo whose row the cursor is on. Agents with no repo
    /// are always under their heading.
    fn sole<'a>(&self, repo: &'a Repo) -> Option<&'a Entry> {
        if matches!(self.cursor(), Some(Cursor::Repo(key)) if key == repo.key()) {
            return None;
        }
        match repo.key() {
            RepoKey::NoRepo => return None,
            RepoKey::Root(_) | RepoKey::Orphan(_) => {}
        }
        let mut shown = repo.entries().iter().filter(|e| self.shown(e));
        let only = shown.next()?;
        let alone = shown.next().is_none();
        (alone && (only.is_main() || repo.entries().len() == 1)).then_some(only)
    }

    /// Why `.` changes nothing in the current tab, where it doesn't.
    pub fn unfiltered(&self) -> Option<&'static str> {
        match self.view {
            View::Pinned => Some("pinned lists every pin · . filters the repo and agents tabs"),
            View::NeedsYou(_) => {
                Some("the inbox lists every waiting agent · . filters the repo and agents tabs")
            }
            View::Focus => {
                let (repo, _) = self.selected()?;
                (*repo.key() == RepoKey::NoRepo)
                    .then_some("one-offs are always listed · . filters the repo and agents tabs")
            }
            View::Overview => None,
        }
    }

    /// How many entries the filter leaves out of the current tab: what `.`
    /// would add to it.
    pub fn hidden(&self) -> usize {
        let Some(snapshot) = self.snapshot() else {
            return 0;
        };
        let hidden = |entries: &[Entry]| entries.iter().filter(|e| !self.shown(e)).count();
        match self.view {
            View::Pinned | View::NeedsYou(_) => 0,
            View::Focus => self
                .selected()
                .map_or(0, |(repo, _)| hidden(repo.entries())),
            View::Overview => snapshot
                .repos()
                .iter()
                .filter(|r| !(self.put_away(r) && r.entries().iter().any(|e| self.shown(e))))
                .map(|r| hidden(r.entries()))
                .sum(),
        }
    }

    pub fn rows(&self) -> Vec<Row> {
        let Some(snapshot) = self.snapshot() else {
            return Vec::new();
        };
        let current = self.subject().and_then(|c| c.repo(snapshot)).map(Repo::key);
        match &self.view {
            View::NeedsYou(inbox) => inbox
                .rows()
                .iter()
                .filter(|name| snapshot.entry(name).is_some())
                .map(|name| Row::Entry {
                    name: name.clone(),
                    place: Placement::Inbox,
                })
                .collect(),
            View::Focus => current
                .and_then(|k| snapshot.repo(k))
                .map(|repo| self.focus_rows(repo))
                .unwrap_or_default(),
            View::Pinned => snapshot
                .pinned()
                .into_iter()
                .map(|(_, e)| Row::Entry {
                    name: e.name().clone(),
                    place: Placement::Pinned,
                })
                .collect(),
            View::Overview => self.overview_rows(snapshot, current),
        }
    }

    /// Overview: every repo, folded to fit, with an agent under its repo
    /// whatever its state.
    fn overview_rows(&self, snapshot: &Snapshot, current: Option<&RepoKey>) -> Vec<Row> {
        let mut rows = Vec::new();
        let repos = snapshot.repos();
        let listed = |e: &&Entry| self.shown(e);
        // Folds are worked out from the extent's worst case, so
        // agents changing state never open or close a repo.
        let sizes: Vec<usize> = repos
            .iter()
            .map(|r| match self.sole(r) {
                Some(_) => 0,
                None if self.put_away(r) => 0,
                None => r.entries().iter().filter(|e| self.shown(e)).count(),
            })
            .collect();
        let room = usize::from(self.areas.sidebar.height);
        let tallest = self.extent().rows;
        let folds = if tallest <= room {
            vec![Fold::Open; repos.len()]
        } else {
            let origin = current
                .and_then(|k| repos.iter().position(|r| r.key() == k))
                .map_or(0, |i| i + 1);
            let shut = tallest - sizes.iter().sum::<usize>();
            folds(&sizes, origin, room.saturating_sub(shut))
        };
        for (repo, fits) in repos.iter().zip(folds) {
            if let Some(only) = self.sole(repo) {
                rows.push(Row::Entry {
                    name: only.name().clone(),
                    place: Placement::Solo,
                });
                continue;
            }
            let selected = self.cursor() == Some(&Cursor::Repo(repo.key().clone()));
            if !selected && !repo.entries().iter().any(|e| listed(&e)) {
                continue;
            }
            let fold = if self.put_away(repo) {
                Fold::Closed
            } else {
                fits
            };
            rows.push(Row::Repo {
                key: repo.key().clone(),
                fold,
            });
            let follows = |e: &&Entry| match fold {
                Fold::Open => self.shown(e),
                Fold::Closed => self.selects(e),
            };
            rows.extend(repo.entries().iter().filter(follows).map(|e| Row::Entry {
                name: e.name().clone(),
                place: Placement::Nested,
            }));
        }
        rows
    }

    /// Focus: the repo's entries.
    fn focus_rows(&self, repo: &Repo) -> Vec<Row> {
        repo.entries()
            .iter()
            .filter(|e| self.shown(e))
            .map(|e| Row::Entry {
                name: e.name().clone(),
                place: Placement::Alone,
            })
            .collect()
    }

    /// The sidebar list at its tallest: Overview with every repo open but
    /// those the user closed, which take one row between them for the cursor
    /// to be on, and Needs you with every agent in it, since any may come to
    /// need you.
    pub fn extent(&self) -> Extent {
        let Some(snapshot) = self.snapshot() else {
            return Extent::default();
        };
        let (headers, cards): (usize, Vec<&Entry>) = match self.view {
            View::Focus => {
                let Some((repo, _)) = self.selected() else {
                    return Extent::default();
                };
                (
                    0,
                    repo.entries().iter().filter(|e| self.active(e)).collect(),
                )
            }
            View::Overview => {
                let repos = snapshot
                    .repos()
                    .iter()
                    .filter(|r| self.sole(r).is_none())
                    .filter(|r| r.entries().iter().any(|e| self.active(e)));
                let (closed, open): (Vec<_>, Vec<_>) = snapshot
                    .entries()
                    .filter(|(_, e)| self.active(e))
                    .partition(|(r, _)| self.put_away(r));
                let tallest = closed
                    .into_iter()
                    .max_by_key(|(_, e)| matches!(e.state(), EntryState::Live));
                (
                    repos.count(),
                    open.into_iter().chain(tallest).map(|(_, e)| e).collect(),
                )
            }
            View::Pinned => (0, snapshot.pinned().into_iter().map(|(_, e)| e).collect()),
            View::NeedsYou(_) => (
                0,
                snapshot
                    .entries()
                    .map(|(_, e)| e)
                    .filter(|e| self.own_session.as_ref() != Some(e.name()))
                    .collect(),
            ),
        };
        Extent {
            rows: headers + cards.len(),
            live: cards
                .iter()
                .filter(|e| matches!(e.state(), EntryState::Live))
                .count(),
        }
    }

    pub fn items(&self) -> Vec<Cursor> {
        self.rows().iter().map(Row::cursor).collect()
    }

    /// Replaces the snapshot, keeping the cursor on the same thing if it
    /// still exists and somewhere sensible if not.
    pub fn load(&mut self, snapshot: Snapshot) {
        let first = matches!(self.load, Load::Pending);
        self.snapshots += 1;
        self.follow_moves(&snapshot);
        let previous = self.selection().cloned();
        let previous_repo = previous.as_ref().and_then(|selection| {
            self.snapshot()
                .and_then(|s| selection.cursor().repo(s))
                .map(|r| r.key().clone())
        });
        self.load = Load::Ready {
            snapshot,
            selection: previous,
        };
        self.reconcile(previous_repo.as_ref());
        match self.follow.take() {
            Some(Follow::Started { name, ticket }) => self.follow_started(name, ticket),
            Some(Follow::Moved { name, ticket }) => self.follow_moved(name, ticket),
            Some(Follow::Restored(name)) if first => {
                let any_active = self
                    .snapshot()
                    .is_some_and(|s| s.entries().any(|(_, e)| self.active(e)));
                let here = self
                    .snapshot()
                    .and_then(|s| s.containing(&self.start_dir))
                    .filter(|(_, e)| !any_active || self.active(e))
                    .map(|(_, e)| e.name().clone());
                let cursor = match here {
                    Some(here) => self.entry_cursor(&here),
                    None => self
                        .snapshot()
                        .and_then(|s| s.entry(&name))
                        .filter(|(_, e)| !any_active || self.active(e))
                        .map(|_| Cursor::Entry(name)),
                };
                if let Some(cursor) = cursor {
                    self.set_cursor(cursor);
                    self.schedule_preview();
                }
            }
            Some(Follow::Repo { root, until }) => {
                let key = RepoKey::Root(root.clone());
                if self.snapshot().is_some_and(|s| s.repo(&key).is_some()) {
                    self.select_repo(&key);
                    self.schedule_preview();
                } else if self.snapshots < until {
                    self.follow = Some(Follow::Repo { root, until });
                }
            }
            Some(Follow::Restored(_)) | None => {}
        }
    }

    /// Hands what is kept of an agent that `snapshot` no longer lists where it
    /// was moved from to its new name, and has the selection follow it
    /// unless it already waits for something else.
    fn follow_moves(&mut self, snapshot: &Snapshot) {
        for moving in self.moves.all() {
            if snapshot.entry(&moving.from).is_some() {
                continue;
            }
            if self.follow.is_none()
                && self
                    .selected_entry()
                    .is_some_and(|e| *e.name() == moving.from)
            {
                self.follow = Some(Follow::Moved {
                    name: moving.to.clone(),
                    ticket: moving.ticket,
                });
            }
            if let View::NeedsYou(inbox) = &mut self.view {
                inbox.rename(&moving.from, &moving.to);
            }
            if let Some(kept) = self.agents.remove(&moving.from) {
                match self.agents.entry(moving.to.clone()) {
                    hash_map::Entry::Vacant(vacant) => {
                        vacant.insert(kept.moved());
                    }
                    hash_map::Entry::Occupied(mut held) => held.get_mut().take_written(kept),
                }
            }
        }
    }

    /// Selects what `ticket` started, or waits for a snapshot that shows it. A
    /// pane already on it is left alone, since a preview would drop the client
    /// it waits for.
    pub fn follow_started(&mut self, name: Option<SessionName>, ticket: Ticket) {
        match name.as_ref().and_then(|name| self.entry_cursor(name)) {
            Some(cursor) => {
                self.set_cursor(cursor);
                if self.pane.session() == name.as_ref() {
                    self.preview_at = None;
                } else {
                    self.schedule_preview();
                }
            }
            None => self.follow = Some(Follow::Started { name, ticket }),
        }
    }

    /// Selects the row a move gave the selected agent, once the tab lists it,
    /// so the tab stays.
    fn follow_moved(&mut self, name: SessionName, ticket: Ticket) {
        let cursor = self.entry_cursor(&name);
        if cursor.as_ref().is_some_and(|cursor| self.tab_lists(cursor)) {
            self.follow_started(Some(name), ticket);
        } else {
            self.follow = Some(Follow::Moved { name, ticket });
        }
    }

    /// Pinned lists only pins and Needs you only its rows. The other tabs
    /// have a row for anything.
    fn tab_lists(&self, cursor: &Cursor) -> bool {
        match (&self.view, cursor) {
            (View::Overview | View::Focus, _) => true,
            (View::Pinned | View::NeedsYou(_), Cursor::Repo(_)) => false,
            (View::Pinned, Cursor::Entry(name)) => self.pinned(name),
            (View::NeedsYou(inbox), Cursor::Entry(name)) => inbox.lists(name),
        }
    }

    /// A cursor on `name` if the snapshot shows it.
    fn entry_cursor(&self, name: &SessionName) -> Option<Cursor> {
        self.snapshot()?
            .entry(name)
            .map(|_| Cursor::Entry(name.clone()))
    }

    /// Keeps the selection on what it was if the tab lists it, or on the
    /// row it fell to if not. A tab listing nothing keeps what was selected
    /// while it still exists, and only the user selecting a row ends that.
    /// An agent that went from a group the user closed leaves the cursor on
    /// its heading, so no other row of it shows.
    fn reconcile(&mut self, previous_repo: Option<&RepoKey>) {
        let heading = previous_repo
            .and_then(|key| self.snapshot()?.repo(key))
            .filter(|repo| self.put_away(repo))
            .map(|repo| Cursor::Repo(repo.key().clone()));
        let view = &self.view;
        let start_dir = &self.start_dir;
        let visibility = self.visibility;
        let Load::Ready {
            snapshot,
            selection,
        } = &mut self.load
        else {
            return;
        };
        let listed = |e: &Entry| match view {
            View::Focus | View::Overview => true,
            View::Pinned => e.pin().is_some(),
            View::NeedsYou(inbox) => inbox.lists(e.name()),
        };
        let lists = |cursor: &Cursor| match cursor {
            Cursor::Repo(key) => {
                *view == View::Overview
                    && snapshot
                        .repo(key)
                        .is_some_and(|r| r.entries().iter().any(&listed))
            }
            Cursor::Entry(name) => snapshot.entry(name).is_some_and(|(_, e)| listed(e)),
        };
        match selection.take() {
            Some(Selection::Row(cursor) | Selection::Kept(cursor)) if lists(&cursor) => {
                *selection = Some(Selection::Row(cursor));
                return;
            }
            Some(Selection::Kept(cursor)) if cursor.repo(snapshot).is_some() => {
                *selection = Some(Selection::Kept(cursor));
                return;
            }
            taken => *selection = taken,
        }
        let previous = selection.as_ref().map(Selection::cursor);
        let entry_of = |e: &Entry| listed(e).then(|| Cursor::Entry(e.name().clone()));
        let fallback = match previous {
            Some(Cursor::Entry(name)) => snapshot.entry(name).and_then(|(_, e)| entry_of(e)),
            Some(Cursor::Repo(key)) => snapshot
                .repo(key)
                .and_then(|r| entry_of(lead(visibility, r))),
            None => None,
        };
        let fallback = fallback.or_else(|| match view {
            View::Pinned => snapshot.pinned().first().and_then(|(_, e)| entry_of(e)),
            View::NeedsYou(inbox) => inbox
                .rows()
                .iter()
                .find_map(|name| snapshot.entry(name))
                .and_then(|(_, e)| entry_of(e)),
            View::Focus | View::Overview => heading
                .or_else(|| {
                    previous_repo
                        .and_then(|k| snapshot.repo(k))
                        .and_then(|r| entry_of(lead(visibility, r)))
                })
                .or_else(|| {
                    snapshot
                        .containing(start_dir)
                        .filter(|(_, e)| visibility.lists(e))
                        .or_else(|| snapshot.entries().find(|(_, e)| visibility.lists(e)))
                        .or_else(|| snapshot.containing(start_dir))
                        .or_else(|| snapshot.entries().next())
                        .and_then(|(_, e)| entry_of(e))
                }),
        });
        let next = match (fallback, previous) {
            (Some(row), _) => Some(Selection::Row(row)),
            (None, Some(kept)) if kept.repo(snapshot).is_some() => {
                Some(Selection::Kept(kept.clone()))
            }
            (None, _) => None,
        };
        let shown = |s: Option<&Selection>| {
            s.map(Selection::cursor)
                .and_then(Cursor::entry_name)
                .cloned()
        };
        if shown(selection.as_ref()) != shown(next.as_ref()) {
            self.panel = Panel::Agents;
        }
        *selection = next;
        self.schedule_preview();
    }

    /// What `form` means against the current snapshot.
    pub fn derive(&self, form: &NewAgent) -> Derived {
        form.derive(
            self.snapshot(),
            self.catalogue(),
            self.own_session.as_ref(),
            &self.start_dir,
            self.home.as_deref(),
            self.name_limit,
        )
    }

    /// Whether `name` is a pinned agent in the snapshot.
    fn pinned(&self, name: &SessionName) -> bool {
        self.snapshot()
            .and_then(|s| s.entry(name))
            .is_some_and(|(_, e)| e.pin().is_some())
    }

    /// Moves the cursor. Repo rows only exist in Overview, so in Focus
    /// those become the entry they stand for. Pinned lists only pins and
    /// Needs you only its rows, so anything else moves the tab to
    /// Overview. Only a choice of the user's calls this with an agent the
    /// tab doesn't list, since neither tab drops a row as agents change.
    pub fn set_cursor(&mut self, next: Cursor) {
        self.displaced = None;
        if !self.tab_lists(&next) {
            self.view = View::Overview;
        }
        let next = match (&self.view, next) {
            (View::Focus, Cursor::Repo(key)) => match self.snapshot().and_then(|s| s.repo(&key)) {
                Some(repo) => Cursor::Entry(lead(self.visibility, repo).name().clone()),
                None => return,
            },
            (_, next) => next,
        };
        let Load::Ready { selection, .. } = &mut self.load else {
            return;
        };
        let moved = selection.as_ref().map(Selection::cursor) != Some(&next);
        let replaced = selection.replace(Selection::Row(next.clone()));
        if !moved {
            return;
        }
        if replaced
            .as_ref()
            .map(Selection::cursor)
            .and_then(Cursor::entry_name)
            != next.entry_name()
        {
            self.panel = Panel::Agents;
            if let Some(tracked) = next.entry_name().and_then(|n| self.agents.get_mut(n)) {
                tracked.unreported = tracked.unreported.next();
            }
        }
        self.schedule_preview();
    }

    /// Every checkout may have changed while the terminal was handed to a
    /// program, which fires no hook.
    pub fn suspect_unreported_changes(&mut self) {
        for tracked in self.agents.values_mut() {
            tracked.unreported = tracked.unreported.next();
        }
    }

    pub fn schedule_preview(&mut self) {
        self.preview_at = Some(self.clock.mono() + PREVIEW_DEBOUNCE);
    }

    /// Moves the selection `delta` rows, past the ends as `wrap` says.
    pub fn move_cursor_by(&mut self, delta: isize, wrap: Wrap) {
        let items = self.items();
        if items.is_empty() {
            return;
        }
        let last = items.len() - 1;
        let current = self
            .cursor()
            .and_then(|c| items.iter().position(|i| i == c));
        let next = match (current, wrap) {
            (None, _) if delta < 0 => last,
            (None, _) => 0,
            (Some(current), Wrap::Around) => current
                .checked_add_signed(delta)
                .map_or(last, |n| n % items.len()),
            (Some(current), Wrap::Clamp) => current.saturating_add_signed(delta).min(last),
        };
        self.set_cursor(items[next].clone());
    }

    pub fn move_to_edge(&mut self, edge: Edge) {
        let items = self.items();
        let target = match edge {
            Edge::First => items.first(),
            Edge::Last => items.last(),
        };
        if let Some(target) = target.cloned() {
            self.set_cursor(target);
        }
    }

    pub fn jump_repo(&mut self, delta: isize) {
        let Some(snapshot) = self.snapshot() else {
            return;
        };
        let here = self.subject().and_then(|c| c.repo(snapshot)).map(Repo::key);
        let repos: Vec<&Repo> = snapshot
            .repos()
            .iter()
            .filter(|r| Some(r.key()) == here || r.entries().iter().any(|e| self.active(e)))
            .collect();
        if repos.is_empty() {
            return;
        }
        let current = here
            .and_then(|key| repos.iter().position(|x| x.key() == key))
            .unwrap_or(0);
        let next = current
            .checked_add_signed(delta)
            .map_or(repos.len() - 1, |n| n % repos.len());
        let key = repos[next].key().clone();
        self.select_repo(&key);
    }

    /// Selects a repo, in the repo tab when the Pinned or Needs you tab is
    /// showing.
    pub fn select_repo(&mut self, key: &RepoKey) {
        let Some(repo) = self.snapshot().and_then(|s| s.repo(key)) else {
            return;
        };
        let cursor = match (&self.view, self.sole(repo)) {
            (View::Overview, None) => Cursor::Repo(key.clone()),
            (View::Overview, Some(_)) | (View::Focus | View::Pinned | View::NeedsYou(_), _) => {
                Cursor::Entry(lead(self.visibility, repo).name().clone())
            }
        };
        if matches!(self.view, View::Pinned | View::NeedsYou(_)) {
            self.view = View::Focus;
        }
        self.set_cursor(cursor);
    }

    #[cfg(test)]
    pub fn show_view(&mut self, tab: Tab) {
        while self.view.tab() != tab {
            self.cycle_view(Direction::Forward);
        }
    }

    /// Moves to the next or previous tab.
    pub fn cycle_view(&mut self, direction: Direction) {
        let tab = match direction {
            Direction::Forward => self.view.tab().next(),
            Direction::Back => self.view.tab().previous(),
        };
        self.open_tab(tab);
    }

    /// Shows the Needs you tab, listing who needs you afresh unless it is
    /// already showing.
    pub fn show_needs_you(&mut self) {
        match self.view {
            View::NeedsYou(_) => self.admit_arrivals(),
            View::Overview | View::Focus | View::Pinned => self.open_tab(Tab::NeedsYou),
        }
    }

    /// Opens `tab`, keeping the selected agent when the tab lists it. One
    /// that doesn't is remembered, so the next tab that lists it, or a full
    /// cycle, comes back to it.
    fn open_tab(&mut self, tab: Tab) {
        let remembered = self
            .displaced
            .take()
            .filter(|c| self.snapshot().and_then(|s| c.repo(s)).is_some());
        let wanted = remembered.or_else(|| self.subject().cloned());
        let repo = self.selected().map(|(r, _)| r.key().clone());
        self.view = match tab {
            Tab::NeedsYou => View::NeedsYou(Inbox::taken(self.needs_you())),
            Tab::Overview => View::Overview,
            Tab::Focus => View::Focus,
            Tab::Pinned => View::Pinned,
        };
        if let Load::Ready { selection, .. } = &mut self.load {
            *selection = wanted.clone().map(Selection::Row);
        }
        self.reconcile(repo.as_ref());
        self.schedule_preview();
        if self.subject().and_then(Cursor::entry_name)
            != wanted.as_ref().and_then(Cursor::entry_name)
        {
            self.displaced = wanted;
        }
    }

    /// Lists in the Needs you tab whoever has come to need you since it
    /// was last looked at, after the rows it has.
    fn admit_arrivals(&mut self) {
        let waiting = self.needs_you();
        if let (View::NeedsYou(inbox), Load::Ready { snapshot, .. }) = (&mut self.view, &self.load)
        {
            inbox.admit(waiting, snapshot, &self.moves);
            self.reconcile(None);
        }
    }

    /// What the status bar shows: the latest status, or else how the restarts
    /// in flight are going.
    pub fn shown_status(&self) -> Option<(String, StatusKind)> {
        match (&self.status, &self.restarts) {
            (Some(status), _) => Some((status.text.clone(), status.kind)),
            (None, Some(batch)) if !batch.is_done() => {
                Some((batch.progress(self), StatusKind::Info))
            }
            (None, _) => None,
        }
    }

    /// How to name an agent to the user, by its name once it isn't listed.
    pub fn called(&self, name: &SessionName) -> Mention {
        let listed = self.snapshot().and_then(|s| s.entry(name));
        Mention::of(listed.map_or(Called::Name(name), |(_, entry)| entry.called()))
    }

    pub fn sentence(&self, sentence: &Sentence) -> String {
        sentence.says(|name| self.called(name).to_string())
    }

    pub fn restarting(&self, name: &SessionName) -> bool {
        self.restarts
            .as_ref()
            .is_some_and(|batch| batch.restarting(name))
    }

    pub fn underway(&self, name: &SessionName) -> Option<Underway> {
        if self.restarting(name) {
            Some(Underway::Restarting)
        } else if self.moves.names().any(|moving| moving == name) {
            Some(Underway::Moving)
        } else {
            None
        }
    }

    /// Says why nothing was done to `name`.
    pub fn say_busy(&mut self, name: &SessionName, underway: Underway) {
        let called = self.called(name);
        self.info(format!("{called} is {}", underway.says()));
    }

    /// What to say while quitting waits for what is in flight.
    pub fn finishing(&self) -> Option<String> {
        let restarts = self.restarts.as_ref();
        let restart = restarts.and_then(|batch| batch.finishing(self));
        let said: Vec<String> = [restart, self.moves.finishing()]
            .into_iter()
            .flatten()
            .collect();
        (!said.is_empty()).then(|| said.join(" · "))
    }

    pub fn info(&mut self, text: impl Into<String>) {
        self.status = Some(Status {
            text: text.into(),
            kind: StatusKind::Info,
            at: self.clock.mono(),
        });
    }

    pub fn warn(&mut self, text: impl Into<String>) {
        self.status = Some(Status {
            text: text.into(),
            kind: StatusKind::Warning,
            at: self.clock.mono(),
        });
    }

    pub fn failed(&mut self, why: &Cause) {
        self.error(why.says(self));
    }

    pub fn error(&mut self, text: impl std::fmt::Display) {
        self.status = Some(Status {
            text: text.to_string(),
            kind: StatusKind::Error,
            at: self.clock.mono(),
        });
    }

    /// Switcher order: the previous agent first (alt-tab), then pins, then
    /// the rest by recency, then everything else, live first.
    pub fn switcher_items(&self) -> Vec<(&Repo, &Entry)> {
        let Some(snapshot) = self.snapshot() else {
            return Vec::new();
        };
        let current = self.pane.session();
        let recent: Vec<_> = self
            .mru
            .iter()
            .filter(|n| Some(*n) != current)
            .filter_map(|n| snapshot.entry(n))
            .collect();
        let mut rest: Vec<_> = snapshot
            .entries()
            .filter(|(_, e)| self.reach(e) != Reach::Own)
            .collect();
        rest.sort_by_cached_key(|(_, e)| {
            (e.presence().is_none(), e.name().as_str().to_lowercase())
        });
        let mut ordered: Vec<(&Repo, &Entry)> = Vec::new();
        let candidates = recent
            .first()
            .copied()
            .into_iter()
            .chain(snapshot.pinned())
            .chain(recent)
            .chain(rest);
        for item in candidates.filter(|(_, e)| self.reach(e) != Reach::Own) {
            if !ordered.iter().any(|(_, e)| e.name() == item.1.name()) {
                ordered.push(item);
            }
        }
        ordered
    }
}

/// Case-insensitive subsequence match. Returns matched byte offsets.
pub fn fuzzy_match(query: &str, text: &str) -> Option<Vec<usize>> {
    let mut indices = Vec::new();
    let mut chars = text
        .char_indices()
        .map(|(i, c)| (i, c.to_ascii_lowercase()));
    for q in query.chars().map(|c| c.to_ascii_lowercase()) {
        let (i, _) = chars.by_ref().find(|(_, c)| *c == q)?;
        indices.push(i);
    }
    Some(indices)
}

/// A field of the new-agent form.
/// Whether the new-agent form includes the harness field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessFields {
    Included,
    Omitted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Task,
    Name,
    Repo,
    Harness,
}

impl Field {
    pub fn next_for(self, fields: HarnessFields) -> Self {
        match (self, fields) {
            (Self::Task, _) => Self::Name,
            (Self::Name, _) => Self::Repo,
            (Self::Repo, HarnessFields::Included) => Self::Harness,
            (Self::Repo, HarnessFields::Omitted) | (Self::Harness, _) => Self::Task,
        }
    }

    pub fn previous_for(self, fields: HarnessFields) -> Self {
        match (self, fields) {
            (Self::Task, HarnessFields::Included) => Self::Harness,
            (Self::Task, HarnessFields::Omitted) | (Self::Harness, _) => Self::Repo,
            (Self::Name, _) => Self::Task,
            (Self::Repo, _) => Self::Name,
        }
    }
}

/// Where a new agent's worktree comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoChoice {
    Known(RepoRoot),
    /// A typed path, resolved to its repo by the worker.
    Path(PathBuf),
}

/// What the repo field currently resolves to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoInput {
    /// Nothing typed or chosen: the repo selected when the form opened.
    Default(Option<RepoRoot>),
    /// A typed path whose directory the worker hasn't been heard on yet.
    Checking(PathBuf),
    /// A typed path to a directory, absolute.
    Path(PathBuf),
    /// A typed path to nothing.
    Missing(PathBuf),
    /// The repo chosen for what is typed, or None while nothing matches.
    Search(Option<RepoRoot>),
    /// `~user/...`, which isn't supported.
    Unsupported,
}

impl RepoInput {
    /// A typed `path`, as far as `checked` says whether it is a directory.
    fn typed(path: PathBuf, checked: &DirCheck) -> Self {
        match checked {
            DirCheck::Answered { path: of, found } if *of == path => match found {
                Found::Dir => Self::Path(path),
                Found::Nothing => Self::Missing(path),
            },
            DirCheck::Unasked | DirCheck::Asked(_) | DirCheck::Answered { .. } => {
                Self::Checking(path)
            }
        }
    }

    /// Why this input names no repo: still being looked at, or nothing.
    fn blocked(&self) -> Blocked {
        match self {
            Self::Checking(_) => Blocked::Checking,
            Self::Default(_)
            | Self::Path(_)
            | Self::Missing(_)
            | Self::Search(_)
            | Self::Unsupported => Blocked::NoRepo,
        }
    }

    pub fn choice(&self) -> Option<RepoChoice> {
        match self {
            Self::Default(root) | Self::Search(root) => root.clone().map(RepoChoice::Known),
            Self::Path(path) => Some(RepoChoice::Path(path.clone())),
            Self::Checking(_) | Self::Missing(_) | Self::Unsupported => None,
        }
    }
}

/// What ⏎ would do with the typed name, decided once per edit or refresh so
/// what the form shows is what submitting does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NameCheck {
    Empty,
    TooLong {
        over: std::num::NonZeroUsize,
        limit: usize,
    },
    Invalid(String),
    /// The session the TUI runs in.
    Own,
    /// A repo's main checkout without a session. Start it from the list.
    MainCheckout(AgentName),
    /// Something listed has the name in another case.
    OtherCase(SessionName),
    /// Running: ⏎ shows it and types the task in.
    Live {
        name: AgentName,
    },
    /// Exited: ⏎ resurrects it, which can't carry a task.
    Exited {
        name: AgentName,
    },
    /// An agent worktree or folder with no session: ⏎ starts it with the task.
    Idle {
        name: AgentName,
        at: Startable,
    },
    Free(AgentName),
}

impl NameCheck {
    fn of(
        text: &str,
        limit: NameLimit,
        snapshot: Option<&Snapshot>,
        own: Option<&SessionName>,
    ) -> Self {
        use agent_core::model::EntryKind;
        if text.is_empty() {
            return Self::Empty;
        }
        let Ok(name) = text.parse::<AgentName>() else {
            let bad = invalid_chars(text)
                .into_iter()
                .next()
                .map_or(' ', |(_, c)| c);
            return Self::Invalid(format!("'{bad}' not allowed: letters, digits, . - _"));
        };
        let host = match limit.admit(name.session()) {
            Ok(host) => host,
            Err(NameError::TooLong { over, limit, .. }) => {
                return Self::TooLong { over, limit };
            }
            Err(other) => return Self::Invalid(other.to_string()),
        };
        let session = host.session();
        if own == Some(session) {
            return Self::Own;
        }
        let Some((_, entry)) = snapshot.and_then(|s| s.entry(session)) else {
            let namesake = snapshot.and_then(|s| s.namesake(name.as_str()));
            return match namesake {
                Some(other) => Self::OtherCase(other.name().clone()),
                None => Self::Free(name),
            };
        };
        match (entry.kind(), entry.state()) {
            (_, EntryState::Live) => Self::Live { name },
            (_, EntryState::Exited(Revival::Resurrect)) => Self::Exited { name },
            (
                EntryKind::Agent { .. } | EntryKind::NoRepo { .. },
                EntryState::Idle(at) | EntryState::Exited(Revival::Restart(at)),
            ) => Self::Idle { name, at },
            (
                EntryKind::Main { .. } | EntryKind::Adopted { .. } | EntryKind::Orphan { .. },
                EntryState::Exited(Revival::Restart(_)) | EntryState::Idle(_),
            ) => Self::MainCheckout(name),
            (_, EntryState::Unhostable(why)) => Self::Invalid(why.to_string()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    First,
    Last,
}

/// Where the new-agent form is with its submission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    Editing,
    /// Waiting for `launch`'s result, which activates the agent. The form
    /// shows `launch` as it was submitted, whatever refreshes say since.
    Submitting {
        ticket: Ticket,
        launch: Launchable,
    },
}

/// What ⏎ in the form does, decided in `refresh` from the name check, the
/// prompt and the repo, so the form shows exactly what submitting does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Submission {
    Ready(Launchable),
    Blocked(Blocked),
}

/// Something the form can launch, carried out as decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Launchable {
    Create {
        name: AgentName,
        repo: RepoChoice,
        task: Option<Prompt>,
    },
    /// [`Self::Create`], for an agent that goes on from `from`.
    Continue {
        name: AgentName,
        repo: RepoChoice,
        task: Option<Prompt>,
        from: Predecessor,
    },
    /// Running: attach, typing the prompt in if there is one.
    Attach {
        name: AgentName,
        task: Option<Prompt>,
    },
    /// Exited: resurrect it. A prompt can't be typed into a dead session.
    Resurrect(AgentName),
    /// An idle worktree: start it with the prompt.
    Start { at: Startable, task: Option<Prompt> },
    /// A branch or pull request to review: its worktree is created or
    /// found by the branch, so the agent reached may be named otherwise.
    Checkout {
        name: AgentName,
        naming: CheckoutNaming,
        repo: RepoChoice,
        target: Checkout,
    },
}

/// Who names a checkout's agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckoutNaming {
    /// The form: the name typed, or suggested from what it knew.
    Form,
    /// The launch, from the pull request's branch it looks up anyway: the
    /// form's `pr-N` only stood in while GitHub hadn't said.
    Branch,
}

impl Launchable {
    pub fn session(&self) -> SessionName {
        match self {
            Self::Create { name, .. }
            | Self::Continue { name, .. }
            | Self::Attach { name, .. }
            | Self::Resurrect(name)
            | Self::Checkout { name, .. } => name.session(),
            Self::Start { at, .. } => at.name(),
        }
    }

    /// What ⏎ does, as a verb.
    pub fn verb(&self) -> &'static str {
        match self {
            Self::Create { .. } | Self::Continue { .. } => "create",
            Self::Attach { task: Some(_), .. } => "attach + send",
            Self::Attach { task: None, .. } => "attach",
            Self::Resurrect(_) => "resurrect",
            Self::Start { .. } => "start",
            Self::Checkout { .. } => "check out",
        }
    }

    /// What's happening while it runs.
    pub fn progress(&self) -> &'static str {
        match self {
            Self::Create { .. } | Self::Continue { .. } => "creating",
            Self::Attach { .. } => "attaching to",
            Self::Resurrect(_) => "resurrecting",
            Self::Start { .. } => "starting",
            Self::Checkout { .. } => "checking out",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Blocked {
    /// The name check says why.
    Name,
    /// No name is typed, and what the form names an agent after gives none.
    NoName,
    /// Nothing is typed in the first field to go by.
    Empty(FirstField),
    Prompt(String),
    /// Not a branch name or a pull request link.
    Target(String),
    /// The name is an agent on another branch (`None`: a detached HEAD),
    /// so the checkout can't attach to it.
    OnAnotherBranch(Option<BranchName>),
    /// The name is an agent in another repo, whose branches are its own.
    InAnotherRepo(RepoKey),
    NoRepo,
    /// The typed repo path is still being looked at.
    Checking,
    /// Exited, with a prompt that couldn't be delivered.
    ExitedWithPrompt,
    /// The name is an agent's, and only a new one can continue another.
    NotNew,
}

impl Blocked {
    /// Why ⏎ didn't submit, unless the form already shows it.
    pub fn reason(&self) -> Option<String> {
        match self {
            Self::Name
            | Self::Empty(FirstField::Prompt)
            | Self::OnAnotherBranch(_)
            | Self::InAnotherRepo(_)
            | Self::NoRepo
            | Self::NotNew => None,
            Self::Empty(FirstField::Target) => Some("type a branch, or a GitHub PR link".into()),
            Self::NoName => Some("type a name".into()),
            Self::Prompt(why) => Some(format!("prompt: {why}")),
            Self::Target(why) => Some(why.clone()),
            Self::Checking => Some("still looking for that directory".into()),
            Self::ExitedWithPrompt => Some(
                "it exited, so the prompt can't be typed in. Clear it to resurrect, then send it"
                    .into(),
            ),
        }
    }
}

impl Submission {
    /// Whether what the form names is there already, so the repo isn't used.
    pub fn goes_to_existing(&self) -> bool {
        matches!(
            self,
            Self::Ready(
                Launchable::Attach { .. } | Launchable::Resurrect(_) | Launchable::Start { .. }
            ) | Self::Blocked(Blocked::ExitedWithPrompt)
        )
    }

    /// A checkout needs a target and a repo. A name that already exists
    /// is still a checkout when its agent is on the branch (the worker
    /// attaches), and refused here when the snapshot shows it isn't. For a
    /// pull request the branch is only known once the forge answers.
    fn checkout(
        check: &NameCheck,
        naming: CheckoutNaming,
        target: &str,
        repo: &RepoInput,
        snapshot: Option<&Snapshot>,
    ) -> Self {
        let target = match target.trim() {
            "" => return Self::missing(repo, Blocked::Empty(FirstField::Target)),
            text => match text.parse::<Checkout>() {
                Ok(target) => target,
                Err(why) => return Self::Blocked(Blocked::Target(why.to_string())),
            },
        };
        let name = match check {
            NameCheck::Free(name) => name,
            NameCheck::Live { name, .. }
            | NameCheck::Exited { name, .. }
            | NameCheck::Idle { name, .. } => {
                let existing = snapshot.and_then(|s| s.entry(&name.session()));
                let chosen = match repo.choice() {
                    Some(RepoChoice::Known(root)) => Some(root),
                    Some(RepoChoice::Path(_)) | None => None,
                };
                if let (Some((in_repo, _)), Some(chosen)) = (existing, chosen)
                    && in_repo.key().root() != Some(&chosen)
                {
                    return Self::Blocked(Blocked::InAnotherRepo(in_repo.key().clone()));
                }
                let head = existing.and_then(|(_, e)| e.head());
                if let (Checkout::Branch(branch), Some(head)) = (&target, head)
                    && head.branch() != Some(branch)
                {
                    return Self::Blocked(Blocked::OnAnotherBranch(head.branch().cloned()));
                }
                name
            }
            NameCheck::Empty => return Self::missing(repo, Blocked::NoName),
            NameCheck::TooLong { .. }
            | NameCheck::Invalid(_)
            | NameCheck::Own
            | NameCheck::MainCheckout(_)
            | NameCheck::OtherCase(_) => return Self::Blocked(Blocked::Name),
        };
        match repo.choice() {
            Some(repo) => Self::Ready(Launchable::Checkout {
                name: name.clone(),
                naming,
                repo,
                target,
            }),
            None => Self::Blocked(repo.blocked()),
        }
    }

    /// Blocked by the repo, and by `what` once there is one.
    fn missing(repo: &RepoInput, what: Blocked) -> Self {
        Self::Blocked(repo.choice().map_or_else(|| repo.blocked(), |_| what))
    }

    fn typed_prompt(task: &str) -> Result<Option<Prompt>, String> {
        match task.trim() {
            "" => Ok(None),
            _ => task.parse::<Prompt>().map(Some).map_err(|e| e.to_string()),
        }
    }

    /// A new agent that goes on from `from`, under a name no agent has.
    fn continuing(check: &NameCheck, task: &str, repo: &RepoInput, from: &Predecessor) -> Self {
        let task = match Self::typed_prompt(task) {
            Ok(task) => task,
            Err(why) => return Self::Blocked(Blocked::Prompt(why)),
        };
        match check {
            NameCheck::Free(name) => match repo.choice() {
                Some(repo) => Self::Ready(Launchable::Continue {
                    name: name.clone(),
                    repo,
                    task,
                    from: from.clone(),
                }),
                None => Self::Blocked(repo.blocked()),
            },
            NameCheck::Live { .. } | NameCheck::Exited { .. } | NameCheck::Idle { .. } => {
                Self::Blocked(Blocked::NotNew)
            }
            NameCheck::Empty => Self::missing(repo, Blocked::NoName),
            NameCheck::TooLong { .. }
            | NameCheck::Invalid(_)
            | NameCheck::Own
            | NameCheck::MainCheckout(_)
            | NameCheck::OtherCase(_) => Self::Blocked(Blocked::Name),
        }
    }

    fn of(check: &NameCheck, task: &str, repo: &RepoInput) -> Self {
        match (check, Self::typed_prompt(task)) {
            (_, Err(why)) => Self::Blocked(Blocked::Prompt(why)),
            (NameCheck::Free(name), Ok(task)) => match repo.choice() {
                Some(repo) => Self::Ready(Launchable::Create {
                    name: name.clone(),
                    repo,
                    task,
                }),
                None => Self::Blocked(repo.blocked()),
            },
            (NameCheck::Live { name, .. }, Ok(task)) => Self::Ready(Launchable::Attach {
                name: name.clone(),
                task,
            }),
            (NameCheck::Exited { .. }, Ok(Some(_))) => Self::Blocked(Blocked::ExitedWithPrompt),
            (NameCheck::Exited { name, .. }, Ok(None)) => {
                Self::Ready(Launchable::Resurrect(name.clone()))
            }
            (NameCheck::Idle { at, .. }, Ok(task)) => Self::Ready(Launchable::Start {
                at: at.clone(),
                task,
            }),
            (NameCheck::Empty, Ok(None)) => Self::missing(repo, Blocked::Empty(FirstField::Prompt)),
            (NameCheck::Empty, Ok(Some(_))) => Self::missing(repo, Blocked::NoName),
            (
                NameCheck::TooLong { .. }
                | NameCheck::Invalid(_)
                | NameCheck::Own
                | NameCheck::MainCheckout(_)
                | NameCheck::OtherCase(_),
                Ok(_),
            ) => Self::Blocked(Blocked::Name),
        }
    }
}

/// Where the suggested name came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NameSource {
    Link,
    PullRequest(PrBranch),
    Words,
    /// The words of the task of the agent it continues.
    Task,
    Model,
    Branch,
    /// The agent a submit of the form made and couldn't start.
    Made,
}

/// The name used when none is typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameSuggestion {
    pub name: String,
    pub source: NameSource,
}

/// How far the form has got finding a linked pull request's branch,
/// which names the agent `pr-N-<branch>` once found and `pr-N` until then.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrBranch {
    Asking,
    Found,
    Failed(Cause),
}

/// Asking GitHub for the branch of the pull request the form links. Each
/// state names its pull request, so one for a link since edited away is
/// never read as the current link's.
#[derive(Debug, Clone, Default)]
pub enum HeadLookup {
    #[default]
    Unasked,
    Asking {
        pr: PullRequest,
        ticket: Ticket,
    },
    Found {
        pr: PullRequest,
        head: agent_core::ports::PullRequestHead,
    },
    Failed {
        pr: PullRequest,
        why: Cause,
    },
}

impl HeadLookup {
    pub fn pull_request(&self) -> Option<&PullRequest> {
        match self {
            Self::Unasked => None,
            Self::Asking { pr, .. } | Self::Found { pr, .. } | Self::Failed { pr, .. } => Some(pr),
        }
    }

    /// GitHub answered the lookup `ticket` asked. Kept only if it is still
    /// the one being waited for.
    pub fn answered(
        &mut self,
        ticket: Ticket,
        result: Result<agent_core::ports::PullRequestHead, Cause>,
    ) {
        let Self::Asking { pr, ticket: asked } = self else {
            return;
        };
        if *asked != ticket {
            return;
        }
        let pr = pr.clone();
        *self = match result {
            Ok(head) => Self::Found { pr, head },
            Err(why) => Self::Failed { pr, why },
        };
    }

    /// The name for `pr`, given its `stub` name `pr-N`, from what this
    /// lookup found if it is about `pr`.
    fn name(&self, pr: &PullRequest, stub: AgentName, limit: NameLimit) -> (AgentName, PrBranch) {
        match self {
            Self::Found { pr: p, head } if p == pr => {
                match agent_core::naming::for_pull_request(pr.number, &head.branch, limit) {
                    Some(name) => (name, PrBranch::Found),
                    None => (stub, PrBranch::Found),
                }
            }
            Self::Failed { pr: p, why } if p == pr => (stub, PrBranch::Failed(why.clone())),
            Self::Unasked | Self::Asking { .. } | Self::Found { .. } | Self::Failed { .. } => {
                (stub, PrBranch::Asking)
            }
        }
    }
}

/// Which edit of the new-agent prompt a name suggestion answers, so a reply
/// to an older edit is dropped.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PromptEdit(u64);

impl PromptEdit {
    pub fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

/// Asking the harness's model for a name, debounced while the prompt is
/// being typed. `edit` identifies the prompt edit a reply belongs to.
#[derive(Debug, Clone, Default)]
pub struct Naming {
    pub edit: PromptEdit,
    pub state: NamingState,
}

#[derive(Debug, Clone, Default)]
pub enum NamingState {
    /// Nothing to ask: the prompt is short, linked, or not asked about yet.
    #[default]
    Idle,
    /// Ask once typing has paused until then.
    Due(Instant),
    Asking,
    /// The model's name for `prompt`.
    Answered {
        prompt: String,
        name: AgentName,
    },
}

/// What the form's first field is: a first prompt for a new agent, which can
/// continue one with no repo, or what to check out for review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormKind {
    New,
    Continue {
        from: Predecessor,
        /// The agent a submit of this form made and couldn't start.
        made: Option<AgentWorktree>,
    },
    Checkout,
}

/// What is typed in the form's first field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirstField {
    Prompt,
    Target,
}

impl FormKind {
    pub fn first_field(&self) -> FirstField {
        match self {
            Self::New | Self::Continue { .. } => FirstField::Prompt,
            Self::Checkout => FirstField::Target,
        }
    }
}

/// The new-agent form. `name` is what the user typed. When it's empty the
/// suggestion is used. `suggestion`, `check` and `repo_input` are derived
/// from the fields and the snapshot, and refreshed whenever either changes.
/// For a checkout, `task` holds the branch or pull request link.
#[derive(Debug, Clone)]
pub struct NewAgent {
    pub kind: FormKind,
    pub task: String,
    pub name: String,
    pub repo: PathField,
    pub default_repo: Option<RepoRoot>,
    pub harness: HarnessField,
    pub focus: Field,
    pub error: Option<Cause>,
    pub naming: Naming,
    pub head: HeadLookup,
    pub dir: DirCheck,
    pub phase: Phase,
}

/// What the worker has said about the directory the repo field's typed path
/// names, which only it may look at.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum DirCheck {
    #[default]
    Unasked,
    Asked(PathBuf),
    Answered {
        path: PathBuf,
        found: Found,
    },
}

/// What the worker found at a typed path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    Dir,
    Nothing,
}

impl DirCheck {
    /// Whether a reply for `path` is the one being waited for.
    pub fn awaits(&self, path: &Path) -> bool {
        matches!(self, Self::Asked(asked) if asked == path)
    }
}

/// What the form's fields mean against the current snapshot, worked out
/// whenever it's needed so it can't go stale. A suggestion never points at
/// an existing agent: it gets `-2`, `-3`… instead, so only a name the user
/// typed can attach to something.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Derived {
    pub suggestion: Option<NameSuggestion>,
    /// What ⏎ would name the agent: the typed name, or the suggestion.
    pub name: String,
    pub check: NameCheck,
    pub repo_input: RepoInput,
    /// What the first field names to check out, if it parses as one.
    pub target: Option<Checkout>,
    /// The first field mentions a GitHub link, which is live feedback
    /// worth giving even mid-word.
    pub link_pasted: bool,
    pub submission: Submission,
    pub repos: RepoRows,
}

/// The repos to choose from under the repo field, and which is chosen. None
/// where `↑↓` don't choose one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoRows {
    pub rows: Vec<RepoRoot>,
    pub at: Option<usize>,
}

impl RepoRows {
    fn of(matches: impl FnOnce() -> Vec<RepoRoot>, input: &RepoInput) -> Self {
        let (RepoInput::Default(chosen) | RepoInput::Search(chosen)) = input else {
            return Self::default();
        };
        let mut rows = matches();
        let at = chosen.as_ref().map(|chosen| place_of(&mut rows, chosen));
        Self { rows, at }
    }
}

impl NewAgent {
    pub fn new(kind: FormKind, default_repo: Option<RepoRoot>) -> Self {
        Self {
            kind,
            task: String::new(),
            name: String::new(),
            repo: PathField::default(),
            default_repo,
            harness: HarnessField::default(),
            focus: Field::Task,
            error: None,
            naming: Naming::default(),
            head: HeadLookup::default(),
            dir: DirCheck::default(),
            phase: Phase::Editing,
        }
    }

    /// The form for continuing `from` in `repo`.
    pub fn continuing(from: Predecessor, repo: RepoRoot, now: Instant, limit: NameLimit) -> Self {
        let mut form = Self::new(FormKind::Continue { from, made: None }, Some(repo));
        form.name_from_text(now, limit);
        form
    }

    /// Whether `⏎` takes the repo and goes on to the first field, which is
    /// still empty.
    pub fn enter_goes_on(&self, submission: &Submission) -> bool {
        self.focus == Field::Repo && matches!(submission, Submission::Blocked(Blocked::Empty(_)))
    }

    /// The text the agent is named after, and where a name from its words is
    /// said to come from.
    pub fn named_after(&self) -> (&str, NameSource) {
        match &self.kind {
            FormKind::New | FormKind::Checkout => (&self.task, NameSource::Words),
            FormKind::Continue { from, .. } => (
                from.title.as_ref().map_or("", Title::as_str),
                NameSource::Task,
            ),
        }
    }

    pub fn prompt_changed(&mut self, now: Instant, limit: NameLimit) {
        match self.kind {
            FormKind::New | FormKind::Checkout => self.name_from_text(now, limit),
            FormKind::Continue { .. } => {}
        }
    }

    /// Drops any model answer for the text it was named after before and, if
    /// that is prose worth naming, asks again once typing pauses.
    fn name_from_text(&mut self, now: Instant, limit: NameLimit) {
        self.naming.edit = self.naming.edit.next();
        let (text, _) = self.named_after();
        let source = agent_core::naming::suggest(text, limit).map(|s| s.source);
        let words = text.split_whitespace().count();
        self.naming.state = match (&self.kind, source) {
            (FormKind::Checkout, _)
            | (
                _,
                Some(agent_core::naming::Source::Link | agent_core::naming::Source::PullRequest(_)),
            ) => NamingState::Idle,
            _ if words < NAMING_MIN_WORDS => NamingState::Idle,
            _ => NamingState::Due(now + NAMING_DEBOUNCE),
        };
    }

    /// The model replied for `edit`. Kept only if the prompt hasn't
    /// changed since.
    pub fn model_named(&mut self, edit: PromptEdit, name: Option<AgentName>) {
        if edit != self.naming.edit {
            return;
        }
        self.naming.state = match name {
            Some(name) => NamingState::Answered {
                prompt: self.named_after().0.to_owned(),
                name,
            },
            None => NamingState::Idle,
        };
    }

    /// The pull request whose branch names the agent, if the first field
    /// links one and nothing else names it first.
    pub fn linked_pull_request(&self, limit: NameLimit) -> Option<PullRequest> {
        use agent_core::naming::Source;
        match &self.kind {
            FormKind::Checkout => match self.task.trim().parse() {
                Ok(Checkout::PullRequest(pr)) => Some(pr),
                Ok(Checkout::Branch(_)) | Err(_) => None,
            },
            FormKind::New | FormKind::Continue { .. } => {
                match agent_core::naming::suggest(self.named_after().0, limit)?.source {
                    Source::PullRequest(pr) => Some(pr),
                    Source::Link | Source::Words => None,
                }
            }
        }
    }

    pub fn derive(
        &self,
        snapshot: Option<&Snapshot>,
        catalogue: &[Searched],
        own: Option<&SessionName>,
        start_dir: &Path,
        home: Option<&Path>,
        limit: NameLimit,
    ) -> Derived {
        use agent_core::naming::for_checkout;
        let target = self.task.trim().parse::<Checkout>().ok();
        let suggestion = match &self.kind {
            FormKind::Checkout => target.as_ref().and_then(|target| {
                let stub = for_checkout(target, limit)?;
                let (name, source) = match target {
                    Checkout::Branch(_) => (stub, NameSource::Branch),
                    Checkout::PullRequest(pr) => {
                        let (name, found) = self.head.name(pr, stub, limit);
                        (name, NameSource::PullRequest(found))
                    }
                };
                Some(NameSuggestion {
                    name: name.to_string(),
                    source,
                })
            }),
            FormKind::Continue {
                made: Some(made), ..
            } => Some(NameSuggestion {
                name: made.name().to_string(),
                source: NameSource::Made,
            }),
            FormKind::New | FormKind::Continue { made: None, .. } => {
                self.suggest_from_text(snapshot, own, limit)
            }
        };
        let name = match (self.name.as_str(), &suggestion) {
            ("", Some(suggestion)) => suggestion.name.clone(),
            (typed, _) => typed.to_string(),
        };
        let check = NameCheck::of(&name, limit, snapshot, own);
        let mut repo_input = self.parse_repo(start_dir, home);
        // A pull request link names its repo, which wins over the selected
        // one while nothing is typed and exactly one repo has that name.
        if let (FormKind::Checkout, RepoInput::Default(_)) = (&self.kind, &repo_input)
            && let Some(Checkout::PullRequest(pr)) = &target
            && let Some(root) = named_repo(snapshot, catalogue, &pr.repo)
        {
            repo_input = RepoInput::Default(Some(root));
        }
        let submission = match &self.kind {
            FormKind::New => Submission::of(&check, &self.task, &repo_input),
            // The agent this form made is started as any other that exists.
            FormKind::Continue {
                made: Some(made), ..
            } if name == made.name().as_str() && is_listed(snapshot, made) => {
                Submission::of(&check, &self.task, &repo_input)
            }
            FormKind::Continue { from, .. } => {
                Submission::continuing(&check, &self.task, &repo_input, from)
            }
            FormKind::Checkout => {
                let naming = match (self.name.as_str(), &suggestion) {
                    (
                        "",
                        Some(NameSuggestion {
                            source: NameSource::PullRequest(PrBranch::Asking | PrBranch::Failed(_)),
                            ..
                        }),
                    ) => CheckoutNaming::Branch,
                    _ => CheckoutNaming::Form,
                };
                Submission::checkout(&check, naming, &self.task, &repo_input, snapshot)
            }
        };
        let choosing = self.focus == Field::Repo
            && matches!(self.phase, Phase::Editing)
            && !submission.goes_to_existing();
        let repos = if choosing {
            let matches = || repo_matches(snapshot, catalogue, self.repo.text().trim());
            RepoRows::of(matches, &repo_input)
        } else {
            RepoRows::default()
        };
        Derived {
            suggestion,
            name,
            check,
            repo_input,
            target,
            link_pasted: self.task.contains("github.com"),
            submission,
            repos,
        }
    }

    fn suggest_from_text(
        &self,
        snapshot: Option<&Snapshot>,
        own: Option<&SessionName>,
        limit: NameLimit,
    ) -> Option<NameSuggestion> {
        use agent_core::naming::{Source, Suggestion, suggest};
        let (text, words_of) = self.named_after();
        let local = suggest(text, limit);
        let answer = match &self.naming.state {
            NamingState::Answered { prompt, name } if prompt == text => Some(name),
            _ => None,
        };
        match (local, answer) {
            (
                Some(Suggestion {
                    name,
                    source: Source::Link,
                }),
                _,
            ) => Some((name, NameSource::Link)),
            (
                Some(Suggestion {
                    name,
                    source: Source::PullRequest(pr),
                }),
                _,
            ) => {
                let (name, found) = self.head.name(&pr, name, limit);
                Some((name, NameSource::PullRequest(found)))
            }
            (_, Some(name)) => Some((name.clone(), NameSource::Model)),
            (Some(words), None) => Some((words.name, words_of)),
            (None, None) => None,
        }
        .map(|(name, source)| NameSuggestion {
            name: free_name(&name, limit, snapshot, own),
            source,
        })
    }

    fn parse_repo(&self, start_dir: &Path, home: Option<&Path>) -> RepoInput {
        if let Some(chosen) = self.repo.chosen() {
            return RepoInput::Search(Some(chosen.clone()));
        }
        let text = self.repo.text().trim();
        if text.is_empty() {
            return RepoInput::Default(self.default_repo.clone());
        }
        match typed_path_from(text, start_dir, home) {
            Some(Typed::Path(path)) => RepoInput::typed(path, &self.dir),
            Some(Typed::Unsupported | Typed::NoHome) => RepoInput::Unsupported,
            None => RepoInput::Search(None),
        }
    }
}

/// What's left of `name` after `typed`, compared a character at a time
/// ignoring case, if it starts with that.
pub fn starting<'a>(name: &'a str, typed: &str) -> Option<&'a str> {
    let mut rest = name.chars();
    typed
        .chars()
        .all(|typed| rest.next().is_some_and(|c| same_letter(c, typed)))
        .then_some(rest.as_str())
}

pub fn same_letter(a: char, b: char) -> bool {
    a.to_lowercase().eq(b.to_lowercase())
}

/// `base`, or `base-2`, `base-3`… (trimmed to fit) if `base` is taken.
fn free_name(
    base: &AgentName,
    limit: NameLimit,
    snapshot: Option<&Snapshot>,
    own: Option<&SessionName>,
) -> String {
    let taken = |name: &str| {
        own.is_some_and(|own| own.as_str().eq_ignore_ascii_case(name))
            || snapshot.is_some_and(|snapshot| snapshot.namesake(name).is_some())
    };
    if !taken(base.as_str()) {
        return base.to_string();
    }
    (2..100)
        .map(|n| {
            let suffix = format!("-{n}");
            let room = limit.bytes().saturating_sub(suffix.len());
            let stem = &base.as_str()[..base.as_str().len().min(room)];
            format!("{}{suffix}", stem.trim_end_matches(['-', '.', '_']))
        })
        .find(|candidate| !taken(candidate))
        .unwrap_or_else(|| base.to_string())
}

/// Whether the agent of that name is the one in `made`.
fn is_listed(snapshot: Option<&Snapshot>, made: &AgentWorktree) -> bool {
    snapshot
        .and_then(|snapshot| snapshot.entry(&made.name().session()))
        .is_some_and(|(_, entry)| match entry.kind() {
            EntryKind::Agent { worktree, .. } => worktree.at() == made,
            _ => false,
        })
}

/// The one repo, listed or in the catalogue, called exactly `name`.
fn named_repo(snapshot: Option<&Snapshot>, catalogue: &[Searched], name: &str) -> Option<RepoRoot> {
    let listed = snapshot
        .into_iter()
        .flat_map(|s| s.repos().iter().filter_map(|r| r.key().root()));
    let mut named = listed
        .chain(unlisted(snapshot, catalogue))
        .filter(|root| root.name() == name);
    match (named.next(), named.next()) {
        (Some(root), None) => Some(root.clone()),
        _ => None,
    }
}

/// Repos matching `query` by name: the snapshot's, then the catalogue's
/// that aren't in it, prefix matches first.
pub fn repo_matches(
    snapshot: Option<&Snapshot>,
    catalogue: &[Searched],
    query: &str,
) -> Vec<RepoRoot> {
    let query_lower = query.to_lowercase();
    let mut matches: Vec<RepoRoot> = snapshot
        .map(|s| {
            s.repos()
                .iter()
                .filter_map(|r| r.key().root())
                .filter(|root| fuzzy_match(query, &root.name()).is_some())
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    matches.extend(
        unlisted(snapshot, catalogue)
            .filter(|root| fuzzy_match(query, &root.name()).is_some())
            .cloned(),
    );
    matches.sort_by_key(|root| match_rank(&root.name(), &query_lower));
    matches
}

/// How well a name answers a lowercased query: an exact match, then a
/// prefix, then any other match. Stable sorts keep ties in list order.
pub fn match_rank(name: &str, query_lower: &str) -> u8 {
    let name = name.to_lowercase();
    if name == query_lower {
        0
    } else if name.starts_with(query_lower) {
        1
    } else {
        2
    }
}

/// The catalogue's repos the snapshot doesn't have.
pub fn unlisted<'a>(
    snapshot: Option<&'a Snapshot>,
    catalogue: &'a [Searched],
) -> impl Iterator<Item = &'a RepoRoot> + 'a {
    by_name(catalogue).into_iter().filter(move |root| {
        snapshot.is_none_or(|s| s.repo(&RepoKey::Root((*root).clone())).is_none())
    })
}

/// Byte offsets and characters that make `name` invalid, for highlighting.
pub fn invalid_chars(name: &str) -> Vec<(usize, char)> {
    name.char_indices()
        .filter(|&(i, c)| {
            let allowed = if i == 0 {
                c.is_ascii_alphanumeric()
            } else {
                c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')
            };
            !allowed
        })
        .collect()
}

#[cfg(test)]
impl Model {
    /// [2]'s cursor on the selected agent's subagent `id`.
    pub fn point_at_subagent(&mut self, id: &str) {
        let by = self
            .selected_entry()
            .expect("an agent is selected")
            .name()
            .clone();
        let offset = match self.panel.list() {
            Listed::Agent { offset, .. } => offset,
            _ => 0,
        };
        self.panel = Panel::Agent {
            offset,
            row: ActivityRow::Subagent {
                by,
                id: AgentId::new(id),
            },
        };
    }

    /// `key`'s transcript as if it had been read.
    pub fn set_log(
        &mut self,
        key: SubagentKey,
        log: Result<Option<agent_core::ports::Log>, Cause>,
    ) {
        self.track(&key.0)
            .subagents
            .entry(key.1)
            .or_default()
            .watch
            .log = Some(log);
    }

    /// `name`'s current activity as if it had been read.
    pub fn set_activity(
        &mut self,
        name: &SessionName,
        detail: Result<Option<ActivityDetail>, Cause>,
    ) {
        self.track(name).activity_view.watch.log = Some(detail);
    }

    /// How many subagents are being watched across every agent.
    pub fn watching(&self) -> usize {
        self.agents.values().map(|t| t.subagents.len()).sum()
    }
}

#[cfg(test)]
impl Model {
    /// Which row [2]'s cursor is on.
    pub fn row_at(&self) -> usize {
        self.activity_list().position()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_next_start_is_the_one_after_going_forward_and_this_sections_going_back_from_inside_it() {
        use Direction::{Back, Forward};
        let starts = [2, 5, 9];
        assert_eq!(Forward.next_start(&starts, 0), Some(2));
        assert_eq!(Forward.next_start(&starts, 2), Some(5));
        assert_eq!(Forward.next_start(&starts, 9), None);
        assert_eq!(Forward.next_start(&starts, 11), None);
        assert_eq!(Back.next_start(&starts, 7), Some(5), "inside a section");
        assert_eq!(Back.next_start(&starts, 5), Some(2), "on a start");
        assert_eq!(Back.next_start(&starts, 2), None);
        assert_eq!(Back.next_start(&starts, 0), None);
        assert_eq!(Forward.next_start(&[], 3), None);
    }

    #[test]
    fn a_name_taken_in_another_case_is_numbered() {
        let own = "FIX".parse().expect("parses");
        let limit = agent_core::testing::NAME_LIMIT;
        let name = free_name(&"fix".parse().expect("parses"), limit, None, Some(&own));
        assert_eq!(name, "fix-2");
    }

    #[test]
    fn a_limit_shorter_than_the_numbered_suffix_gives_a_name_instead_of_panicking() {
        let taken: SessionName = "ab".parse().expect("parses");
        let limit = NameLimit::new(std::num::NonZeroUsize::new(1).expect("nonzero"));
        let name = free_name(&"ab".parse().expect("parses"), limit, None, Some(&taken));
        assert_eq!(name, "-2");
    }

    #[test]
    fn repos_nearest_the_selection_stay_open_while_they_fit() {
        use Fold::{Closed, Open};
        assert_eq!(
            folds(&[3, 0, 4, 2], 1, 5),
            [Open, Open, Closed, Closed],
            "the repo after next doesn't fit, so nothing further opens"
        );
        assert_eq!(
            folds(&[3, 0, 4, 2], 0, 3),
            [Open, Open, Closed, Closed],
            "no selection counts from the top"
        );
        assert_eq!(
            folds(&[3, 4], 2, 0),
            [Closed, Open],
            "the selection's repo opens without room"
        );
        assert_eq!(folds(&[2, 2, 2], 2, 6), [Open; 3]);
    }

    #[test]
    fn failures_and_tool_targets_are_read_once() {
        assert_eq!(Failure::of("Rate limit"), Failure::RateLimit);
        assert_eq!(Failure::of("server overloaded"), Failure::Overloaded);
        assert_eq!(Failure::of("billing error"), Failure::Billing);
        assert_eq!(Failure::of("boom"), Failure::Other("boom".into()));
        assert_eq!(Target::of("src/a.rs"), Target::Path("src/a.rs".into()));
        assert_eq!(Target::of("ls src/"), Target::Text("ls src/".into()));
        assert_eq!(Target::of("cargo"), Target::Text("cargo".into()));
    }

    #[test]
    fn harness_field_and_detection_only_engage_with_multiple_harnesses() {
        assert_eq!(Field::Repo.next_for(HarnessFields::Omitted), Field::Task);
        assert_eq!(
            Field::Task.previous_for(HarnessFields::Omitted),
            Field::Repo
        );
        assert_eq!(
            Field::Repo.next_for(HarnessFields::Included),
            Field::Harness
        );
        assert_eq!(
            Field::Harness.next_for(HarnessFields::Included),
            Field::Task
        );
        assert_eq!(
            Field::Task.previous_for(HarnessFields::Included),
            Field::Harness
        );

        let claude: HarnessId = "claude".parse().expect("id");
        let agy: HarnessId = "agy".parse().expect("id");
        let mut m = Model::new(
            PathBuf::from("/w"),
            None,
            claude.clone(),
            "claude".into(),
            agent_core::names::NameLimit::new(NonZeroUsize::new(40).expect("non-zero")),
            None,
            Moment::now(),
        );
        m.harnesses = vec![
            (claude.clone(), "claude".into()),
            (agy.clone(), "agy".into()),
        ];
        m.detected_harnesses = DetectedHarnesses::from_installed(vec![claude.clone()]);
        assert!(!m.has_harness_picker());
        m.detected_harnesses = DetectedHarnesses::from_installed(vec![claude.clone(), agy.clone()]);
        assert!(m.has_harness_picker());

        let mut field = HarnessField::default();
        assert_eq!(m.harness_rows(&field).rows.len(), 2);
        field.edit(|t| t.push('a'));
        assert_eq!(m.highlighted_harness(&field), Some(agy.clone()));
        field.edit(|t| t.push('g'));
        assert_eq!(m.harness_rows(&field).rows.len(), 1);
        field.edit(|t| t.push('z'));
        assert_eq!(m.harness_rows(&field).rows, []);
        assert_eq!(m.highlighted_harness(&field), None);
        field.clear_filter();
        field.choose(agy.clone());
        assert_eq!(m.highlighted_harness(&field), Some(agy.clone()));
    }

    #[test]
    fn the_tabs_cycle_in_order_and_back() {
        assert_eq!(
            Tab::ALL,
            [Tab::NeedsYou, Tab::Overview, Tab::Focus, Tab::Pinned]
        );
        for (i, tab) in Tab::ALL.into_iter().enumerate() {
            assert_eq!(tab.next(), Tab::ALL[(i + 1) % Tab::ALL.len()]);
            assert_eq!(tab.next().previous(), tab);
            assert_eq!(tab.previous().next(), tab);
        }
    }
}
