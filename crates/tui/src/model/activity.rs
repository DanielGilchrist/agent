use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use agent_core::activity::{
    Activity, AgentId, BackgroundCommands, CommandLine, Hold, Origin as Asker,
    Running as RunningCommand, Subagent, TaskId, ToolId,
};
use agent_core::model::{Entry, EntryState};
use agent_core::names::SessionName;
use agent_core::transcript::{ActivityDetail, CallKind, Progress};
use agent_term::{ShownCommand, ShownName};

use super::{ChangesAt, Model, Panel, Presence, Ticket};
use crate::branches::{BranchSpot, Shows};
use crate::document::Hover;
use crate::output::OutputWatch;
use crate::touched::{self, Roots, TouchedFile};

/// Where the activity in [0] was when one of its entries took [0] elsewhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivitySpot {
    pub agent: SessionName,
    pub offset: usize,
    pub row: ActivityRow,
    /// Where [3] was, its cursor among the branches and what that showed.
    pub place: Box<ChangesAt>,
    pub branch: Option<BranchSpot>,
    pub shows: Shows,
}

/// The list panel a focused document in [0] came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    Activity { offset: usize, row: ActivityRow },
    Changes,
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

    /// The lines [2] takes for it, a heading included.
    pub fn height(&self) -> usize {
        let heading = self.tab == ActivityTab::Activity && self.commands.is_some();
        self.count() + usize::from(heading)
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
    Changes,
}

impl Origin {
    pub(super) fn into_panel(self) -> Panel {
        match self {
            Self::Activity { offset, row } => Panel::Agent { offset, row },
            Self::Changes => Panel::Changes,
        }
    }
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
        questions: Vec<agent_core::transcript::Question>,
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

impl Model {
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
                    running: !matches!(
                        detail.outcome,
                        agent_core::transcript::Outcome::Finished { .. }
                    ),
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

    /// The description of a subagent of the selected agent, as its row says it.
    pub fn subagent_label(&self, id: &AgentId) -> Option<&str> {
        self.subagent_rows()
            .into_iter()
            .find(|(listed, _)| *listed == id)
            .and_then(|(_, s)| s.label())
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
                agent_core::transcript::LogEntry::Called(c) if c.id == *call => Some(c),
                _ => None,
            })
            .filter(|c| c.kind != CallKind::Ask)
            .map(|c| Asking::Permission { call: c.id.clone() })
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

    /// Where the activity in [0] is, if the keys are on it.
    pub fn activity_spot(&self) -> Option<ActivitySpot> {
        let Panel::Main(Origin::Activity { offset, row }, _) = &self.panel else {
            return None;
        };
        let agent = self.selected_entry()?.name().clone();
        let tracked = self.tracked(&agent);
        Some(ActivitySpot {
            offset: *offset,
            row: row.clone(),
            place: Box::new(self.place.clone()),
            branch: tracked.and_then(|t| t.branch_spot.clone()),
            shows: tracked.map_or_default(|t| t.branch_shows.clone()),
            agent,
        })
    }

    /// Puts the keys back on the activity [0] was sent from, and [3] where it
    /// was then. Whether there is one.
    pub fn return_to_activity(&mut self) -> bool {
        let Some(spot) = self.panel.back().cloned() else {
            return false;
        };
        let (offset, row) = (spot.offset, spot.row);
        self.list_changes(*spot.place);
        let tracked = self.track(&spot.agent);
        tracked.branch_spot = spot.branch;
        tracked.branch_shows = spot.shows;
        self.panel = Panel::Main(Origin::Activity { offset, row }, None);
        true
    }

    /// Where `name`'s checkout is, for telling paths in it from others.
    pub fn roots(&self, name: &SessionName) -> Option<Roots> {
        let (_, entry) = self.snapshot()?.entry(name)?;
        let read = self.tracked(name)?.facts.as_ref()?;
        let real = read.last().and_then(|f| f.inspected.real_root.clone());
        Some(Roots::new(entry.path()?, real))
    }

    /// Works out what the activity in [0] has that takes more than a lookup,
    /// once per message: the files it touched and where `⏎` would go.
    pub(super) fn read_activity_files(&self, name: &SessionName) -> Option<ActivityFiles> {
        let detail = self.activity_detail(name)?;
        let roots = self.roots(name)?;
        let tracked = self.tracked(name)?;
        let facts = self.facts(name);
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

    pub fn activity(&self, name: &SessionName) -> Option<&Activity> {
        self.activities.as_ref()?.get(name)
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

    /// The selected agent's activity, which [0] shows while its terminal is
    /// left to another window.
    pub(super) fn elsewhere_activity(&self) -> Option<Hover> {
        let name = self.selected_entry()?.name();
        (self.pane.held_elsewhere() == Some(name)).then_some(())?;
        self.activity(name)?;
        Some(Hover::Activity(name.clone()))
    }

    /// How many subagents a live agent has running, if any.
    pub fn subagents(&self, entry: &Entry) -> Option<NonZeroUsize> {
        let EntryState::Live = entry.state() else {
            return None;
        };
        NonZeroUsize::new(self.activity(entry.name())?.running(self.clock.wall()))
    }

    /// Every checkout may have changed while the terminal was handed to a
    /// program, which fires no hook.
    pub fn suspect_unreported_changes(&mut self) {
        for tracked in self.agents.values_mut() {
            tracked.unreported = tracked.unreported.next();
        }
    }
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
        log: Result<Option<agent_core::transcript::Log>, crate::cause::Cause>,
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
        detail: Result<Option<ActivityDetail>, crate::cause::Cause>,
    ) {
        self.track(name).activity_view.watch.log = Some(detail);
    }

    /// How many subagents are being watched across every agent.
    pub fn watching(&self) -> usize {
        self.agents.values().map(|t| t.subagents.len()).sum()
    }

    /// Which row [2]'s cursor is on.
    pub fn row_at(&self) -> usize {
        self.activity_list().position()
    }
}
