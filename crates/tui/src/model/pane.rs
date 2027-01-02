use std::time::Instant;

use agent_core::activity::State;
use agent_core::names::SessionName;
use agent_core::sessions::{ClientId, Observation, Place};
use agent_term::{Emulator, TermSize, Terminal};

use super::{LogKey, MOVE_HERE, Model, Overlay, Ticket};
use crate::cause::Cause;
use crate::log::Nav;

/// Where keystrokes go while connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Agent,
    Nav,
}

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

impl Model {
    /// A ticket for a new look for other windows. Only the newest look's
    /// answer counts, so asking again drops the answers still on their way.
    pub fn start_look(&mut self) -> Ticket {
        let ticket = self.ticket();
        self.latest_look = Some(ticket);
        ticket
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
    pub(super) fn holds(&self, name: &SessionName, from: Seat) -> bool {
        matches!(self.overlay, Overlay::None)
            && self.peek.is_none()
            && self.panel.seat() == from
            && self.selected_entry().is_some_and(|e| e.name() == name)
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

    /// What `name` ended its activity with, once it has: the message its hook
    /// reported, or else the transcript's last line. It is shown apart from
    /// the activity's log.
    pub fn closing(&self, name: &SessionName) -> Option<&str> {
        let reported = || match &self.activity_detail(name)?.log.outcome {
            agent_core::transcript::Outcome::Finished { report } => report.as_deref(),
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

    /// Whether the keys go to the document in [0].
    pub fn main_focused(&self) -> bool {
        self.panel.in_main()
    }

    /// Whether the peek float is showing an agent's terminal. The keys
    /// never reach it.
    pub fn peeking(&self) -> bool {
        self.peek.is_some() && !matches!(self.focus(), Focus::Agent(_))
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

    pub fn focus(&self) -> Focus<'_> {
        match (&self.overlay, self.pane.connection()) {
            (Overlay::None, Some(c)) if c.mode == Mode::Agent => Focus::Agent(c),
            (Overlay::None, connection) => Focus::Nav(connection),
            (overlay, _) => Focus::Overlay(overlay),
        }
    }
}
