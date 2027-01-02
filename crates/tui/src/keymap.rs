//! The one table of NAV and peek bindings. The footer and the help both
//! read it, so what they say can't drift apart. The key handlers in
//! `update` still do the dispatching.
//! `nav_keys_do_something_exactly_where_the_keymap_table_says`, in
//! `view/sidebar/tests/keys.rs`, presses every key in every context and fails
//! when a handler and this table disagree. The `{nav}`, `{focus_left}`,
//! `{focus_right}` and `{actions}` placeholders in a key are the configured
//! keys.

use agent_core::brand::says;
use crossterm::event::KeyCode;
use std::borrow::Cow;
use std::num::NonZeroUsize;

use crate::branches::{Ask, Shows};
use crate::document::Hover;
use crate::keyspec::Sendable;
use crate::marks::Mark;
use crate::model::{
    ActivityTab, ChangesAt, ChangesDrill, ChangesList, ChangesTab, Fold, LEAVE_PAUSED, MOVE_HERE,
    Model, Panel, Reach, Tab, Visibility,
};
use crate::track::Content;
use crate::tree::{ChangesView, Node};
use agent_core::config::KeyField;
use agent_core::model::{Entry, EntryKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorKey {
    Down,
    Up,
    First,
    Last,
}

impl CursorKey {
    pub fn of(code: KeyCode) -> Option<Self> {
        match code {
            KeyCode::Char('j') | KeyCode::Down => Some(Self::Down),
            KeyCode::Char('k') | KeyCode::Up => Some(Self::Up),
            KeyCode::Char('g') | KeyCode::Home => Some(Self::First),
            KeyCode::Char('G') | KeyCode::End => Some(Self::Last),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityDoc {
    /// The hooks' account, with no log to move over.
    Hooks,
    /// A log with entries to move over.
    Log,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ctx {
    /// [1], the fleet.
    Agents,
    /// [2], the activity.
    Activity,
    /// [3], Files · Branches · Commits.
    Changes,
    /// [0] with the keys.
    Main,
    /// The peek float.
    Peek,
}

impl Ctx {
    pub fn name(self) -> Cow<'static, str> {
        says(match self {
            Self::Agents => "[1] Agents",
            Self::Activity => "[2] Activity",
            Self::Changes => "[3] Changes",
            Self::Main => "[0] Main",
            Self::Peek => "Peek",
        })
    }
}

#[derive(Debug, Clone, Copy)]
struct Ctxs(u8);

impl Ctxs {
    const fn bit(ctx: Ctx) -> u8 {
        1 << ctx as u8
    }

    const fn of(list: &[Ctx]) -> Self {
        let mut bits = 0;
        let mut i = 0;
        while i < list.len() {
            bits |= Self::bit(list[i]);
            i += 1;
        }
        Self(bits)
    }

    const fn has(self, ctx: Ctx) -> bool {
        self.0 & Self::bit(ctx) != 0
    }

    const fn covers(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

const PANELS: Ctxs = Ctxs::of(&[Ctx::Agents, Ctx::Activity, Ctx::Changes, Ctx::Main]);
const EVERYWHERE: Ctxs = Ctxs::of(&[
    Ctx::Agents,
    Ctx::Activity,
    Ctx::Changes,
    Ctx::Main,
    Ctx::Peek,
]);
const AGENTS: Ctxs = Ctxs::of(&[Ctx::Agents]);
const MAIN: Ctxs = Ctxs::of(&[Ctx::Main]);
const LEFT_PANELS: Ctxs = Ctxs::of(&[Ctx::Agents, Ctx::Activity, Ctx::Changes]);
const LISTS: Ctxs = Ctxs::of(&[Ctx::Activity, Ctx::Changes]);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quoting {
    No,
    Yes,
    /// The box starts with a request.
    Asks(Ask),
}

/// What the bindings' labels and ranks depend on, read once from the model.
#[derive(Debug, Clone)]
pub struct Situation {
    pub ctx: Ctx,
    pub selected: Selected,
    pub reading: Reading,
    pub changes_row: ChangesRow,
    pub changes_view: ChangesView,
    pub feed: Feed,
    pub toggle: Toggle,
    /// Where `⏎` takes [0] from the activity's entry under the cursor.
    pub jump: Option<crate::log::Jump>,
    pub reply: Quoting,
    pub next_tab: &'static str,
    /// What `]` names while [2] has the keys.
    pub next_activity_tab: &'static str,
    /// Where [3] is.
    pub changes_at: ChangesAt,
    /// True when [3]'s file list is on the checked-out HEAD.
    pub changes_on_head: bool,
    /// What `]` names while [3] has the keys.
    pub next_changes_tab: &'static str,
    /// How many agents are marked, which `s`, `r`, `d` and `D` then act on
    /// outside the peek.
    pub marked: Option<NonZeroUsize>,
    pub changes_list: ChangesList,
    /// The group in [1] the cursor's row is in, where there is one to close.
    pub group: Option<Fold>,
    /// What branch is selected for the agent (or `None` when none).
    pub branch_target: BranchTarget,
    /// What `S` has [0] go to.
    pub other_shows: Option<Shows>,
    pub in_repo: Avail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchTarget {
    None,
    /// The row the finished ones fold into.
    Finished(Fold),
    /// One that isn't the agent's.
    Missing {
        has_pr: bool,
        stack: Option<Fold>,
    },
    Branch {
        is_head: bool,
        has_pr: bool,
        /// Whether the stack or the finished branches it is in are folded.
        within: Option<Fold>,
    },
}

#[derive(Debug, Clone)]
pub enum Selected {
    Nothing,
    Repo,
    Agent(AgentKeys),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Avail {
    Offered,
    Absent,
}

impl Avail {
    fn of<T>(offered: Option<&T>) -> Self {
        Self::from(offered.is_some())
    }

    fn then_some<T>(self, value: T) -> Option<T> {
        match self {
            Self::Offered => Some(value),
            Self::Absent => None,
        }
    }
}

impl From<bool> for Avail {
    fn from(offered: bool) -> Self {
        if offered { Self::Offered } else { Self::Absent }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Window {
    Here,
    /// Another window shows it.
    Elsewhere,
    /// `⏎` on it moves here: its row shows the banner.
    MovesHere,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pin {
    Pinned,
    Unpinned,
    /// By a move or a removal, as `Model::pin_held` says.
    Held,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Draft {
    /// Comments are drafted on the agent's diffs.
    Comments,
    Empty,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkPlace {
    Checkout,
    /// The folder of an agent with no repo, which git reads nothing in.
    OwnFolder,
}

#[derive(Debug, Clone)]
pub struct AgentKeys {
    pub place: WorkPlace,
    pub enter: Option<&'static str>,
    pub kill: Avail,
    pub remove: Avail,
    pub restart: Avail,
    pub moves: Avail,
    pub switch_harness: Avail,
    pub send: Avail,
    pub peek: Avail,
    pub actions: Avail,
    pub window: Window,
    pub pin: Pin,
    pub draft: Draft,
    pub mark: Mark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reading {
    Nothing,
    /// A file's, a folder's or a commit's diff.
    Diff(Lines),
    /// The branch, with the cursor on a commit or not.
    Branch(BranchRow),
    /// The whole stack, and whether the forge has a page for it.
    WholeStack(Avail),
    /// The activity document, and what kind it is.
    Activity(ActivityDoc),
    Subagent,
    /// A background command's document, which only scrolls.
    Command,
    Repo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lines {
    Cursor,
    /// A range of diff lines is selected.
    Range,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchRow {
    Link,
    Check { has_url: bool },
    Thread { has_url: bool },
    Commit,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangesRow {
    Other,
    File,
    Folder(Fold),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Feed {
    Following,
    Paused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Toggle {
    /// The tab lists what it does whatever the filter.
    Absent,
    Offered(&'static str),
    /// Worth a footer slot of its own: something is hidden, or everything is shown.
    Worth(&'static str),
}

/// What `⏎` says, and whether kill, remove and peek apply, from what an
/// entry's `reach` allows.
struct ReachKeys {
    enter: Option<&'static str>,
    kill: Avail,
    remove: Avail,
    restart: Avail,
    moves: Avail,
    peek: Avail,
}

fn reach_keys(reach: &Reach, moves_here: bool) -> ReachKeys {
    let peek = Avail::from(reach.is_attach());
    match reach {
        Reach::Other {
            enter,
            kill,
            remove,
            restart,
        } => ReachKeys {
            enter: enter
                .verb()
                .map(|verb| if moves_here { MOVE_HERE } else { verb }),
            kill: Avail::of(kill.as_ref()),
            remove: Avail::from(remove.is_ok()),
            restart: Avail::from(restart.is_ok()),
            moves: Avail::from(remove.is_ok()),
            peek,
        },
        Reach::Own | Reach::Busy(_) => ReachKeys {
            enter: None,
            kill: Avail::Absent,
            remove: Avail::Absent,
            restart: Avail::Absent,
            // It can be continued, though not moved.
            moves: Avail::from(matches!(reach, Reach::Own)),
            peek,
        },
    }
}

impl Situation {
    fn agent(&self) -> Option<&AgentKeys> {
        match &self.selected {
            Selected::Agent(keys) => Some(keys),
            Selected::Nothing | Selected::Repo => None,
        }
    }

    fn on_agent(&self) -> bool {
        self.agent().is_some()
    }

    fn lists_changes(&self) -> bool {
        self.changes_list == ChangesList::Files
    }

    fn can(&self, key: impl Fn(&AgentKeys) -> Avail) -> Avail {
        self.agent().map_or(Avail::Absent, key)
    }

    fn window(&self) -> Option<Window> {
        self.agent().map(|a| a.window)
    }

    fn hover(&self) -> bool {
        self.reading != Reading::Nothing
    }

    fn diff(&self) -> bool {
        matches!(self.reading, Reading::Diff(_))
    }

    fn branch(&self) -> bool {
        matches!(self.reading, Reading::Branch(_))
    }

    fn whole_stack(&self) -> bool {
        matches!(self.reading, Reading::WholeStack(_))
    }

    fn branch_has_pr(&self) -> bool {
        matches!(
            self.branch_target,
            BranchTarget::Branch { has_pr: true, .. } | BranchTarget::Missing { has_pr: true, .. }
        )
    }

    fn lists_branches(&self) -> bool {
        self.lists_changes() && self.changes_at.is(ChangesTab::Branches)
    }

    /// What `⏎` does in [3] when it lists branches or commits.
    fn drill_label(&self) -> Option<&'static str> {
        if self.whole_stack() {
            return Some("files");
        }
        match self.branch_target {
            BranchTarget::Finished(Fold::Open) if self.lists_branches() => Some("collapse"),
            BranchTarget::Finished(Fold::Closed)
            | BranchTarget::Branch {
                within: Some(Fold::Closed),
                ..
            }
            | BranchTarget::Missing {
                stack: Some(Fold::Closed),
                ..
            } if self.lists_branches() => Some("expand"),
            BranchTarget::None
            | BranchTarget::Finished(_)
            | BranchTarget::Missing { .. }
            | BranchTarget::Branch { .. } => (self.diff() || self.branch()).then_some("files"),
        }
    }

    /// What `-` and `=` act on in [3] Branches.
    fn branch_fold(&self) -> Option<Fold> {
        match self.branch_target {
            BranchTarget::Finished(fold) => Some(fold),
            BranchTarget::Missing { stack: fold, .. }
            | BranchTarget::Branch { within: fold, .. } => fold,
            BranchTarget::None => None,
        }
        .filter(|_| self.lists_branches())
    }

    fn open_url_label(&self) -> Option<&'static str> {
        match self.ctx {
            Ctx::Changes | Ctx::Main if self.reading == Reading::WholeStack(Avail::Offered) => {
                Some("open stack")
            }
            Ctx::Changes => (self.changes_at.is(ChangesTab::Branches) && self.branch_has_pr())
                .then_some("open PR"),
            Ctx::Main => match self.reading {
                Reading::Branch(BranchRow::Link) => Some("open PR"),
                Reading::Branch(BranchRow::Check { has_url: true }) => Some("open check"),
                Reading::Branch(BranchRow::Thread { has_url: true }) => Some("open thread"),
                Reading::Branch(_) | Reading::WholeStack(_) => {
                    self.branch_has_pr().then_some("open PR")
                }
                _ => None,
            },
            _ => None,
        }
    }

    fn branch_is_head(&self) -> bool {
        matches!(
            self.branch_target,
            BranchTarget::Branch { is_head: true, .. }
        )
    }

    fn activity(&self) -> Option<ActivityDoc> {
        match self.reading {
            Reading::Activity(doc) => Some(doc),
            _ => None,
        }
    }

    fn subagent_row(&self) -> bool {
        self.reading == Reading::Subagent
    }

    fn file_row(&self) -> bool {
        self.changes_row == ChangesRow::File
    }

    fn folder(&self) -> Option<Fold> {
        match self.changes_row {
            ChangesRow::Folder(fold) => Some(fold),
            ChangesRow::File | ChangesRow::Other => None,
        }
    }

    fn paused(&self) -> bool {
        self.feed == Feed::Paused
    }

    /// [0] has the keys on an activity that has a log.
    fn reads_activity(&self) -> bool {
        self.ctx == Ctx::Main && self.activity() == Some(ActivityDoc::Log)
    }

    fn reads_entries(&self) -> bool {
        self.subagent_row() || self.reads_log()
    }

    fn reads_log(&self) -> bool {
        self.activity() == Some(ActivityDoc::Log)
    }

    /// How many agents `s`, `r`, `d` and `D` act on instead of the
    /// selected one.
    fn bulk(&self) -> Option<NonZeroUsize> {
        self.marked.filter(|_| self.ctx != Ctx::Peek)
    }

    fn pin_key(&self) -> Option<&'static str> {
        match self.agent()?.pin {
            Pin::Pinned => Some("unpin"),
            Pin::Unpinned => Some("pin"),
            Pin::Held => None,
        }
    }

    /// `M` moves the selected agent, never the marked ones.
    fn moves(&self) -> bool {
        self.marked.is_none()
            && self
                .agent()
                .is_some_and(|a| a.place == WorkPlace::OwnFolder && a.moves == Avail::Offered)
    }

    fn row_rank(&self) -> u8 {
        let place = self.agent().map(|a| a.place);
        match (self.ctx, place) {
            (Ctx::Agents, Some(WorkPlace::OwnFolder)) => 6,
            _ => 1,
        }
    }

    pub fn of(m: &Model) -> Self {
        let ctx = match m.panel {
            _ if m.peeking() => Ctx::Peek,
            Panel::Agents => Ctx::Agents,
            Panel::Agent { .. } => Ctx::Activity,
            Panel::Changes => Ctx::Changes,
            Panel::Main(..) => Ctx::Main,
        };
        let selected = m.selected();
        let entry = selected.and_then(|(_, e)| e);
        let reading = Self::reading(m);
        let selected_keys = match (selected, entry) {
            (None, _) => Selected::Nothing,
            (Some(_), None) => Selected::Repo,
            (Some(_), Some(entry)) => Selected::Agent(Self::agent_keys(m, entry)),
        };
        Self {
            ctx,
            selected: selected_keys,
            reading,
            changes_row: Self::changes_row(m),
            changes_view: m.changes_view,
            changes_list: m.changes_list(),
            group: m.selected_group().map(|(_, fold)| fold),
            feed: if m.docs.paused() {
                Feed::Paused
            } else {
                Feed::Following
            },
            toggle: Self::toggle(m),
            jump: m.activity_jump().cloned(),
            reply: match m.reply.as_ref().map(|reply| &reply.content) {
                Some(Content::Asked(request)) => Quoting::Asks(request.ask),
                Some(Content::Written { .. }) => Quoting::Yes,
                None => Quoting::No,
            },
            next_activity_tab: match m.activity_tab().toggled() {
                ActivityTab::Activity => "tab: activity",
                ActivityTab::Commands => "tab: commands",
            },
            changes_at: m.place().clone(),
            changes_on_head: m.changes_on_head(),
            next_changes_tab: match m.place().tab().next() {
                ChangesTab::Files => "tab: files",
                ChangesTab::Branches => "tab: branches",
                ChangesTab::Commits => "tab: commits",
            },
            next_tab: match m.view.tab().next() {
                Tab::NeedsYou => "tab: inbox",
                Tab::Focus => "tab: repo",
                Tab::Overview => "tab: agents",
                Tab::Pinned => "tab: pinned",
            },
            marked: m.marks().map(|marks| marks.count()),
            branch_target: Self::branch_target(m),
            other_shows: m.other_shows().ok(),
            in_repo: Avail::of(m.selected().and_then(|(repo, _)| repo.key().root())),
        }
    }

    fn reading(m: &Model) -> Reading {
        match &m.hover() {
            None => Reading::Nothing,
            Some(Hover::Diff(_) | Hover::Folder(_) | Hover::Commit(_)) => {
                Reading::Diff(if m.diff_view.anchor.is_some() {
                    Lines::Range
                } else {
                    Lines::Cursor
                })
            }
            // It has no files for `⏎` in [3], only rows for the cursor in [0].
            Some(Hover::Unbased(..)) if !m.main_focused() || m.docs.lines().is_empty() => {
                Reading::Repo
            }
            Some(Hover::Branch(_) | Hover::RangeBranch(_) | Hover::Unbased(..)) => {
                let row = match m.docs.lines().get(m.diff_view.cursor).map(|l| &l.kind) {
                    Some(crate::review::LineKind::Link(_)) => BranchRow::Link,
                    Some(crate::review::LineKind::Check { url, .. }) => BranchRow::Check {
                        has_url: url.is_some(),
                    },
                    Some(crate::review::LineKind::Thread { url, .. }) => BranchRow::Thread {
                        has_url: url.is_some(),
                    },
                    Some(crate::review::LineKind::Commit(_)) => BranchRow::Commit,
                    _ => BranchRow::Other,
                };
                Reading::Branch(row)
            }
            Some(Hover::WholeStack(_)) => Reading::WholeStack(Avail::of(m.stack_link())),
            Some(Hover::Activity(name)) if m.activity_has_log(name) => {
                Reading::Activity(ActivityDoc::Log)
            }
            Some(Hover::Activity(_)) => Reading::Activity(ActivityDoc::Hooks),
            Some(Hover::Subagent(..)) => Reading::Subagent,
            Some(Hover::Command(..)) => Reading::Command,
            Some(Hover::Repo(_) | Hover::Missing(..) | Hover::Finished(_)) => Reading::Repo,
        }
    }

    fn branch_target(m: &Model) -> BranchTarget {
        use crate::branches::{BranchRow, Rung};

        let within = m.branch_fold().map(|(_, fold)| fold);
        let has_pr = m.selected_branch_pr().is_some();
        match m.selected_branch_row() {
            None => BranchTarget::None,
            Some(BranchRow::Finished { fold, .. }) => BranchTarget::Finished(fold),
            Some(
                BranchRow::Missing(..)
                | BranchRow::Stack {
                    lowest: Rung::Missing(_),
                    ..
                },
            ) => BranchTarget::Missing {
                has_pr,
                stack: within,
            },
            Some(
                BranchRow::Trunk(b)
                | BranchRow::Branch(b, _)
                | BranchRow::Listed(b)
                | BranchRow::Stack {
                    lowest: Rung::Owned(b),
                    ..
                },
            ) => BranchTarget::Branch {
                is_head: b.is_head,
                has_pr,
                within,
            },
        }
    }

    fn changes_row(m: &Model) -> ChangesRow {
        if m.file_under_cursor().is_some() {
            return ChangesRow::File;
        }
        match m.folder_under_cursor().map(|r| r.node) {
            Some(Node::Folder { open: true }) => ChangesRow::Folder(Fold::Open),
            Some(Node::Folder { open: false }) => ChangesRow::Folder(Fold::Closed),
            Some(Node::File(_)) | None => ChangesRow::Other,
        }
    }

    fn toggle(m: &Model) -> Toggle {
        if m.unfiltered().is_some() {
            return Toggle::Absent;
        }
        let label = match m.visibility {
            Visibility::All => "active only",
            Visibility::Active => "show all",
        };
        if m.visibility == Visibility::All || m.hidden() > 0 {
            Toggle::Worth(label)
        } else {
            Toggle::Offered(label)
        }
    }

    fn agent_keys(m: &Model, entry: &Entry) -> AgentKeys {
        let moves_here = m.moves_here().is_some_and(|(name, _)| name == entry.name());
        let reach = m.reach(entry);
        let ReachKeys {
            enter,
            kill,
            remove,
            restart,
            moves,
            peek,
        } = reach_keys(&reach, moves_here);
        AgentKeys {
            place: match entry.kind() {
                EntryKind::NoRepo { .. } => WorkPlace::OwnFolder,
                EntryKind::Main { .. }
                | EntryKind::Agent { .. }
                | EntryKind::Adopted { .. }
                | EntryKind::Orphan { .. } => WorkPlace::Checkout,
            },
            enter,
            kill,
            remove,
            restart,
            moves,
            switch_harness: Avail::from(
                entry.startable().is_ok()
                    && m.harnesses.has_picker()
                    && !moves_here
                    && matches!(reach, Reach::Other { .. }),
            ),
            send: Avail::from(m.reachable(entry).is_ok()),
            peek,
            actions: Avail::from(!m.actions.is_empty()),
            window: if moves_here {
                Window::MovesHere
            } else if m.elsewhere(entry.name()) {
                Window::Elsewhere
            } else {
                Window::Here
            },
            pin: match (m.pin_held(entry.name()), entry.pin()) {
                (Some(_), _) => Pin::Held,
                (None, Some(_)) => Pin::Pinned,
                (None, None) => Pin::Unpinned,
            },
            draft: if m.draft(entry.name()).is_empty() {
                Draft::Empty
            } else {
                Draft::Comments
            },
            mark: m.mark(entry.name()),
        }
    }
}

enum Label {
    Fixed(&'static str),
    /// `None` when the binding does nothing here.
    By(fn(&Situation) -> Option<&'static str>),
    /// `verb n` while `n` agents are marked, else what `single` says.
    Bulk {
        verb: &'static str,
        single: fn(&Situation) -> Option<&'static str>,
    },
}

/// A spare hint is dropped from the footer before any ranked one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Priority {
    Spare,
    Ranked(u8),
}

enum Rank {
    /// Only in the help.
    Hidden,
    Fixed(Priority),
    By(fn(&Situation) -> Option<u8>),
}

pub struct Binding {
    keys: &'static [&'static str],
    also: &'static [&'static str],
    contexts: Ctxs,
    rank: Rank,
    label: Label,
    long: &'static str,
}

impl Binding {
    const fn new(
        keys: &'static [&'static str],
        contexts: Ctxs,
        rank: Rank,
        label: Label,
        long: &'static str,
    ) -> Self {
        Self {
            keys,
            also: &[],
            contexts,
            rank,
            label,
            long,
        }
    }

    const fn with(mut self, also: &'static [&'static str]) -> Self {
        self.also = also;
        self
    }

    /// Whether it's listed beside the focused panel's own keys rather than
    /// with the ones every panel has.
    fn local(&self) -> bool {
        !self.contexts.covers(PANELS)
    }

    fn label_in(&self, s: &Situation) -> Option<Cow<'static, str>> {
        if !self.contexts.has(s.ctx) {
            return None;
        }
        match &self.label {
            Label::Fixed(label) => Some(says(label)),
            Label::By(f) => f(s).map(says),
            Label::Bulk { verb, single } => match s.bulk() {
                Some(n) => Some(Cow::Owned(format!("{verb} {n}"))),
                None => single(s).map(says),
            },
        }
    }

    fn rank_in(&self, s: &Situation) -> Option<Priority> {
        match &self.rank {
            Rank::Hidden => None,
            Rank::Fixed(priority) => Some(*priority),
            Rank::By(f) => f(s).map(Priority::Ranked),
        }
    }

    /// Every key it answers to, for the help and for the tests.
    pub fn all_keys(&self) -> impl Iterator<Item = &'static str> {
        self.keys.iter().chain(self.also).copied()
    }
}

/// A word of a table key: text as it is, or the configured key of a field,
/// written `{nav}`, `{focus_left}` and so on after the field's name.
enum KeyText<'a> {
    Plain(&'a str),
    Field(KeyField),
}

impl<'a> KeyText<'a> {
    fn of(word: &'a str) -> Self {
        KeyField::ALL
            .into_iter()
            .find(|field| word == format!("{{{field}}}"))
            .map_or(Self::Plain(word), Self::Field)
    }
}

/// How the configured keys read where the table names a field. A field
/// that is off has no spelling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spelling {
    nav: String,
    chords: Vec<(KeyField, Option<String>)>,
}

impl Default for Spelling {
    fn default() -> Self {
        Self::of(&Sendable::default())
    }
}

impl Spelling {
    pub fn of(keys: &Sendable) -> Self {
        Self {
            nav: keys.nav().to_string(),
            chords: KeyField::CHORDS
                .into_iter()
                .map(|field| {
                    let spelt = keys.binding(field).spec().map(|spec| spec.to_string());
                    (field, spelt)
                })
                .collect(),
        }
    }

    fn spelt(&self, field: KeyField) -> Option<&str> {
        match field {
            KeyField::Nav => Some(&self.nav),
            KeyField::FocusLeft | KeyField::FocusRight | KeyField::Actions => self
                .chords
                .iter()
                .find(|(of, _)| *of == field)
                .and_then(|(_, spelt)| spelt.as_deref()),
        }
    }

    pub fn nav(&self) -> &str {
        &self.nav
    }

    /// The chord's key, or `None` when it is off.
    pub fn chord(&self, field: KeyField) -> Option<&str> {
        self.spelt(field)
    }

    /// `key` with its fields spelt. A field that is off is dropped, and a
    /// key with nothing left isn't there.
    fn key(&self, key: &str) -> Option<String> {
        let words: Vec<&str> = key
            .split(' ')
            .filter_map(|word| match KeyText::of(word) {
                KeyText::Plain(text) => Some(text),
                KeyText::Field(field) => self.spelt(field),
            })
            .collect();
        (!words.is_empty()).then(|| words.join(" "))
    }

    fn keys<'a>(&self, keys: impl Iterator<Item = &'a str>, separator: &str) -> Option<String> {
        let spelt: Vec<String> = keys.filter_map(|key| self.key(key)).collect();
        (!spelt.is_empty()).then(|| spelt.join(separator))
    }
}

use Label::{By, Fixed as Say};
use Rank::{By as RankBy, Hidden};

const SPARE: Rank = Rank::Fixed(Priority::Spare);

const fn at(rank: u8) -> Rank {
    Rank::Fixed(Priority::Ranked(rank))
}

const EDIT_FOLDER: &str = "edit folder";

pub const BINDINGS: &[Binding] = &[
    Binding::new(
        &["⏎"],
        AGENTS,
        at(9),
        By(|s| match &s.selected {
            Selected::Repo => Some("focus"),
            Selected::Agent(keys) => keys.enter,
            Selected::Nothing => None,
        }),
        "On an agent: enter it (the nav key does the same, and leaves an agent's terminal again), so your keys go to its terminal (starts or resurrects the session first if needed, and enters when it is up if you are still on its row). On an agent open in another window: move here, which attaches and then closes that window, from [1] on the banner row only. On a repo or the one-offs: show those agents alone.",
    )
    .with(&["{nav}"]),
    Binding::new(
        &["0"],
        AGENTS,
        Hidden,
        Say("show in [0]"),
        "Show the selected agent in [0] at once, without entering it. ⏎ or i enters.",
    ),
    Binding::new(
        &["V"],
        AGENTS,
        RankBy(|s| s.on_agent().then_some(if s.marked.is_some() { 3 } else { 2 })),
        By(|s| {
            s.agent().map(|a| match a.mark {
                Mark::Marked => "unmark",
                Mark::Unmarked => "mark",
            })
        }),
        "Mark the agent under the cursor, or unmark it. While any agent is marked, s, r, d and D act on every marked agent instead of the selected one, in any tab and across repos. Marks live until Esc in [1] clears them, the agent leaves the list, or an action acts on it.",
    ),
    Binding::new(
        &["-"],
        AGENTS,
        at(2),
        By(|s| (s.group == Some(Fold::Open)).then_some("collapse")),
        "Collapse the repo or the one-offs you are in to its heading, which counts what is in it. It stays collapsed, after a restart too, until = expands it. The row you are on shows until you leave it.",
    ),
    Binding::new(
        &["="],
        AGENTS,
        RankBy(|s| Some(if s.on_agent() { 5 } else { 7 })),
        By(|s| (s.group == Some(Fold::Closed)).then_some("expand")),
        "Expand the collapsed repo or one-offs you are in.",
    ),
    Binding::new(
        &["Esc"],
        AGENTS,
        at(6),
        By(|s| s.marked.map(|_| "clear marks")),
        "Clear every mark.",
    ),
    Binding::new(
        &["⏎"],
        LISTS,
        RankBy(|s| (s.hover() || s.drill_label().is_some()).then_some(9)),
        By(|s| {
            if s.ctx == Ctx::Changes && !s.changes_at.lists_files() {
                return s.drill_label();
            }
            match s.folder() {
                Some(Fold::Open) if s.ctx == Ctx::Changes => Some("collapse"),
                Some(Fold::Closed) if s.ctx == Ctx::Changes => Some("expand"),
                _ => s.hover().then_some("open"),
            }
        }),
        "Open the item under the cursor in [0] and move the keys there: the activity, a subagent's transcript, or a diff. In [3] Branches or Commits it drills into that target's changed files, and Esc pops back. On a folder in [3], a folded stack or the finished branches it expands or collapses them.",
    ),
    Binding::new(
        &["0"],
        LISTS,
        Hidden,
        By(|s| s.hover().then_some("open in [0]")),
        "Move the keys to [0], which shows what is under the cursor: a folder's files, a branch or a commit too.",
    ),
    Binding::new(
        &["⏎"],
        Ctxs::of(&[Ctx::Peek]),
        at(9),
        By(|s| match s.window() {
            None => None,
            Some(Window::Here) => Some("enter"),
            Some(Window::Elsewhere | Window::MovesHere) => Some(LEAVE_PAUSED),
        }),
        "Close the peek and enter, so your keys go to the agent's terminal. On an agent open in another window the peek closes and the agent stays paused, with ⏎ on its row in [1] to move here.",
    ),
    Binding::new(
        &["J", "K"],
        Ctxs::of(&[Ctx::Main]),
        RankBy(|s| s.diff().then_some(6)),
        By(|s| s.diff().then_some("file")),
        "Jump to the previous or next file: in a file's diff it moves [3]'s cursor to the neighbouring file, in a folder or commit it jumps to the file's section.",
    ),
    Binding::new(
        &["J", "K"],
        LISTS,
        RankBy(|s| s.hover().then_some(8)),
        By(|s| s.hover().then_some("scroll")),
        "Scroll [0] two rows at a time without leaving the list.",
    ),
    Binding::new(
        &["S"],
        Ctxs::of(&[Ctx::Changes]),
        at(7),
        By(|s| {
            let shows = s.other_shows.as_ref().filter(|_| s.lists_branches())?;
            Some(match shows {
                Shows::Branch => "branch",
                Shows::WholeStack { .. } => "whole stack",
            })
        }),
        "In [3] Branches: switch [0] and ⏎ between the branch and its whole stack, up to where it splits.",
    ),
    Binding::new(
        &["X"],
        Ctxs::of(&[Ctx::Changes]),
        at(8),
        By(|s| {
            let in_repo = s.in_repo.then_some("delete branches");
            in_repo.filter(|_| s.lists_branches())
        }),
        "In [3] Branches: delete branches. It lists the repo's local ones, with those that are merged or whose remote is gone selected. Space selects and a selects all or none.",
    ),
    Binding::new(
        &["o"],
        Ctxs::of(&[Ctx::Changes, Ctx::Main]),
        RankBy(|s| s.open_url_label().map(|_| 6)),
        By(Situation::open_url_label),
        "Open the selected check, review thread, or branch pull request in your browser. On the whole stack: its page on GitHub, or the branch's pull request when it has none.",
    ),
    Binding::new(
        &["e"],
        Ctxs::of(&[Ctx::Changes]),
        RankBy(|s| (s.changes_at.lists_files() && (s.file_row() || s.folder().is_some())).then_some(7)),
        By(|s| {
            if !s.changes_at.lists_files()
                || matches!(s.changes_at.drill(), Some(ChangesDrill::Range { .. }))
            {
                return None;
            }
            match (s.file_row(), s.folder()) {
                (true, _) => Some("edit file"),
                (_, Some(_)) => Some(EDIT_FOLDER),
                _ => None,
            }
        }),
        "Open the file under the cursor in $EDITOR, or on a folder the editor with that folder as its directory.",
    ),
    Binding::new(
        &["`"],
        Ctxs::of(&[Ctx::Changes]),
        RankBy(|s| (s.lists_changes() && s.changes_at.lists_files()).then_some(3)),
        By(|s| {
            (s.lists_changes() && s.changes_at.lists_files()).then_some(
                if s.changes_view == ChangesView::Tree {
                    "flat"
                } else {
                    "tree"
                },
            )
        }),
        "Switch [3] between the directory tree and the flat list of files. The choice lasts for the session.",
    ),
    Binding::new(
        &["-", "="],
        Ctxs::of(&[Ctx::Changes]),
        Hidden,
        By(|s| {
            (s.lists_changes() && s.changes_at.lists_files() && s.changes_view == ChangesView::Tree)
                .then_some("fold all / unfold all")
        }),
        "Collapse every folder in [3], or expand them all.",
    ),
    Binding::new(
        &["-"],
        Ctxs::of(&[Ctx::Changes]),
        Hidden,
        By(|s| (s.branch_fold() == Some(Fold::Open)).then_some("collapse")),
        "Collapse the stack you are in to its lowest branch, which says how many are on top of it, how many of them all need work (!) and how many have checks running (~). Among the finished branches it collapses those.",
    ),
    Binding::new(
        &["="],
        Ctxs::of(&[Ctx::Changes]),
        Hidden,
        By(|s| (s.branch_fold() == Some(Fold::Closed)).then_some("expand")),
        "Expand the collapsed stack or the finished branches.",
    ),
    Binding::new(
        &["y"],
        Ctxs::of(&[Ctx::Changes]),
        RankBy(|s| {
            (s.changes_at.is(ChangesTab::Commits) && s.diff()).then_some(5)
        }),
        By(|s| {
            (s.changes_at.is(ChangesTab::Commits) && s.diff())
                .then_some("copy sha")
        }),
        "Copy the selected commit's sha to the clipboard.",
    ),
    Binding::new(
        &["y"],
        Ctxs::of(&[Ctx::Main]),
        RankBy(|s| {
            if s.branch() {
                Some(5)
            } else {
                (s.diff() || s.activity().is_some() || s.subagent_row()).then_some(3)
            }
        }),
        By(|s| {
            if s.branch() {
                Some(match s.reading {
                    Reading::Branch(
                        BranchRow::Link
                        | BranchRow::Check { has_url: true }
                        | BranchRow::Thread { has_url: true },
                    ) => "copy url",
                    Reading::Branch(
                        BranchRow::Check { has_url: false }
                        | BranchRow::Thread { has_url: false },
                    ) => "copy note",
                    Reading::Branch(BranchRow::Commit) => "copy sha",
                    _ => "copy path",
                })
            } else if s.diff() {
                Some(if s.reading == Reading::Diff(Lines::Range) { "copy lines" } else { "copy path:line" })
            } else if s.reads_log() {
                Some("copy entry")
            } else if s.activity().is_some() {
                Some("copy message")
            } else {
                s.subagent_row().then_some("copy entry")
            }
        }),
        "Copy to the clipboard through the terminal (OSC 52): path:line or the selected lines of a diff, a commit's sha or an uncommitted file's path, the agent's message, or the log entry under the cursor.",
    ),
    Binding::new(
        &["V"],
        Ctxs::of(&[Ctx::Main]),
        Hidden,
        By(|s| s.diff().then_some("select lines")),
        "Start or end a selection of lines at the cursor. c then comments on all of them, and Esc drops the selection.",
    ),
    Binding::new(
        &["⏎"],
        Ctxs::of(&[Ctx::Main]),
        RankBy(|s| matches!(s.reading, Reading::Branch(BranchRow::Commit | BranchRow::Other)).then_some(9)),
        By(|s| matches!(s.reading, Reading::Branch(BranchRow::Commit | BranchRow::Other)).then_some("open")),
        "Open the commit under the cursor: the files it changed with each diff against its parent. On an uncommitted file it opens that file's diff. Esc goes back to the branch.",
    ),
    Binding::new(
        &["e"],
        Ctxs::of(&[Ctx::Main]),
        RankBy(|s| (s.diff() && s.changes_on_head).then_some(7)),
        By(|s| (s.diff() && s.changes_on_head).then_some("edit line")),
        "Open the file in $EDITOR at the line under the cursor. A removed line opens at the line that now follows it. Not available in a commit's or non-HEAD branch's diff.",
    ),
    Binding::new(
        &["e"],
        Ctxs::of(&[Ctx::Activity, Ctx::Main]),
        RankBy(|s| (s.subagent_row() || s.reads_activity()).then_some(7)),
        By(|s| (s.subagent_row() || s.reads_activity()).then_some("edit transcript")),
        "Open the subagent's transcript, or from [0] the activity, as Markdown in $EDITOR, at the entry under the cursor.",
    ),
    Binding::new(
        &["⏎"],
        Ctxs::of(&[Ctx::Main]),
        RankBy(|s| s.reads_entries().then_some(8)),
        By(|s| match s.jump {
            Some(crate::log::Jump::Subagent(_)) => Some("open subagent"),
            Some(crate::log::Jump::File(_)) => Some("open diff"),
            None => s.reads_entries().then_some("fold"),
        }),
        "Expand or collapse the log entry under the cursor: the whole prompt or text, a call's input and result, or a run of calls. On a call that started a subagent it opens the subagent's log, and on an edit or a touched file it opens the file's diff in [3]. Esc goes back to the activity.",
    ),
    Binding::new(
        &["=", "-"],
        Ctxs::of(&[Ctx::Main]),
        Hidden,
        By(|s| s.reads_entries().then_some("expand all / collapse all")),
        "Expand every entry of a log, or collapse them all. Folded phases of an activity open too.",
    ),
    Binding::new(
        &["e"],
        PANELS,
        RankBy(|s| match s.ctx {
            Ctx::Agents => Some(0),
            Ctx::Activity | Ctx::Changes => Some(7),
            Ctx::Main | Ctx::Peek => None,
        }),
        By(|s| {
            let place = s.agent().map(|a| a.place);
            let anything = !matches!(s.selected, Selected::Nothing);
            let offered = match s.ctx {
                Ctx::Agents => anything,
                Ctx::Activity => place == Some(WorkPlace::OwnFolder) && !s.subagent_row(),
                Ctx::Changes => {
                    (place == Some(WorkPlace::OwnFolder) && !s.subagent_row())
                        || (s.changes_at.is(ChangesTab::Branches)
                            && s.branch_is_head())
                }
                Ctx::Main => {
                    anything
                        && !s.subagent_row()
                        && !s.diff()
                        && !s.reads_activity()
                        && (!s.branch() || s.branch_is_head())
                }
                Ctx::Peek => false,
            };
            offered.then_some(match place {
                Some(WorkPlace::OwnFolder) => EDIT_FOLDER,
                Some(WorkPlace::Checkout) | None => "edit checkout",
            })
        }),
        "Open the agent's checkout (or the repo's) in $EDITOR, or the folder of an agent with no repo.",
    ),
    Binding::new(
        &["E"],
        PANELS,
        Hidden,
        By(|s| (!matches!(s.selected, Selected::Nothing)).then_some("scrollback")),
        "Open what the selected agent's terminal shows and has scrolled off, as text in $EDITOR at the end.",
    ),
    Binding::new(
        &["[", "]"],
        AGENTS,
        RankBy(|_| Some(6)),
        By(|s| Some(s.next_tab)),
        "Cycle [1]'s tabs: needs you, all agents, the repo, pinned. The footer names the next one.",
    ),
    Binding::new(
        &["[", "]"],
        Ctxs::of(&[Ctx::Activity]),
        RankBy(|_| Some(4)),
        By(|s| Some(s.next_activity_tab)),
        "Cycle [2]'s tabs: Activity (prompt, subagents and background commands) and Commands (background commands only).",
    ),
    Binding::new(
        &["[", "]"],
        Ctxs::of(&[Ctx::Changes]),
        RankBy(|s| (s.lists_changes() && s.changes_at.drill().is_none()).then_some(4)),
        By(|s| (s.lists_changes() && s.changes_at.drill().is_none()).then_some(s.next_changes_tab)),
        "Cycle [3]'s tabs: Files (uncommitted working-tree files), Branches (as they were started from each other, with PR status and ↑ for anything only this machine has) and Commits (commits on the selected branch).",
    ),
    Binding::new(
        &["[", "]"],
        Ctxs::of(&[Ctx::Main]),
        RankBy(|s| s.diff().then_some(7)),
        By(|s| s.diff().then_some("hunk")),
        "Jump to the previous or next hunk of the diff.",
    ),
    Binding::new(
        &["[", "]"],
        Ctxs::of(&[Ctx::Main]),
        RankBy(|s| s.reads_entries().then_some(7)),
        By(|s| s.reads_entries().then_some(if s.subagent_row() { "message" } else { "phase" })),
        "Move the entry cursor to the first entry of the previous or next phase of the activity. A subagent's log has no folded phases, so there it goes to the previous or next message, or the first call after a queued message or a compaction. It stays put at the first or last, and going back from inside a phase goes to its start.",
    ),
    Binding::new(
        &["."],
        PANELS,
        RankBy(|s| (s.ctx == Ctx::Agents && matches!(s.toggle, Toggle::Worth(_))).then_some(1)),
        By(|s| match s.toggle {
            Toggle::Absent => None,
            Toggle::Offered(label) | Toggle::Worth(label) => Some(label),
        }),
        "Show every checkout, or only those with a session. One-offs are always listed, and their own tab doesn't take the key. The pinned tab always lists every pin, and needs you every agent waiting.",
    ),
    Binding::new(
        &["Esc"],
        Ctxs::of(&[Ctx::Activity, Ctx::Changes, Ctx::Main]),
        at(9),
        Say("back"),
        "Go one level out: a focused document in [0] returns to its panel, or to the activity it was opened from. A drilled-in branch or commit in [3] pops back to Branches or Commits. [2] and [3] return to [1].",
    )
    .with(&["Backspace"]),
    Binding::new(
        &["i"],
        EVERYWHERE,
        RankBy(|s| {
            (s.on_agent() && matches!(s.ctx, Ctx::Activity | Ctx::Changes | Ctx::Main))
                .then_some(if s.diff() { 4 } else { 8 })
        }),
        By(|s| match s.window() {
            Some(Window::Here) => Some("enter"),
            Some(Window::MovesHere) => Some(MOVE_HERE),
            Some(Window::Elsewhere) | None => None,
        }),
        "Enter the selected agent from any panel. On an agent open in another window it moves here from [1] only, where its row says so.",
    ),
    Binding::new(
        &["s"],
        EVERYWHERE,
        RankBy(|s| match s.bulk() {
            Some(_) => Some(8),
            None => s.can(|a| a.send).then_some(match s.reply {
                Quoting::Asks(_) => 9,
                Quoting::Yes | Quoting::No => 7,
            }),
        }),
        Label::Bulk {
            verb: "send to",
            single: |s| {
                let agent = s.agent()?;
                Some(match (s.reply, agent.draft) {
                    (Quoting::Asks(ask), _) => ask.hint(),
                    (Quoting::Yes | Quoting::No, Draft::Comments) => "send review",
                    (Quoting::Yes, Draft::Empty) => "reply",
                    (Quoting::No, Draft::Empty) => "send",
                })
            },
        },
        "Compose a message to the selected agent without attaching. It is typed at once, and refused only while the agent is asking, its session is starting, or it ended. The box wraps and grows with the text. alt-Enter, ctrl-J and shift-Enter add a line, Enter sends, and the arrows move the caret. What you typed stays for the next s: Esc keeps it and ctrl-U clears it. With the entry cursor on an entry in [0]'s activity or a subagent's log it reads reply: the entry's first line shows above the input and goes before your message, only when you typed one. Backspace on empty text drops the quote. In a peek it always sends without a quote. Review comments drafted for the agent go after the message. ctrl-V in the box types the agent's image-paste key now (Claude Code documents Ctrl+V as pasting an image from the clipboard), under the same refusals and one at a time. Which machine's clipboard the agent reads isn't documented, and is presumably the one it runs on, which over SSH or for a remote agent is not your local clipboard. The key is written before the message. Its documentation doesn't say whether the attach is asynchronous or whether text typed after it stays with the image. The box and its text stay. A text paste in NAV opens the box with the pasted text, unsent. On a branch that lost the one it is on, write a request to move it, or to fetch what it is on. A message you were writing opens instead.",
    ),
    Binding::new(
        &["v"],
        EVERYWHERE,
        RankBy(|s| (s.ctx != Ctx::Peek && s.can(|a| a.peek) == Avail::Offered).then_some(5)),
        By(|s| match s.ctx {
            Ctx::Peek => Some("close"),
            _ => s.on_agent().then_some("peek"),
        }),
        "Float the agent's live terminal over everything, read-only. Nothing you type reaches it.",
    ),
    Binding::new(
        &["Esc"],
        Ctxs::of(&[Ctx::Peek]),
        at(9),
        Say("close"),
        "Close the peek. v does too.",
    ),
    Binding::new(
        &["h", "l"],
        PANELS,
        Hidden,
        Say("prev / next panel"),
        "Focus the previous or next left panel, [1] to [3], wrapping and skipping one with nothing to focus. From [0] it continues from the panel [0] came from.",
    )
    .with(&["⇧Tab", "Tab"]),
    Binding::new(
        &["1", "2", "3"],
        PANELS,
        Hidden,
        Say("focus panel"),
        "Focus [1] the fleet, [2] the activity or [3] Files · Branches · Commits.",
    ),
    Binding::new(
        &["j", "k"],
        PANELS,
        RankBy(|s| (s.ctx == Ctx::Main).then_some(8)),
        By(|s| {
            Some(match (s.ctx, s.diff() || s.branch()) {
                (Ctx::Main, true) if s.branch() => "move",
                (Ctx::Main, true) => "line",
                (Ctx::Main, false) => "scroll",
                _ => "move",
            })
        }),
        "Move the selection or cursor in the focused panel, or scroll [0] when it has the keys.",
    )
    .with(&["↓", "↑"]),
    Binding::new(
        &["g"],
        PANELS,
        Hidden,
        Say("first"),
        "Jump to the first row, or the top of [0].",
    )
    .with(&["Home"]),
    Binding::new(
        &["G"],
        PANELS,
        RankBy(|s| (s.ctx == Ctx::Main).then_some(if s.paused() { 9 } else { 6 })),
        By(|s| {
            Some(match (s.ctx, s.paused()) {
                (Ctx::Main, true) => "follow",
                (Ctx::Main, false) => "end",
                _ => "last",
            })
        }),
        "Jump to the last row, or the end of [0]. While a transcript is paused it resumes following.",
    )
    .with(&["End"]),
    Binding::new(
        &["⌃D", "⌃U"],
        PANELS,
        Hidden,
        Say("half page"),
        "Half a page of the list, or of [0] from [2] and [3]. In [1] with an agent shown in [0], scroll it (wheel notches, if it reports the mouse).",
    ),
    Binding::new(
        &["PgDn", "PgUp"],
        PANELS,
        Hidden,
        Say("page"),
        "A page of the focused panel as last drawn.",
    ),
    Binding::new(
        &["Space"],
        PANELS,
        RankBy(|s| Some(if s.ctx == Ctx::Agents { 6 } else { 4 })),
        Say("switch"),
        "Fuzzy switcher over every agent, by name, repo, branch or open PR (number, title or a pasted link). Enter selects the pick and shows it in [0], starting or resurrecting it first if needed. ⏎ or i then enters it.",
    )
    .with(&["/"]),
    Binding::new(
        &["m"],
        PANELS,
        RankBy(|s| s.pin_key().map(|_| 3)),
        By(Situation::pin_key),
        "Pin the agent to the pinned tab, or unpin it.",
    ),
    Binding::new(
        &["n"],
        PANELS,
        at(4),
        Say("new"),
        "New agent: a prompt, a name and a repo, which is searched for by name or given as a path. Tab completes the folders of a path. In an idle worktree it starts an agent there.",
    ),
    Binding::new(
        &["c"],
        Ctxs::of(&[Ctx::Main]),
        RankBy(|s| s.diff().then_some(8)),
        By(|s| s.diff().then_some("comment")),
        "Add a comment on the line, or the selected lines, to this agent's review. s sends every comment as one message, typed at once and held under the same conditions as any message.",
    ),
    Binding::new(
        &["c"],
        LEFT_PANELS,
        Hidden,
        Say("check out"),
        "Check out a branch or a GitHub PR link for review in its own worktree.",
    ),
    Binding::new(
        &["d"],
        PANELS,
        RankBy(|s| match s.bulk() {
            Some(_) => Some(7),
            None => s.can(|a| a.kill).then_some(2),
        }),
        Label::Bulk {
            verb: "kill",
            single: |s| s.can(|a| a.kill).then_some("kill"),
        },
        "Kill the agent's session, and any background session known to be its own, after confirming. The conversation survives and attaching resumes it.",
    ),
    Binding::new(
        &["D"],
        PANELS,
        RankBy(|s| match s.bulk() {
            Some(_) => Some(6),
            None => s.can(|a| a.remove).then_some(s.row_rank()),
        }),
        Label::Bulk {
            verb: "remove",
            single: |s| s.can(|a| a.remove).then_some("remove"),
        },
        "Remove the worktree and the branches the agent created, or the folder of an agent with no repo, with its session, any background session known to be its own and its scratch directory unless they may belong to another agent. It lists each branch and anything that would be lost and asks first. In a repo's main checkout it also lists the local branches, and deletes the ones you select.",
    ),
    Binding::new(
        &["M"],
        PANELS,
        RankBy(|s| s.moves().then_some(s.row_rank())),
        By(|s| s.moves().then_some("move")),
        "Turn the folder of an agent with no repo into a new repo at the path or name you type, where Tab completes folders, after showing what is stopped. Or choose a repo you have, where Tab writes its path: another agent starts there, told what this one was asked and where what it left is.",
    ),
    Binding::new(
        &["r"],
        PANELS,
        RankBy(|s| match s.bulk() {
            Some(_) => Some(7),
            None => s.can(|a| a.restart).then_some(0),
        }),
        Label::Bulk {
            verb: "restart",
            single: |s| s.can(|a| a.restart).then_some("restart"),
        },
        "Restart the agent's harness so it runs the installed version, then resume its conversation. It asks first only if that would interrupt the agent or close another window showing it.",
    ),
    Binding::new(
        &["R"],
        PANELS,
        Hidden,
        Say("restart all"),
        "Restart every agent's harness, resuming each conversation. It lists the agents it would interrupt and asks first. An exited agent whose harness still runs has it stopped and stays exited.",
    ),
    Binding::new(
        &["H"],
        PANELS,
        Hidden,
        By(|s| {
            (s.marked.is_none() && s.can(|a| a.switch_harness) == Avail::Offered)
                .then_some("switch harness")
        }),
        "Switch the agent to another harness, which stops its session. Asks first if that would interrupt it.",
    ),
    Binding::new(
        &["x", "{actions}"],
        PANELS,
        RankBy(|s| s.can(|a| a.actions).then_some(0)),
        By(|s| s.on_agent().then_some("actions")),
        "Run one of the actions from config.toml on the agent. The actions chord from [keys], when set, opens the same menu from any panel and from an agent's terminal without sending the chord to the agent, and Esc returns to where you were.",
    ),
    Binding::new(
        &["a"],
        PANELS,
        Hidden,
        Say("select next needing you"),
        "Go to the inbox on the agent that needs you most, asking, then failed, then finished, and show it in [0]. ⏎ or i enters it. The count at the right edge says how many.",
    ),
    Binding::new(
        &["{", "}"],
        PANELS,
        Hidden,
        Say("prev / next repo"),
        "Move to the previous or next repo.",
    ),
    Binding::new(
        &["p"],
        PANELS,
        SPARE,
        Say("add repos"),
        "Add a repo, or a folder of them, by its path, where Tab completes folders. A folder is saved in the config. Or focus a repo you have.",
    ),
    Binding::new(
        &["N"],
        PANELS,
        SPARE,
        Say("one-off"),
        "New one-off, an agent with no repo in an empty folder of its own. Type what you want and Enter starts it. The keys that edit the text are those of s. Esc keeps it for the next N.",
    ),
    Binding::new(
        &["+", "_"],
        PANELS,
        Hidden,
        Say("[0] wide / back"),
        "Give [0] the full width, or put it back.",
    ),
    Binding::new(
        &["q"],
        PANELS,
        Hidden,
        Say("quit"),
        "Quit. Agents keep running. It confirms first when review comments are drafted or a message is written and not yet typed.",
    ),
    Binding::new(
        &["?"],
        PANELS,
        at(9),
        Say("keys"),
        "This list.",
    ),
    Binding::new(
        &["{nav}"],
        Ctxs::of(&[Ctx::Activity, Ctx::Changes, Ctx::Main]),
        Hidden,
        Say("enter"),
        "In NAV on an agent, enter it: the request ⏎ makes, with the same checks and refusals. In an agent's terminal, leave it and go back to NAV on that agent. On a repo or with no agent selected it does nothing.",
    ),
    Binding::new(
        &["{focus_left}"],
        MAIN,
        at(4),
        Say("panels"),
        "From [0] on a document, back to the panel you were last in. From an agent's terminal, leave it for that panel without sending the chord to the agent. In [1], [2] and [3] it does nothing. Off unless [keys] focus_left is set.",
    ),
    Binding::new(
        &["{focus_right}"],
        LEFT_PANELS,
        at(4),
        Say("to [0]"),
        "Focus [0]. When [0] shows the agent's terminal it enters the agent exactly as ⏎ does, including moving here from another window. In [0] and in an agent's terminal it does nothing. Off unless [keys] focus_right is set.",
    ),
];

#[derive(Debug, Clone)]
pub struct Row {
    pub keys: String,
    pub label: Cow<'static, str>,
    pub long: Cow<'static, str>,
}

/// Every key the table binds in `ctx`, for the test that presses them.
#[cfg(test)]
pub fn keys_in(ctx: Ctx) -> Vec<&'static str> {
    BINDINGS
        .iter()
        .filter(|b| b.contexts.has(ctx))
        .flat_map(Binding::all_keys)
        .collect()
}

pub struct FooterHint {
    pub keys: String,
    pub label: Cow<'static, str>,
    pub rank: Priority,
}

/// The footer's candidates in table order, one per key and label. The
/// caller drops the lowest ranked until the rest fit.
pub fn footer(s: &Situation, spelling: &Spelling) -> Vec<FooterHint> {
    let mut out: Vec<FooterHint> = Vec::new();
    for b in BINDINGS {
        let (Some(label), Some(rank)) = (b.label_in(s), b.rank_in(s)) else {
            continue;
        };
        let Some(keys) = spelling.keys(b.keys.iter().copied(), "/") else {
            continue;
        };
        if !out.iter().any(|h| h.keys == keys && h.label == label) {
            out.push(FooterHint { keys, label, rank });
        }
    }
    out
}

/// The help's rows for the focused context: its own keys, then the global
/// ones, both narrowed to what `filter` appears in, case-insensitively.
#[derive(Debug, Clone, Default)]
pub struct Help {
    pub local: Vec<Row>,
    pub global: Vec<Row>,
}

impl Help {
    pub fn len(&self) -> usize {
        self.local.len() + self.global.len()
    }

    pub fn get(&self, i: usize) -> Option<&Row> {
        self.local
            .get(i)
            .or_else(|| self.global.get(i.checked_sub(self.local.len())?))
    }
}

pub fn help(s: &Situation, spelling: &Spelling, filter: &str) -> Help {
    let needle = filter.to_lowercase();
    let mut help = Help::default();
    for b in BINDINGS {
        let Some(label) = b.label_in(s) else {
            continue;
        };
        let Some(keys) = spelling.keys(b.all_keys(), " ") else {
            continue;
        };
        if !needle.is_empty()
            && !keys.to_lowercase().contains(&needle)
            && !label.to_lowercase().contains(&needle)
        {
            continue;
        }
        let row = Row {
            keys,
            label,
            long: says(b.long),
        };
        if b.local() {
            help.local.push(row);
        } else {
            help.global.push(row);
        }
    }
    help
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyspec::Keyboard;

    fn agent_keys() -> AgentKeys {
        AgentKeys {
            place: WorkPlace::Checkout,
            enter: Some("enter"),
            kill: Avail::Offered,
            remove: Avail::Offered,
            restart: Avail::Offered,
            moves: Avail::Offered,
            switch_harness: Avail::Absent,
            send: Avail::Offered,
            peek: Avail::Offered,
            actions: Avail::Offered,
            window: Window::Here,
            pin: Pin::Unpinned,
            draft: Draft::Empty,
            mark: Mark::Unmarked,
        }
    }

    fn hint(s: &Situation, key: &str) -> Option<String> {
        footer(s, &Spelling::default())
            .into_iter()
            .find(|h| h.keys == key)
            .map(|h| h.label.into_owned())
    }

    fn situation(ctx: Ctx) -> Situation {
        Situation {
            ctx,
            selected: Selected::Agent(agent_keys()),
            reading: Reading::Subagent,
            changes_row: ChangesRow::File,
            changes_view: ChangesView::Tree,
            changes_list: ChangesList::Files,
            group: None,
            feed: Feed::Following,
            toggle: Toggle::Worth("show all"),
            jump: None,
            reply: Quoting::No,
            next_tab: "tab: agents",
            next_activity_tab: "tab: commands",
            changes_at: ChangesAt::default(),
            changes_on_head: true,
            next_changes_tab: "tab: branches",
            marked: None,
            branch_target: BranchTarget::Branch {
                is_head: true,
                has_pr: true,
                within: None,
            },
            other_shows: None,
            in_repo: Avail::Offered,
        }
    }

    #[test]
    fn brackets_name_the_next_tab_of_whichever_panel_has_the_keys() {
        let label = |ctx| {
            BINDINGS
                .iter()
                .find(|b| b.keys == ["[", "]"] && b.contexts.has(ctx))
                .and_then(|b| b.label_in(&situation(ctx)))
        };
        assert_eq!(label(Ctx::Agents).as_deref(), Some("tab: agents"));
        assert_eq!(label(Ctx::Activity).as_deref(), Some("tab: commands"));
        assert_eq!(label(Ctx::Changes).as_deref(), Some("tab: branches"));
    }

    const CTXS: [Ctx; 5] = [
        Ctx::Agents,
        Ctx::Activity,
        Ctx::Changes,
        Ctx::Main,
        Ctx::Peek,
    ];

    #[test]
    fn enter_in_the_activity_names_where_it_goes_and_e_edits_its_transcript_not_the_checkout() {
        use crate::log::Jump;
        use agent_core::activity::AgentId;
        let on_an_activity = |jump| Situation {
            reading: Reading::Activity(ActivityDoc::Log),
            jump,
            ..situation(Ctx::Main)
        };
        let enter = |s: &Situation| hint(s, "⏎");
        assert_eq!(enter(&on_an_activity(None)).as_deref(), Some("fold"));
        assert_eq!(
            enter(&on_an_activity(Some(Jump::Subagent(AgentId::new("a"))))).as_deref(),
            Some("open subagent")
        );
        assert_eq!(
            enter(&on_an_activity(Some(Jump::File("a.rs".into())))).as_deref(),
            Some("open diff")
        );
        let help = help(&on_an_activity(None), &Spelling::default(), "");
        let labels: Vec<_> = help.local.iter().chain(&help.global).collect();
        assert!(
            labels
                .iter()
                .any(|r| r.keys == "e" && r.label == "edit transcript")
        );
        assert!(labels.iter().all(|r| r.label != "edit checkout"));
    }

    #[test]
    fn restart_is_offered_where_the_agent_can_be_restarted_and_restart_all_only_in_the_help() {
        let on = |restart| Situation {
            selected: Selected::Agent(AgentKeys {
                restart,
                ..agent_keys()
            }),
            ..situation(Ctx::Agents)
        };
        assert_eq!(hint(&on(Avail::Offered), "r").as_deref(), Some("restart"));
        assert_eq!(hint(&on(Avail::Absent), "r"), None);
        assert_eq!(hint(&on(Avail::Offered), "R"), None, "R is help only");
        let listed = help(&on(Avail::Offered), &Spelling::default(), "");
        assert!(
            listed
                .local
                .iter()
                .chain(&listed.global)
                .any(|r| r.keys == "R" && r.label == "restart all")
        );
    }

    #[test]
    fn enter_reads_move_here_on_an_agent_open_elsewhere_and_only_in_the_list() {
        let label = hint;
        let elsewhere = |ctx| Situation {
            selected: Selected::Agent(AgentKeys {
                window: if ctx == Ctx::Agents {
                    Window::MovesHere
                } else {
                    Window::Elsewhere
                },
                enter: Some("move here"),
                ..agent_keys()
            }),
            ..situation(ctx)
        };
        assert_eq!(
            label(&elsewhere(Ctx::Agents), "⏎").as_deref(),
            Some("move here")
        );
        assert_eq!(
            label(&elsewhere(Ctx::Peek), "⏎").as_deref(),
            Some("leave paused")
        );
        assert_eq!(label(&elsewhere(Ctx::Main), "i"), None);
        let help = help(&elsewhere(Ctx::Agents), &Spelling::default(), "");
        assert!(
            help.local
                .iter()
                .chain(&help.global)
                .any(|r| r.keys == "i" && r.label == "move here")
        );
    }

    #[test]
    fn the_footer_never_repeats_a_hint_in_any_context() {
        for ctx in CTXS {
            let hints = footer(&situation(ctx), &Spelling::default());
            for (i, a) in hints.iter().enumerate() {
                for b in &hints[i + 1..] {
                    assert!(
                        a.keys != b.keys && a.label != b.label,
                        "{ctx:?}: {} {} and {} {}",
                        a.keys,
                        a.label,
                        b.keys,
                        b.label
                    );
                }
            }
        }
    }

    #[test]
    fn the_help_lists_a_panels_own_keys_before_the_global_ones() {
        for ctx in CTXS {
            let help = help(&situation(ctx), &Spelling::default(), "");
            assert!(!help.local.is_empty(), "{ctx:?} has keys of its own");
            assert!(!help.global.is_empty(), "{ctx:?}");
            let all: Vec<&str> = (0..help.len())
                .filter_map(|i| help.get(i))
                .map(|r| r.keys.as_str())
                .collect();
            assert_eq!(all.len(), help.local.len() + help.global.len());
        }
        let detail = help(&situation(Ctx::Activity), &Spelling::default(), "");
        assert!(detail.local.iter().any(|r| r.label == "open"));
        assert!(detail.local.iter().any(|r| r.label == "edit transcript"));
        assert!(detail.global.iter().all(|r| r.label != "open"));
        let agents = help(&situation(Ctx::Agents), &Spelling::default(), "");
        assert!(agents.local.iter().any(|r| r.label == "enter"));
        assert!(agents.local.iter().all(|r| r.label != "edit file"));
    }

    #[test]
    fn the_help_names_the_configured_nav_key_and_no_other() {
        let s = situation(Ctx::Agents);
        let configured: agent_core::config::Config =
            "[keys]\nnav = 'alt-x'".parse().expect("parses");
        let spelling = Spelling::of(&Sendable::resolve(configured.keys, Keyboard::Legacy));
        let listed = help(&s, &spelling, "");
        let keys: Vec<_> = listed
            .local
            .iter()
            .chain(&listed.global)
            .map(|r| r.keys.as_str())
            .collect();
        assert!(keys.iter().any(|k| k.contains("alt-x")), "{keys:?}");
        assert!(
            keys.iter().all(|k| !k.contains("⌃]") && !k.contains("⌃\\")),
            "{keys:?}"
        );
    }

    fn spelt(keys: &str) -> Spelling {
        let config: agent_core::config::Config = format!("[keys]\n{keys}").parse().expect("parses");
        Spelling::of(&Sendable::resolve(config.keys, Keyboard::Legacy))
    }

    const ALL_CHORDS: &str = "focus_left = 'alt-h'\nfocus_right = 'alt-l'\nactions = 'alt-x'";

    fn chord_hints(ctx: Ctx, spelling: &Spelling) -> Vec<(String, String)> {
        footer(&situation(ctx), spelling)
            .into_iter()
            .filter(|h| h.keys.contains("alt-"))
            .map(|h| (h.keys, h.label.into_owned()))
            .collect()
    }

    #[test]
    fn no_chord_is_in_the_footer_or_the_help_while_the_config_leaves_them_off() {
        let off = Spelling::default();
        for ctx in [
            Ctx::Agents,
            Ctx::Activity,
            Ctx::Changes,
            Ctx::Main,
            Ctx::Peek,
        ] {
            assert_eq!(chord_hints(ctx, &off), Vec::new(), "{ctx:?}");
            let listed = help(&situation(ctx), &off, "");
            assert!(
                listed
                    .local
                    .iter()
                    .chain(&listed.global)
                    .all(|r| !r.keys.contains("alt-")),
                "{ctx:?}"
            );
        }
    }

    #[test]
    fn the_focus_chords_are_a_footer_hint_only_where_they_do_something() {
        let on = spelt(ALL_CHORDS);
        let hint = |keys: &str, label: &str| (keys.to_string(), label.to_string());
        for ctx in [Ctx::Agents, Ctx::Activity, Ctx::Changes] {
            assert!(
                chord_hints(ctx, &on).contains(&hint("alt-l", "to [0]")),
                "{ctx:?}"
            );
            assert!(
                !chord_hints(ctx, &on).contains(&hint("alt-h", "panels")),
                "{ctx:?}"
            );
        }
        assert!(chord_hints(Ctx::Main, &on).contains(&hint("alt-h", "panels")));
        assert!(!chord_hints(Ctx::Main, &on).contains(&hint("alt-l", "to [0]")));
        assert_eq!(chord_hints(Ctx::Peek, &on), Vec::new());
        let only_left = spelt("focus_left = 'alt-h'");
        assert_eq!(chord_hints(Ctx::Agents, &only_left), Vec::new());
    }

    #[test]
    fn the_help_lists_each_chord_where_it_applies_and_never_in_the_peek() {
        let on = spelt(ALL_CHORDS);
        let has = |ctx, keys: &str| {
            let listed = help(&situation(ctx), &on, "");
            listed
                .local
                .iter()
                .chain(&listed.global)
                .any(|r| r.keys.contains(keys))
        };
        for ctx in [Ctx::Agents, Ctx::Activity, Ctx::Changes] {
            assert!(has(ctx, "alt-l"), "{ctx:?}");
            assert!(!has(ctx, "alt-h"), "{ctx:?}");
        }
        assert!(has(Ctx::Main, "alt-h"));
        assert!(!has(Ctx::Main, "alt-l"));
        for key in ["alt-h", "alt-l", "alt-x"] {
            assert!(!has(Ctx::Peek, key), "{key}");
        }
    }

    #[test]
    fn the_table_names_every_configurable_key_and_every_placeholder_is_a_key() {
        for field in KeyField::ALL {
            let placeholder = format!("{{{field}}}");
            assert!(
                BINDINGS
                    .iter()
                    .flat_map(Binding::all_keys)
                    .any(|key| key.split(' ').any(|word| word == placeholder)),
                "{placeholder}"
            );
        }
        let spelling = spelt(ALL_CHORDS);
        for key in BINDINGS.iter().flat_map(Binding::all_keys) {
            let spelt = spelling.key(key).expect("every default key is on");
            let unresolved = spelt
                .split(' ')
                .any(|word| word.len() > 1 && word.starts_with('{') && word.ends_with('}'));
            assert!(!unresolved, "{key} is spelt {spelt}");
        }
    }

    #[test]
    fn the_filter_matches_keys_and_descriptions_in_any_case() {
        let s = situation(Ctx::Agents);
        let by_label = help(&s, &Spelling::default(), "PEEK");
        assert!(by_label.global.iter().any(|r| r.keys == "v"));
        let by_key = help(&s, &Spelling::default(), "pgdn");
        assert_eq!(by_key.len(), 1);
        assert_eq!(help(&s, &Spelling::default(), "zzzz").len(), 0);
        assert!(help(&s, &Spelling::default(), "").len() > by_label.len());
    }

    #[test]
    fn the_same_key_is_never_bound_twice_in_one_context() {
        for ctx in CTXS {
            let s = situation(ctx);
            let mut seen: Vec<&str> = Vec::new();
            for b in BINDINGS.iter().filter(|b| b.label_in(&s).is_some()) {
                for key in b.all_keys() {
                    assert!(!seen.contains(&key), "{ctx:?} binds {key} twice");
                    seen.push(key);
                }
            }
        }
    }

    #[test]
    fn changes_offers_no_tab_tree_or_folds_for_an_agent_with_no_repo() {
        let mut m = crate::fixtures::fleet_beside(5, &["stats"]);
        m.enter_changes();
        let offered = |m: &mut Model, agent: &str| {
            m.set_cursor(crate::model::Cursor::Entry(crate::fixtures::name(agent)));
            m.enter_changes();
            m.changes_view = ChangesView::Tree;
            let s = Situation::of(m);
            let labels = BINDINGS.iter().filter_map(|b| b.label_in(&s));
            labels.map(Cow::into_owned).collect::<Vec<_>>()
        };
        let kept = ["tab: branches", "flat", "fold all / unfold all"];
        let ordinary = offered(&mut m, "auth-refresh-2");
        for label in kept {
            assert!(ordinary.iter().any(|l| l == label), "{label}: {ordinary:?}");
        }
        let folder = offered(&mut m, "stats");
        for label in kept {
            assert!(!folder.iter().any(|l| l == label), "{label}: {folder:?}");
        }
        let edits = |m: &mut Model, agent: &str| {
            m.set_cursor(crate::model::Cursor::Entry(crate::fixtures::name(agent)));
            m.panel = crate::model::Panel::Agents;
            let s = Situation::of(m);
            let labels = BINDINGS.iter().filter_map(|b| b.label_in(&s));
            labels
                .filter(|l| l.starts_with("edit"))
                .map(Cow::into_owned)
                .collect::<Vec<_>>()
        };
        assert_eq!(edits(&mut m, "auth-refresh-2"), ["edit checkout"]);
        assert_eq!(edits(&mut m, "stats"), ["edit folder"]);
    }
}
