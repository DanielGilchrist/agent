use std::time::{Duration, SystemTime};

use super::{
    Error, Installed, Launch, Own, Planned, Reached, Result, Services, Settled, find_session,
    is_live, recorded, settle, snapshot, start_found,
};
use crate::activity::{Activity, BackgroundCommands, Busy, counted_commands};
use crate::conversation::OwnConversation;
use crate::model::{Entry, Presence, Running, Startable, ToStop};
use crate::names::{HarnessId, SessionName};
use crate::ports::{Lookup, SurvivorState};
use crate::record::AgentRecord;
use crate::sessions::SessionInfo;
use crate::tenancy::{OwnRecord, ShownSessions};

/// How long to wait for something that settles on its own, as polls `every`.
#[derive(Debug, Clone, Copy)]
pub struct Patience {
    pub polls: u32,
    pub every: Duration,
}

impl Patience {
    /// The session host lists a session as gone or running a moment after
    /// it was killed or started, and a harness takes a moment to notice its
    /// terminal went and to register the process as one it can stop.
    pub const SETTLE: Self = Self {
        polls: 60,
        every: Duration::from_millis(50),
    };

    /// Polls `done` until it says yes, which is whether it did within the
    /// time.
    pub(super) fn wait(self, mut done: impl FnMut() -> Result<bool>) -> Result<bool> {
        for poll in 0..=self.polls {
            if done()? {
                return Ok(true);
            }
            if poll < self.polls {
                std::thread::sleep(self.every);
            }
        }
        Ok(false)
    }
}

/// What a restart does with an agent whose session already exited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnExited {
    /// Start it again, like attaching to it.
    Start,
    /// Only stop the harness process it left running, and keep it exited.
    Leave,
}

/// Where a restart leaves the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Started,
    LeftExited,
}

impl End {
    /// What happened to the agent `name`, run by a harness called `label`.
    pub fn says(self, name: &impl std::fmt::Display, label: &str) -> String {
        match self {
            Self::Started => format!("restarted {name}"),
            Self::LeftExited => format!("stopped {label} for {name} · stays exited"),
        }
    }
}

/// What a restart would interrupt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interrupts {
    /// The session's own activity.
    Session(Busy),
    /// A process the harness runs in the background, mid-task.
    Survivor,
}

impl Interrupts {
    pub fn label(self) -> &'static str {
        match self {
            Self::Session(busy) => busy.label(),
            Self::Survivor => "working in the background",
        }
    }

    /// What an agent approved as idle did since.
    pub fn became(self) -> String {
        match self {
            Self::Session(busy) => busy.became(),
            Self::Survivor => "started working in the background".to_string(),
        }
    }
}

/// What a restart would stop: the agent's activity, the background commands
/// its harness runs, or both, and never neither. A restart that stops
/// something is only approved through this, so the user has seen it.
///
/// Restarting stops the harness process, which may take the commands it
/// started down with it, so they are what it may stop, not what it will.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stops {
    Activity(Interrupts),
    Commands(BackgroundCommands),
    Both(Interrupts, BackgroundCommands),
}

/// `2 background commands`.
fn counted(commands: &BackgroundCommands) -> String {
    counted_commands(commands.count().get())
}

impl Stops {
    fn of(activity: Option<Interrupts>, commands: Option<BackgroundCommands>) -> Option<Self> {
        match (activity, commands) {
            (None, None) => None,
            (Some(activity), None) => Some(Self::Activity(activity)),
            (None, Some(commands)) => Some(Self::Commands(commands)),
            (Some(activity), Some(commands)) => Some(Self::Both(activity, commands)),
        }
    }

    pub fn activity(&self) -> Option<Interrupts> {
        match self {
            Self::Activity(activity) | Self::Both(activity, _) => Some(*activity),
            Self::Commands(_) => None,
        }
    }

    /// Every command it may stop, including ones that can't be named on
    /// screen.
    pub fn commands(&self) -> Option<&BackgroundCommands> {
        match self {
            Self::Commands(commands) | Self::Both(_, commands) => Some(commands),
            Self::Activity(_) => None,
        }
    }

