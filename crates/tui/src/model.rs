mod activity;
mod branches;
mod changes;
mod form;
mod overlay;
mod pane;
mod sidebar;
mod status;

use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use agent_core::actions::Actions;
use agent_core::activity::Activity;
use agent_core::model::{Called, Entry, Group, Snapshot};
use agent_core::names::{HarnessId, NameLimit, SessionName};
use agent_core::paths::RepoRoot;
use agent_core::sentence::Sentence;
use ratatui::layout::Rect;

use crate::bell::Bell;
use crate::catalogue::Catalogue;
use crate::cause::Cause;
use crate::document::{Documents, Hover, Key};
use crate::harnesses::Harnesses;
use crate::in_flight::{InFlight, Underway};
use crate::keyspec::Sendable;
use crate::marks::Broadcast;
use crate::palette::Palette;
use crate::pull_checks::PullChecksReads;
use crate::track::FactsEpoch;
pub use crate::track::{Inspected, Tracked, Watched};
use crate::tree::ChangesView;

pub use activity::{
    ActivityFiles, ActivityHit, ActivityRow, ActivitySpot, ActivityTab, Asking, Commands,
    FirstLine, HeldCommand, Listed, LogKey, Missing, Origin, Spot, SubagentKey,
};
pub use branches::{BranchView, RefsLoad, RefsNews, Tips};
use changes::ChangesCursor;
pub use changes::{ChangesAt, ChangesDrill, ChangesList, ChangesTab, Opened};
pub use form::{
    Blocked, CheckoutNaming, Derived, DirCheck, Field, FirstField, FormKind, Found, HeadLookup,
    Launchable, NameCheck, NameSource, NamingState, NewAgent, Phase, PrBranch, PromptEdit,
    RepoChoice, RepoInput, RepoRows, Submission, fuzzy_match, invalid_chars, match_rank,
    repo_matches, same_letter, starting, unlisted,
};
pub use overlay::{
    Answer, Batch, BranchesAsk, CommentDraft, Confirm, Errand, Finish, FleetAsk, HandoffEstimate,
    HarnessPicker, HelpState, KILL_ONLY, Mention, Offer, OfferEffect, Overlay, Planning, Proposal,
    Query, Recipient, ReplyTo, RestartAsk, SwitchAsk, SwitchStep, TITLE_MENTIONED, Unreachable,
    Unsent, Written,
};
pub use pane::{
    Arrival, CheckHealth, Checked, Company, Connection, Drag, Entering, Focus, Landing, Look, Mode,
    Need, Pane, Peek, Reply, Seat, Watch, WatchView, Windows, elsewhere_banner, elsewhere_note,
};
pub use sidebar::{
    Cursor, Edge, Fold, HarnessMix, Placement, Row, Selection, Tab, View, Visibility,
};
pub use status::{
    AgentStatus, Doing, Enter, Failure, Inspection, Pulse, Reach, Stacking, Target, TerminalFocus,
    Unreported, Unrestartable, Waiting,
};

#[cfg(test)]
pub use form::NAMING_DEBOUNCE;
#[cfg(test)]
pub use pane::{Measure, Watcher};

pub const PREVIEW_DEBOUNCE: Duration = Duration::from_millis(150);

pub const INFO_TTL: Duration = Duration::from_secs(4);

pub const WARNING_TTL: Duration = Duration::from_secs(30);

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
    Changes,
    /// The keys are in the document [0] shows for the list panel it came
    /// from, whose cursor still says which document. The activity it was sent
    /// from by one of its entries, if it was, is where `Esc` returns to.
    Main(Origin, Option<ActivitySpot>),
}

/// Whether the listing a command came from still names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    Listed,
    /// The latest listing left it out. It stays only while the cursor is on
    /// it, as it was.
    Ended,
}

impl Panel {
    pub fn seat(&self) -> Seat {
        match self {
            Self::Agents => Seat::Agents,
            Self::Agent { .. } => Seat::Activity,
            Self::Changes => Seat::Changes,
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
            Self::Changes | Self::Main(Origin::Changes, _) => Listed::Changes,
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
            Self::Changes | Self::Main(Origin::Changes, _) => Some(Origin::Changes),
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
            Self::Agents | Self::Agent { .. } | Self::Changes => None,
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
            Self::Changes => Origin::Changes,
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
            Listed::Agents | Listed::Changes => None,
        }
    }