    /// What `self`, as found at restart time, would stop beyond what the
    /// user was `shown`, or nothing when that covers it. Any activity covers
    /// any activity, and commands are covered one by one.
    pub(super) fn beyond(&self, shown: Option<&Self>) -> Option<Self> {
        let Some(shown) = shown else {
            return Some(self.clone());
        };
        let activity = self.activity().filter(|_| shown.activity().is_none());
        let commands = self.commands().and_then(|fresh| match shown.commands() {
            None => Some(fresh.clone()),
            Some(known) => fresh.not_in(known),
        });
        Self::of(activity, commands)
    }

    /// As `working and running 2 background commands`.
    pub fn label(&self) -> String {
        self.label_naming(|activity| activity.label().to_string())
    }

    /// [`label`](Self::label) with the activity worded by `activity`.
    pub fn label_naming(&self, activity: impl FnOnce(Interrupts) -> String) -> String {
        match self {
            Self::Activity(interrupts) => activity(*interrupts),
            Self::Commands(commands) => format!("running {}", counted(commands)),
            Self::Both(interrupts, commands) => {
                format!(
                    "{} and running {}",
                    activity(*interrupts),
                    counted(commands)
                )
            }
        }
    }

    /// What an agent approved without this did since, when `self` is what
    /// wasn't shown.
    pub fn became(&self) -> String {
        match self {
            Self::Activity(activity) => activity.became(),
            Self::Commands(commands) => format!("started running {}", counted(commands)),
            Self::Both(activity, commands) => {
                format!(
                    "{} and started running {}",
                    activity.became(),
                    counted(commands)
                )
            }
        }
    }
}

/// What restarting an agent would do, as seen when it was planned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestartPlan {
    at: Startable,
    harness: HarnessId,
    label: &'static str,
    /// The session the name had, if any.
    saw: ShownSessions,
    was: Was,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Was {
    Live {
        /// For killing it first.
        running: Running,
    },
    /// Exited or never started, with the process its harness left running.
    Down {
        survivor: Option<SurvivorState>,
        then: OnExited,
    },
}

impl Was {
    fn end(&self) -> End {
        match self {
            Self::Live { .. }
            | Self::Down {
                then: OnExited::Start,
                ..
            } => End::Started,
            Self::Down {
                then: OnExited::Leave,
                ..
            } => End::LeftExited,
        }
    }
}

/// What is known of restarting the caller's own session, which can't be
/// done from inside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnRestart {
    stops: Option<Stops>,
}

impl OwnRestart {
    pub fn stops(&self) -> Option<&Stops> {
        self.stops.as_ref()
    }
}

impl RestartPlan {
    pub fn name(&self) -> SessionName {
        self.at.name()
    }

    pub fn end(&self) -> End {
        self.was.end()
    }

    pub fn label(&self) -> &'static str {
        self.label
    }

    /// Whether an exited agent has no process left, so there is nothing for
    /// a fleet restart to do to it.
    fn has_nothing_to_stop(&self) -> bool {
        matches!(
            self.was,
            Was::Down {
                survivor: None,
                then: OnExited::Leave,
            }
        )
    }
}

/// What a plan came to: a restart nothing stands in the way of, or one the
/// user must see what it would stop to approve.
#[derive(Debug)]
pub enum RestartApproval {
    Free(Restart),
    Needs(WouldStop),
}

impl RestartApproval {
    pub fn plan(&self) -> &RestartPlan {
        match self {
            Self::Free(go) => go.plan(),
            Self::Needs(would_stop) => would_stop.plan(),
        }
    }

    /// What it would stop, if anything.
    pub fn stops(&self) -> Option<&Stops> {
        match self {
            Self::Free(_) => None,
            Self::Needs(would_stop) => Some(would_stop.stops()),
        }
    }

    /// Go ahead, which for a restart that would stop something is a force.
    pub fn proceed(self) -> Restart {
        match self {
            Self::Free(go) => go,
            Self::Needs(would_stop) => would_stop.force(),
        }
    }
}

/// A restart that would stop something. Only this can be forced.
#[derive(Debug)]
pub struct WouldStop {
    plan: Box<RestartPlan>,
    stops: Box<Stops>,
}

impl WouldStop {
    pub fn plan(&self) -> &RestartPlan {
        &self.plan
    }

    pub fn stops(&self) -> &Stops {
        &self.stops
    }

    /// Go ahead despite what the user saw it would stop. Anything beyond
    /// that found at restart time still refuses it.
    pub fn force(self) -> Restart {
        Restart(Box::new(Consented::Shown(*self.plan, *self.stops)))
    }
}

/// An agent the user has agreed to stop so that it is started again, with the
/// same harness or, in a [`Switch`](super::Switch), another. Only a plan's
/// [`RestartApproval::Free`] and [`WouldStop::force`] make one.
#[derive(Debug)]
pub struct Restart(Box<Consented>);

#[derive(Debug)]
enum Consented {
    /// Refused if it would stop anything by the time it runs.
    Clear(RestartPlan),
    /// Refused if it would stop more than was shown by the time it runs.
    Shown(RestartPlan, Stops),
}

impl Restart {
    pub fn plan(&self) -> &RestartPlan {
        match &*self.0 {
            Consented::Clear(plan) | Consented::Shown(plan, _) => plan,
        }
    }

    pub fn name(&self) -> SessionName {
        self.plan().name()
    }

    /// Stops the agent and the harness process its session leaves behind. The
    /// order is fixed here: what would be interrupted is checked before
    /// anything is touched, the session goes first so no client sees its
    /// command end, and the process is gone before a launch is marked, so a
    /// late report from it can't overwrite the mark.
    pub(super) fn stop(self, svc: Services<'_>, patience: Patience) -> Result<Down> {
        let (plan, shown) = match *self.0 {
            Consented::Clear(plan) => (plan, None),
            Consented::Shown(plan, stops) => (plan, Some(stops)),
        };
        let harness = svc.harness(&plan.harness)?;
        let (at, _) = as_planned(svc, plan.at, Some(&plan.harness), &plan.saw)?;
        let at = at.into_startable();
        let name = at.name();
        let own = OwnConversation::of(svc.store, &name)?;
        let activity = svc.store.activities()?.remove(&name);
        let looked = || match harness.survivor(Some(at.cwd()), &own)? {
            Lookup::Elsewhere => Err(Error::OpenElsewhere {
                name: name.clone(),
                label: plan.label,
            }),
            other => Ok(other),
        };
        let before = looked()?;
        if let Some(stops) = would_stop(activity.as_ref(), Seen::of(&plan.was, &before))
            .and_then(|fresh| fresh.beyond(shown.as_ref()))
        {
            return Err(Error::WouldStop {
                name,
                stops: Box::new(stops),
            });
        }
        if let Was::Live { running } = &plan.was
            && is_live(svc, &name)?
        {
            svc.host.kill(running)?;
            if !patience.wait(|| Ok(!is_live(svc, &name)?))? {
                return Err(Error::Lingers(name));
            }
        }
        clear(&name, plan.label, looked, patience)?;
        Down::look(svc, at, Some(&plan.harness), plan.saw)
    }
}

/// The agent planned `at`, wherever a move took it since, and its record.
/// Refused when that names another harness than it `runs`, or its session isn't
/// the one the plan `saw`.
fn as_planned(
    svc: Services<'_>,
    at: Startable,
    runs: Option<&HarnessId>,
    saw: &ShownSessions,
) -> Result<(Settled, OwnRecord)> {
    let at = settle(svc, at)?;
    let name = at.at().name();
    if !saw.cover(&find_session(svc, &name)?.into()) {
        return Err(Error::Changed(name));
    }
    let record = OwnRecord::read(svc, at.at())?;
    if record.get().map(AgentRecord::harness) != runs {
        return Err(Error::Changed(name));
    }
    Ok((at, record))
}

/// An agent with no session running, and its record since. What starts a
/// stopped agent again, with its harness or another, takes one.
#[derive(Debug)]
pub(super) struct Down {
    at: Settled,
    record: OwnRecord,
}

impl Down {
    /// Refused when a session is running, even one the plan `saw`.
    pub(super) fn look(
        svc: Services<'_>,
        at: Startable,
        runs: Option<&HarnessId>,
        saw: ShownSessions,
    ) -> Result<Self> {
        let (at, record) = as_planned(svc, at, runs, &saw.killed())?;
        Ok(Self { at, record })
    }

    pub(super) fn at(&self) -> &Startable {
        self.at.at()
    }

    pub(super) fn record(&self) -> Option<&AgentRecord> {
        self.record.get()
    }

    /// Refused when it was started since, as while its transcript was read.
    pub(super) fn replace(&self, svc: Services<'_>, record: AgentRecord) -> Result<()> {
        let name = self.at().name();
        if is_live(svc, &name)? {
            return Err(Error::Changed(name));
        }
        recorded::replace(svc, self.at(), &self.record, record).map(drop)
    }