    fn activity_row_mut(&mut self) -> Option<&mut ActivityRow> {
        match self {
            Self::Agent { row, .. } | Self::Main(Origin::Activity { row, .. }, _) => Some(row),
            Self::Agents | Self::Changes | Self::Main(Origin::Changes, _) => None,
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

#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Receipt {
    Awaited,
    Stale,
}

/// Identifies one request to connect, so a late reply to an abandoned
/// request can't replace the pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Ticket(u64);

/// What `⏎` says on an agent another window shows, and in the peek of one.
pub const MOVE_HERE: &str = "move here";

pub const LEAVE_PAUSED: &str = "leave paused";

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
    pub harnesses: Harnesses,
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
    pub in_flight: InFlight,
    /// How many branches are being deleted, until that is answered.
    pub deleting: Option<NonZeroUsize>,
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
    pub catalogue: Catalogue,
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
    place: ChangesAt,
    changes_cursor: ChangesCursor,
    pub activity_tab: ActivityTab,
    /// What is known about each agent, dropped when it leaves the snapshot.
    pub agents: HashMap<SessionName, Tracked>,
    pub bell: Bell,
    /// The finished activity last marked seen, so it's marked once.
    pub acknowledged: Option<(SessionName, u64)>,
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
    pub pulls: crate::switcher::PullIndex,
    pub pull_checks: PullChecksReads,
    pub repo_refs: HashMap<RepoRoot, RefsLoad>,
}

pub enum Load {
    Pending,
    Ready {
        snapshot: Snapshot,
        selection: Option<Selection>,
    },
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
            harnesses: Harnesses::new(harness, harness_label),
            last_warnings: Vec::new(),
            scroll: ListScroll::default(),
            panel: Panel::Agents,
            work_room: WorkRoom::Fits,
            follow: None,
            errand: Errand::default(),
            launching: Vec::new(),
            in_flight: InFlight::default(),
            deleting: None,
            displaced: None,
            next_ticket: 0,
            latest_look: None,
            latest_scrollback: None,
            check_health: CheckHealth::Working,
            actions: Actions::default(),
            keys: Sendable::default(),
            palette: Palette::DEFAULT,
            config_path: PathBuf::new(),
            catalogue: Catalogue::default(),
            snapshots: 0,
            activities: None,
            clock,
            size: Rect::default(),
            agents: HashMap::new(),
            changes_view: ChangesView::default(),
            place: ChangesAt::default(),
            changes_cursor: ChangesCursor::default(),
            activity_tab: ActivityTab::default(),
            acknowledged: None,
            bell: Bell::default(),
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
            pulls: crate::switcher::PullIndex::default(),
            pull_checks: PullChecksReads::default(),
            repo_refs: HashMap::new(),
        }
    }

    fn repo_root(&self, entry: &Entry) -> Option<&RepoRoot> {
        self.snapshot()?.entry(entry.name())?.0.key().root()
    }

    pub fn snapshot(&self) -> Option<&Snapshot> {
        match &self.load {
            Load::Ready { snapshot, .. } => Some(snapshot),
            Load::Pending => None,
        }
    }

    pub fn ticket(&mut self) -> Ticket {
        self.next_ticket += 1;
        Ticket(self.next_ticket)
    }

    /// `then` as it stands now that the check for `name` is back.
    pub fn settled(&self, name: &SessionName, then: Checked) -> Checked {
        match then {
            Checked::Enter { from } if self.holds(name, from) => then,
            Checked::Enter { .. } | Checked::Preview => Checked::Preview,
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
            Panel::Changes => {
                let at = self.changes_row().unwrap_or(0);
                self.set_changes_row(at.saturating_add_signed(delta));
            }
        }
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
            Panel::Changes => self.set_changes_row(match edge {
                Edge::First => 0,
                Edge::Last => usize::MAX,
            }),
        }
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

    /// The document a read has to produce for what the cursor is on, and
    /// the checkout to read it in.
    pub fn hovered_document(&self) -> Option<(Key, agent_core::model::Checkout)> {
        let (hover, checkout) = self.changes_hover()?;
        Some((hover.key()?, checkout))
    }

    /// Which item of its panel the cursor is on, of how many, for [0]'s
    /// title while the sidebar is out of sight.
    pub fn position(&self) -> Option<(usize, usize)> {
        match self.panel.list() {
            Listed::Agents => None,
            Listed::Changes => Some((self.changes_row()? + 1, self.change_rows())),
            Listed::Agent { .. } => {
                let list = self.activity_list();
                let count = list.count();
                (count > 0).then(|| (list.position() + 1, count))
            }
        }
    }

    /// Whether [0] shows a document that scrolls, as opposed to the
    /// terminal or a summary that fits.
    pub fn shows_document(&self) -> bool {
        !matches!(
            self.hover(),
            None | Some(Hover::Repo(_) | Hover::Missing(..))
        )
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
        if let Some(drill) = self.place.drill()
            && self
                .selected_entry()
                .is_none_or(|e| e.name() != drill.agent())
        {
            self.show_tab(self.place.tab());
        }
        self.refresh_tree();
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
        self.docs.settle(hover.as_ref(), self.clock.mono());
        self.hold_changes_row();
        self.activity_files = match &hover {
            Some(Hover::Activity(name)) => self.read_activity_files(name),
            _ => None,
        };
        self.refresh_reply();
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
            Listed::Changes => self.changes_hover().map(|(hover, _)| hover),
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

    /// What the status bar shows: the latest status, or else how the restarts
    /// in flight are going.
    pub fn shown_status(&self) -> Option<(String, StatusKind)> {
        match &self.status {
            Some(status) => Some((status.text.clone(), status.kind)),
            None => Some((self.in_flight.progress(self)?, StatusKind::Info)),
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

    pub fn underway(&self, name: &SessionName) -> Option<Underway> {
        self.in_flight.underway(name)
    }

    /// What keeps `name` from being pinned or unpinned: a pin made now could
    /// land on the name it leaves.
    pub fn pin_held(&self, name: &SessionName) -> Option<Underway> {
        match self.underway(name)? {
            Underway::Restarting => None,
            held @ (Underway::Moving | Underway::Removing) => Some(held),
        }
    }

    /// Says why nothing was done to `name`.
    pub fn say_busy(&mut self, name: &SessionName, underway: Underway) {
        self.info(self.busy(name, underway));
    }

    pub fn busy(&self, name: &SessionName, underway: Underway) -> String {
        format!("{} is {}", self.called(name), underway.refuses())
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
}