    pub(super) fn start(&self, svc: Services<'_>, installed: Installed<'_>) -> Result<Launch> {
        start_found(svc, &self.at, installed, None)
    }
}

#[derive(Debug)]
pub struct Restarted {
    pub end: End,
    pub label: &'static str,
}

/// What the session itself is doing, if the agent is in it.
fn session_interrupts(activity: Option<&Activity>) -> Option<Interrupts> {
    activity
        .and_then(|activity| activity.busy(SystemTime::now()))
        .map(Interrupts::Session)
}

fn survivor_interrupts(state: Option<SurvivorState>) -> Option<Interrupts> {
    (state == Some(SurvivorState::Busy)).then_some(Interrupts::Survivor)
}

/// Where an agent's harness process is looked for, which decides what
/// stopping it takes down.
#[derive(Debug, Clone, Copy)]
pub(super) enum Seen {
    Live { stoppable: Option<SurvivorState> },
    Exited { process: Option<SurvivorState> },
}

impl Seen {
    fn live(lookup: &Lookup) -> Self {
        Self::Live {
            stoppable: lookup.stoppable_state(),
        }
    }

    fn of(was: &Was, lookup: &Lookup) -> Self {
        match was {
            Was::Live { .. } => Self::live(lookup),
            Was::Down { .. } => Self::Exited {
                process: lookup.state(),
            },
        }
    }
}

/// What restarting would stop, the one rule for planning and for the
/// recheck. An exited agent with no process has no commands to lose.
pub(super) fn would_stop(activity: Option<&Activity>, seen: Seen) -> Option<Stops> {
    let commands = || activity.and_then(Activity::commands).cloned();
    match seen {
        Seen::Live { stoppable } => Stops::of(
            session_interrupts(activity).or_else(|| survivor_interrupts(stoppable)),
            commands(),
        ),
        Seen::Exited { process: None } => None,
        Seen::Exited {
            process: Some(state),
        } => Stops::of(survivor_interrupts(Some(state)), commands()),
    }
}

/// Whose restart is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asked {
    /// The agent of the name, whichever session it has.
    ByName,
    /// The agent as shown with this session, or with none. Refused with
    /// [`Error::Changed`] when it has another by then.
    Shown(Option<SessionInfo>),
}

impl Asked {
    /// The `session` of `name` now, for looking again later.
    pub(super) fn saw(
        self,
        name: &SessionName,
        session: Option<SessionInfo>,
    ) -> Result<ShownSessions> {
        let saw = ShownSessions::from(session);
        let as_asked = match self {
            Self::ByName => true,
            Self::Shown(shown) => ShownSessions::from(shown).cover(&saw),
        };
        if as_asked {
            Ok(saw)
        } else {
            Err(Error::Changed(name.clone()))
        }
    }
}

fn plan_for(
    svc: Services<'_>,
    at: Startable,
    asked: Asked,
    then: OnExited,
) -> Result<Planned<RestartApproval, OwnRestart>> {
    let record = OwnRecord::read(svc, &at)?;
    let record = record.get().ok_or_else(|| Error::NoRecord(at.name()))?;
    let planned = plan_stop(svc, at, record, asked, then)?;
    let end = match &planned {
        Planned::Own(_) => End::Started,
        Planned::Elsewhere(approval) => approval.plan().end(),
    };
    match end {
        End::Started => {
            Installed::find(svc.harness(record.harness())?)?;
        }
        End::LeftExited => {}
    }
    Ok(planned)
}

/// What stopping the agent `at` of `record` to start it again would do,
/// whichever harness is started then.
pub(super) fn plan_stop(
    svc: Services<'_>,
    at: Startable,
    record: &AgentRecord,
    asked: Asked,
    then: OnExited,
) -> Result<Planned<RestartApproval, OwnRestart>> {
    let name = at.name();
    let harness = svc.harness(record.harness())?;
    let own = OwnConversation::of(svc.store, &name)?;
    let activity = svc.store.activities()?.remove(&name);
    let lookup = harness.survivor(Some(at.cwd()), &own)?;
    if matches!(lookup, Lookup::Elsewhere) {
        return Err(Error::OpenElsewhere {
            name,
            label: harness.label(),
        });
    }
    let session = find_session(svc, &name)?;
    let saw = asked.saw(&name, session.clone())?;
    let session = session.map(|session| (session.status.presence(), ToStop::of(&session, svc.own)));
    // The caller can't be in an exited session that left nothing running.
    let was = match session {
        Some((_, ToStop::Kill(running))) => Was::Live { running },
        Some((presence, ToStop::Caller))
            if presence == Presence::Live || lookup.state().is_some() =>
        {
            let stops = would_stop(activity.as_ref(), Seen::live(&lookup));
            return Ok(Planned::Own(Own::new(name, OwnRestart { stops })));
        }
        Some((_, ToStop::Caller | ToStop::Nothing)) | None => Was::Down {
            survivor: lookup.state(),
            then,
        },
    };
    let stops = would_stop(activity.as_ref(), Seen::of(&was, &lookup));
    let plan = RestartPlan {
        at,
        harness: record.harness().clone(),
        label: harness.label(),
        saw,
        was,
    };
    Ok(Planned::Elsewhere(match stops {
        None => RestartApproval::Free(Restart(Box::new(Consented::Clear(plan)))),
        Some(stops) => RestartApproval::Needs(WouldStop {
            plan: Box::new(plan),
            stops: Box::new(stops),
        }),
    }))
}

/// What restarting `at` would do. An agent that already exited is started
/// again. Sessions `agent` didn't start have no record and are refused. A move
/// that landed there is finished, since there is no record before.
pub fn plan_restart(
    svc: Services<'_>,
    at: Startable,
    asked: Asked,
) -> Result<Planned<RestartApproval, OwnRestart>> {
    let at = settle(svc, at)?.into_startable();
    plan_for(svc, at, asked, OnExited::Start)
}

/// Stops the agent and what its session leaves behind, then starts it again.
pub fn restart(svc: Services<'_>, go: Restart) -> Result<Restarted> {
    restart_within(svc, go, Patience::SETTLE)
}

/// [`restart`], waiting `patience` for each thing that settles on its own.
pub fn restart_within(svc: Services<'_>, go: Restart, patience: Patience) -> Result<Restarted> {
    let (end, label) = (go.plan().end(), go.plan().label);
    let installed = match end {
        End::Started => Some(Installed::find(svc.harness(&go.plan().harness)?)?),
        End::LeftExited => None,
    };
    let down = go.stop(svc, patience)?;
    if let Some(installed) = installed {
        let name = down.at().name();
        match down.start(svc, installed)?.wait()? {
            Reached::Running => {}
            Reached::Late => return Err(Error::NotStartedYet(name)),
        }
        if !patience.wait(|| is_live(svc, &name))? {
            return Err(Error::NotStarted(name));
        }
    }
    Ok(Restarted { end, label })
}

/// What was left of a process after waiting for it to be gone.
enum Left {
    /// It was stopped and is still there.
    Stopped,
    /// It was alive the whole time but never became something to stop.
    NeverStoppable,
}

/// Stops what `lookup` finds of the agent `name`, once, and waits for it to
/// be gone. A process that isn't stoppable yet is waited for. It is looked
/// for again after the stop because the harness's stop can report success and
/// leave a process, and a second worker of the same conversation can be
/// behind the first. A conversation open elsewhere ends the wait, so a caller
/// that can't leave it there makes that an error of `lookup`.
pub(super) fn clear(
    name: &SessionName,
    label: &'static str,
    mut lookup: impl FnMut() -> Result<Lookup>,
    patience: Patience,
) -> Result<()> {
    let mut left = Left::NeverStoppable;
    let gone = patience.wait(|| {
        match (lookup()?, &left) {
            (Lookup::Gone | Lookup::Elsewhere, _) => return Ok(true),
            (Lookup::Survivor(survivor), Left::NeverStoppable) => {
                left = Left::Stopped;
                survivor.stop()?;
            }
            (Lookup::Survivor(_), Left::Stopped) | (Lookup::NotYet(_), _) => {}
        }
        Ok(false)
    })?;
    let name = name.clone();
    match (gone, left) {
        (true, _) => Ok(()),
        (false, Left::Stopped) => Err(Error::Survives { name, label }),
        (false, Left::NeverStoppable) => Err(Error::StillInTerminal { name, label }),
    }
}

/// Whether a fleet restart may stop what the agents it found would stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopPolicy {
    Skip,
    Allow,
}

/// Every agent `agent` runs, as [`plan_restarts`] found them.
#[derive(Debug)]
pub struct Fleet {
    idle: Vec<Restart>,
    would_stop: Vec<WouldStop>,
    own: Option<Own<OwnRestart>>,
    unplanned: Vec<(SessionName, Error)>,
}

/// What a fleet approval decided.
#[derive(Debug)]
pub struct Approvals {
    pub restarts: Vec<Restart>,
    pub skipped: Vec<WouldStop>,
}

impl Fleet {
    pub fn idle(&self) -> &[Restart] {
        &self.idle
    }

    pub fn would_stop(&self) -> &[WouldStop] {
        &self.would_stop
    }

    /// The caller's own session, which a fleet restart leaves alone.
    pub fn own(&self) -> Option<&Own<OwnRestart>> {
        self.own.as_ref()
    }

    pub fn unplanned(&self) -> &[(SessionName, Error)] {
        &self.unplanned
    }

    pub fn is_empty(&self) -> bool {
        self.idle.is_empty() && self.would_stop.is_empty()
    }

    fn plans(&self) -> impl Iterator<Item = &RestartPlan> {
        self.idle
            .iter()
            .map(Restart::plan)
            .chain(self.would_stop.iter().map(WouldStop::plan))
    }

    pub fn starts(&self) -> usize {
        self.total() - self.stops()
    }

    pub fn stops(&self) -> usize {
        self.plans()
            .filter(|plan| plan.end() == End::LeftExited)
            .count()
    }

    pub fn total(&self) -> usize {
        self.idle.len() + self.would_stop.len()
    }

    /// What it would do, as `restart 5 · stop 2 exited · 3 busy`, each part
    /// left out when it is zero.
    pub fn summary(&self) -> String {
        self.summary_counting(0)
    }

    /// [`summary`](Self::summary) with `more` extra restarts, as when the
    /// caller's own session is restarted too.
    pub fn summary_counting(&self, more: usize) -> String {
        let counted = [
            (self.starts() + more, "restart {}"),
            (self.stops(), "stop {} exited"),
            (self.would_stop.len(), "{} busy"),
        ];
        counted
            .iter()
            .filter(|(n, _)| *n > 0)
            .map(|(n, form)| form.replace("{}", &n.to_string()))
            .collect::<Vec<_>>()
            .join(" · ")
    }

    /// [`summary`](Self::summary) as a title.
    pub fn title(&self) -> String {
        let summary = self.summary();
        let mut chars = summary.chars();
        chars
            .next()
            .map(|first| first.to_uppercase().chain(chars).collect())
            .unwrap_or_default()
    }

    pub fn approve(self, policy: StopPolicy) -> Approvals {
        let mut restarts = self.idle;
        let mut skipped = Vec::new();
        for would_stop in self.would_stop {
            match policy {
                StopPolicy::Allow => restarts.push(would_stop.force()),
                StopPolicy::Skip => skipped.push(would_stop),
            }
        }
        Approvals { restarts, skipped }
    }
}

/// Every agent with a session, or an exited one whose harness left a process
/// running, less those called one of `left_out`. Agents `agent` didn't start
/// have no record and aren't listed.
pub fn plan_restarts(svc: Services<'_>, left_out: &[SessionName]) -> Result<Fleet> {
    let (found, _) = snapshot(svc)?;
    let mut fleet = Fleet {
        idle: Vec::new(),
        would_stop: Vec::new(),
        own: None,
        unplanned: Vec::new(),
    };
    let wanted = |entry: &Entry| !left_out.contains(entry.name());
    for (_, entry) in found.entries().filter(|(_, entry)| wanted(entry)) {
        let (Ok(at), Some(presence)) = (entry.startable(), entry.presence()) else {
            continue;
        };
        let then = match presence {
            Presence::Live => OnExited::Start,
            Presence::Exited => OnExited::Leave,
        };
        let shown = Asked::Shown(entry.session().cloned());
        match plan_for(svc, at, shown, then) {
            Ok(Planned::Own(own)) => fleet.own = Some(own),
            Ok(Planned::Elsewhere(approval)) if approval.plan().has_nothing_to_stop() => {}
            Err(Error::NoRecord(_)) => {}
            Ok(Planned::Elsewhere(RestartApproval::Free(restart))) => fleet.idle.push(restart),
            Ok(Planned::Elsewhere(RestartApproval::Needs(would_stop))) => {
                fleet.would_stop.push(would_stop);
            }
            Err(e) => fleet.unplanned.push((entry.name().clone(), e)),
        }
    }
    Ok(fleet)
}
