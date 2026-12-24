use crate::brand::says;
use std::fmt;
use std::io;
use std::num::NonZeroUsize;
use std::time::SystemTime;

use super::background::{
    BackgroundFate, Halted, Kill, Shown, ToHalt, Together, beside, each, halt, halt_together,
};
use super::{
    Error, Own, Patience, Planned, Result, Services, find_session, find_worktree, io_error,
};
use crate::activity::Busy;
use crate::model::{ListedSession, Presence, Removable, Running, ToStop};
use crate::names::{AgentName, BranchName, SessionName};
use crate::paths::{AgentWorktree, RepoRoot, TrashSlot};
use crate::ports::{BranchAge, BranchState, SurvivorState};
use crate::several::Several;
use crate::tenancy::{
    Census, Doomed, Holder, Inside, Left, Picked, Relook, ScratchFate, SessionFate, ShownHolder,
    Stopped, Stranger, Vacated,
};

/// Something a removal would destroy that exists nowhere else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hazard {
    /// Modified, staged or untracked files.
    Uncommitted { files: NonZeroUsize },
    /// Commits on a detached HEAD that no branch or remote holds.
    Detached { commits: NonZeroUsize },
    Unmerged {
        branch: BranchName,
        ahead: NonZeroUsize,
    },
    /// The branch's upstream was deleted, but later commits can't be ruled out.
    UpstreamGone {
        branch: BranchName,
        ahead: NonZeroUsize,
    },
    /// No default branch to compare against.
    Unverifiable { branch: BranchName },
}

fn plural(n: NonZeroUsize, one: &str, many: &str) -> String {
    format!("{n} {}", if n.get() == 1 { one } else { many })
}

impl fmt::Display for Hazard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Uncommitted { files } => write!(
                f,
                "{}",
                plural(*files, "uncommitted file", "uncommitted files")
            ),
            Self::Detached { commits } => {
                write!(f, "{} on no branch", plural(*commits, "commit", "commits"))
            }
            Self::Unmerged { branch, ahead } => write!(
                f,
                "{branch} has {}",
                plural(*ahead, "unmerged commit", "unmerged commits")
            ),
            Self::UpstreamGone { branch, ahead } => {
                write!(
                    f,
                    "{branch} has {} and its upstream is gone",
                    plural(*ahead, "commit", "commits")
                )
            }
            Self::Unverifiable { branch } => write!(f, "can't tell whether {branch} is merged"),
        }
    }
}

pub(super) fn describe_hazards(hazards: &[Hazard]) -> String {
    hazards
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// What a worktree holds that removing it loses, apart from its branches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorktreeLoss {
    Uncommitted { files: NonZeroUsize },
    Detached { commits: NonZeroUsize },
}

impl WorktreeLoss {
    fn hazard(self) -> Hazard {
        match self {
            Self::Uncommitted { files } => Hazard::Uncommitted { files },
            Self::Detached { commits } => Hazard::Detached { commits },
        }
    }
}

/// What deleting one branch loses that exists nowhere else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchLoss {
    Unmerged {
        ahead: NonZeroUsize,
    },
    /// Its upstream was deleted, but later commits can't be ruled out.
    UpstreamGone {
        ahead: NonZeroUsize,
    },
    /// No default branch to compare against.
    Unverifiable,
}

impl BranchLoss {
    fn of(state: BranchState) -> Option<Self> {
        match state {
            BranchState::Missing | BranchState::Safe => None,
            BranchState::Unmerged { ahead } => Some(Self::Unmerged { ahead }),
            BranchState::UpstreamGone { ahead } => Some(Self::UpstreamGone { ahead }),
            BranchState::Unknown => Some(Self::Unverifiable),
        }
    }
}

impl fmt::Display for BranchLoss {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unmerged { ahead } => {
                f.write_str(&plural(*ahead, "unmerged commit", "unmerged commits"))
            }
            Self::UpstreamGone { ahead } => write!(
                f,
                "{} and its upstream is gone",
                plural(*ahead, "commit", "commits")
            ),
            Self::Unverifiable => f.write_str("can't tell whether it's merged"),
        }
    }
}

/// Why a removal deletes a branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Doom {
    /// The reflogs prove the agent created it in its worktree.
    Created,
    /// The worktree is on it and nothing proves it existed before the
    /// worktree. Reflogs expire, so their silence can't keep it.
    Head,
}

/// A branch a removal deletes, and what that loses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoomedBranch {
    name: BranchName,
    doom: Doom,
    loss: Option<BranchLoss>,
}

impl DoomedBranch {
    pub fn name(&self) -> &BranchName {
        &self.name
    }

    pub fn doom(&self) -> Doom {
        self.doom
    }

    pub fn loss(&self) -> Option<BranchLoss> {
        self.loss
    }

    fn hazard(&self) -> Option<Hazard> {
        let branch = self.name.clone();
        self.loss.map(|loss| match loss {
            BranchLoss::Unmerged { ahead } => Hazard::Unmerged { branch, ahead },
            BranchLoss::UpstreamGone { ahead } => Hazard::UpstreamGone { branch, ahead },
            BranchLoss::Unverifiable => Hazard::Unverifiable { branch },
        })
    }
}

/// The branches a removal deletes, by name: those
/// [`Vcs::created_branches`](crate::ports::Vcs::created_branches) finds and
/// the head branch unless [`Vcs::branch_age`](crate::ports::Vcs::branch_age)
/// proves it older than the worktree, less origin's default branch and any
/// branch another worktree has checked out.
fn doomed_branches(
    svc: Services<'_>,
    repo: &RepoRoot,
    worktree: &AgentWorktree,
    head: Option<&BranchName>,
) -> Result<Option<Several<DoomedBranch>>> {
    let mut named: Vec<(BranchName, Doom)> = svc
        .vcs
        .created_branches(worktree.path())?
        .into_iter()
        .map(|local| (local.name().clone(), Doom::Created))
        .collect();
    if let Some(head) = head
        && !named.iter().any(|(name, _)| name == head)
        && svc.vcs.branch_age(worktree.path(), head)? == BranchAge::Unproven
    {
        named.push((head.clone(), Doom::Head));
    }
    if named.is_empty() {
        return Ok(None);
    }
    named.sort_by(|(a, _), (b, _)| a.cmp(b));
    let trunk = svc.vcs.trunk(repo)?;
    let listed = svc.vcs.worktrees(repo)?;
    let elsewhere: Vec<&BranchName> = std::iter::once(&listed.main)
        .chain(&listed.linked)
        .filter_map(|w| w.head.branch())
        .filter(|branch| Some(*branch) != head)
        .collect();
    let mut doomed = Vec::new();
    for (name, doom) in named {
        if trunk.as_ref().is_some_and(|t| t.tracks(&name)) || elsewhere.contains(&&name) {
            continue;
        }
        match svc.vcs.branch_state(repo, &name)? {
            BranchState::Missing => {}
            state => doomed.push(DoomedBranch {
                loss: BranchLoss::of(state),
                name,
                doom,
            }),
        }
    }
    Ok(Several::of(doomed))
}

/// An agent worktree as a removal would find it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Survey {
    head: Option<BranchName>,
    losses: Vec<WorktreeLoss>,
    branches: Option<Several<DoomedBranch>>,
}

impl Survey {
    fn take(svc: Services<'_>, repo: &RepoRoot, worktree: &AgentWorktree) -> Result<Self> {
        let head = svc.vcs.head(worktree.path())?.into_branch();
        let mut losses = Vec::new();
        if let Some(files) = NonZeroUsize::new(svc.vcs.dirty_files(worktree.path())?) {
            losses.push(WorktreeLoss::Uncommitted { files });
        }
        if head.is_none()
            && let Some(commits) = NonZeroUsize::new(svc.vcs.unreachable_commits(worktree.path())?)
        {
            losses.push(WorktreeLoss::Detached { commits });
        }
        let branches = doomed_branches(svc, repo, worktree, head.as_ref())?;
        Ok(Self {
            head,
            losses,
            branches,
        })
    }

    /// The survey a removal goes by, which only counts once no agent is left to
    /// change what is there.
    fn last(
        svc: Services<'_>,
        repo: &RepoRoot,
        worktree: &AgentWorktree,
        _: &Emptied,
    ) -> Result<Self> {
        Self::take(svc, repo, worktree)
    }

    fn hazards(&self) -> Vec<Hazard> {
        self.losses
            .iter()
            .map(|loss| loss.hazard())
            .chain(
                self.branches
                    .iter()
                    .flat_map(Several::iter)
                    .filter_map(DoomedBranch::hazard),
            )
            .collect()
    }

    fn branch_names(&self) -> Vec<&BranchName> {
        self.branches
            .iter()
            .flat_map(Several::iter)
            .map(DoomedBranch::name)
            .collect()
    }

    /// Whether it would delete the same branches from the same checkout.
    fn same_target(&self, other: &Self) -> bool {
        self.head == other.head && self.branch_names() == other.branch_names()
    }
}

/// What a session that is removed was doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LastSeen {
    Exited,
    /// It is idle, or what it does isn't known.
    Running,
    Busy(Busy),
}

impl fmt::Display for LastSeen {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Exited => "exited",
            Self::Running => "running",
            Self::Busy(busy) => busy.label(),
        })
    }
}

/// What removing an agent interrupts, the most first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Interrupted {
    /// What the agent or its background session is in the middle of.
    Work,
    /// A session that is idle or only starting, or whose activity isn't known.
    Session,
    Nothing,
}

/// What removing a session does when no worktree of its own goes with it:
/// one the user picked, or a quick agent in a worktree that is removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRemoval {
    picked: Picked,
    seen: LastSeen,
    scratch: ScratchFate,
    background: BackgroundFate,
}

impl SessionRemoval {
    fn plan(
        svc: Services<'_>,
        census: &Census,
        picked: &Picked,
        together: &Together,
    ) -> Result<Self> {
        let activities = svc.store.activities()?;
        let busy = activities
            .get(picked.name())
            .and_then(|activity| activity.busy(SystemTime::now()));
        Ok(Self {
            seen: match (picked.presence(), busy) {
                (Presence::Exited, _) => LastSeen::Exited,
                (Presence::Live, None) => LastSeen::Running,
                (Presence::Live, Some(busy)) => LastSeen::Busy(busy),
            },
            scratch: picked.scratch(svc, census)?,
            background: beside(svc, picked.name(), together)?,
            picked: picked.clone(),
        })
    }

    pub fn name(&self) -> &SessionName {
        self.picked.name()
    }

    pub fn seen(&self) -> LastSeen {
        self.seen
    }

    pub fn scratch(&self) -> &ScratchFate {
        &self.scratch
    }

    /// What it does, or did, to the background session.
    pub fn background(&self) -> &BackgroundFate {
        &self.background
    }

    pub fn interrupts(&self) -> Interrupted {
        match (self.seen, &self.background) {
            (LastSeen::Busy(Busy::Asking | Busy::Working | Busy::Delegating), _)
            | (_, BackgroundFate::Stops(SurvivorState::Busy)) => Interrupted::Work,
            (LastSeen::Running | LastSeen::Busy(Busy::Booting), _) => Interrupted::Session,
            (LastSeen::Exited, _) => Interrupted::Nothing,
        }
    }

    fn covers(&self, now: &Self) -> bool {
        self.picked.covers(&now.picked) && self.background.covers(&now.background)
    }

    /// The same removal of the session as it is now, refused when it isn't
    /// what was shown.
    fn again(&self, svc: Services<'_>, census: &Census) -> Result<Self> {
        let picked = look_again(svc, census, &self.picked)?;
        if picked.scratch(svc, census)? != self.scratch {
            return Err(Error::Changed(self.name().clone()));
        }
        Ok(Self {
            picked,
            ..self.clone()
        })
    }

    /// To be halted, and what it is once it has been.
    fn to_halt(self, svc: Services<'_>) -> Result<(Self, ToHalt)> {
        let halt = ToHalt {
            name: self.name().clone(),
            agent: Some(self.picked.conversant()),
            running: running(self.picked.to_stop(svc.own))?,
            shown: self.background.clone(),
        };
        let picked = self.picked.killed();
        Ok((Self { picked, ..self }, halt))
    }
}

impl AsRef<SessionRemoval> for SessionRemoval {
    fn as_ref(&self) -> &SessionRemoval {
        self
    }
}

impl AsRef<SessionRemoval> for Halted<SessionRemoval> {
    fn as_ref(&self) -> &SessionRemoval {
        self.of()
    }
}

impl Halted<SessionRemoval> {
    /// What goes with it, looked for again since it was halted.
    fn stopped(&self, svc: Services<'_>, census: &Census) -> Result<Stopped> {
        let session = self.of();
        look_again(svc, census, &session.picked)?
            .stopped(svc, census, &session.scratch)?
            .ok_or_else(|| Error::Changed(session.name().clone()))
    }

    fn removed(self) -> SessionRemoval {
        let (session, background) = self.into_parts();
        SessionRemoval {
            background,
            ..session
        }
    }
}

/// The session to kill, if any.
fn running(to_stop: ToStop) -> Result<Option<Running>> {
    match to_stop {
        ToStop::Caller(name) => Err(Error::OwnSession(name)),
        ToStop::Kill(running) => Ok(Some(running)),
        ToStop::Nothing => Ok(None),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    Agent {
        worktree: AgentWorktree,
        repo: RepoRoot,
        survey: Box<Survey>,
        shown: ShownHolder,
        background: BackgroundFate,
        inside: Vec<SessionRemoval>,
        strangers: Vec<Stranger>,
    },
    Session(SessionRemoval),
}

/// What removing an agent would do, as seen when it was planned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovalPlan {
    target: Target,
    /// Stopping the session it deletes and nothing else, if that is running.
    kill: Option<Kill>,
}

/// What removing the caller's own session would do, which can't be done from
/// inside it. The plan isn't given out, since it could be approved.
#[derive(Debug)]
pub struct OwnRemoval(RemovalPlan);

impl From<Own<OwnRemoval>> for Error {
    fn from(own: Own<OwnRemoval>) -> Self {
        let removed = own.plan.name();
        ends_caller(own.name, removed)
    }
}

/// Why `removed` can't be removed from the session `own`.
fn ends_caller(own: SessionName, removed: SessionName) -> Error {
    if own == removed {
        Error::OwnSession(own)
    } else {
        Error::InsideRemoved { own, removed }
    }
}

impl OwnRemoval {
    /// What is removed, which the caller's session can be inside of.
    pub fn name(&self) -> SessionName {
        self.0.name()
    }

    pub fn hazards(&self) -> Vec<Hazard> {
        self.0.hazards()
    }

    pub fn deletes(&self) -> Deletes<'_> {
        self.0.deletes()
    }

    /// As [`RemovalPlan::covers`].
    pub fn covers(&self, now: &Self) -> bool {
        self.0.covers(&now.0)
    }
}

/// A plan that would lose something. Only this can be forced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hazardous(Box<RemovalPlan>);

impl Hazardous {
    pub fn plan(&self) -> &RemovalPlan {
        &self.0
    }

    /// Go ahead despite the hazards the user saw.
    pub fn force(self) -> Approved {
        Approved(Box::new(Approval::Forced(*self.0)))
    }
}

/// What a removal deletes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Deletes<'a> {
    /// The session, and what `scratch` says of the scratch directory: there's
    /// no worktree or branch.
    Session { scratch: &'a ScratchFate },
    /// The worktree, the branches the agent created in it and the one it is
    /// on, what `session` says of the session and all kept under its name, and
    /// the quick agents `inside` it. The sessions of `strangers` are inside
    /// too and stay.
    Agent {
        worktree: &'a AgentWorktree,
        session: &'a SessionFate,
        branches: Option<&'a Several<DoomedBranch>>,
        inside: &'a [SessionRemoval],
        strangers: &'a [Stranger],
    },
}

/// What removal checks again just before deleting anything.
enum Recheck {
    /// Refuse if anything could now be lost.
    Hazards,
    /// The user accepted the losses, so only refuse if what would be
    /// deleted changed.
    TargetOnly,
}

/// A removal the user has agreed to. Only [`RemovalPlan::approve`] and
/// [`Hazardous::force`] make one.
#[derive(Debug)]
pub struct Approved(Box<Approval>);

#[derive(Debug)]
enum Approval {
    /// Refused at removal time if anything changed or could be lost.
    Clean(RemovalPlan),
    /// Goes ahead despite the hazards the user saw, but still refused if the
    /// worktree switched branch or its branches changed since.
    Forced(RemovalPlan),
}

/// What the user agreed to lose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Consent {
    /// Nothing: refuse if anything would be lost.
    Clean,
    /// Unmerged commits and uncommitted files.
    Discard,
}

impl Approved {
    pub fn plan(&self) -> &RemovalPlan {
        match &*self.0 {
            Approval::Clean(plan) | Approval::Forced(plan) => plan,
        }
    }

    pub fn name(&self) -> SessionName {
        self.plan().name()
    }
}

impl RemovalPlan {
    pub fn name(&self) -> SessionName {
        match &self.target {
            Target::Agent { worktree, .. } => worktree.name().session(),
            Target::Session(session) => session.name().clone(),
        }
    }

    /// Everything the removal would lose, the worktree's own first.
    pub fn hazards(&self) -> Vec<Hazard> {
        match &self.target {
            Target::Agent { survey, .. } => survey.hazards(),
            Target::Session { .. } => Vec::new(),
        }
    }

    /// What the worktree itself would lose, apart from its branches.
    pub fn worktree_hazards(&self) -> Vec<Hazard> {
        match &self.target {
            Target::Agent { survey, .. } => survey.losses.iter().map(|l| l.hazard()).collect(),
            Target::Session { .. } => Vec::new(),
        }
    }

    /// What removal deletes, for describing it.
    pub fn deletes(&self) -> Deletes<'_> {
        match &self.target {
            Target::Agent {
                worktree,
                survey,
                shown,
                inside,
                strangers,
                repo: _,
                background: _,
            } => Deletes::Agent {
                worktree,
                session: &shown.fate,
                branches: survey.branches.as_ref(),
                inside,
                strangers,
            },
            Target::Session(SessionRemoval { scratch, .. }) => Deletes::Session { scratch },
        }
    }

    /// The quick agents inside the worktree, which go with it.
    pub fn inside(&self) -> &[SessionRemoval] {
        match &self.target {
            Target::Agent { inside, .. } => inside,
            Target::Session(_) => &[],
        }
    }

    /// Whether the session `other` removes is one that goes with this
    /// worktree, and not just one of the same name.
    pub fn takes(&self, other: &Self) -> bool {
        match &other.target {
            Target::Session(session) => {
                let listed = session.picked.listed();
                let mut inside = self.inside().iter();
                inside.any(|agent| agent.picked.listed() == listed)
            }
            Target::Agent { .. } => false,
        }
    }

    /// Whether a plan made `now` for the same target loses, stops, deletes and
    /// leaves without a folder nothing but what this one showed. Each session
    /// is from the same start and isn't running if it had exited. What an agent
    /// is doing can differ.
    pub fn covers(&self, now: &Self) -> bool {
        match (&self.target, &now.target) {
            (Target::Session(shown), Target::Session(now)) => shown.covers(now),
            (
                Target::Agent {
                    survey,
                    shown,
                    background,
                    inside,
                    strangers,
                    worktree: _,
                    repo: _,
                },
                Target::Agent {
                    survey: survey_now,
                    shown: shown_now,
                    background: background_now,
                    inside: inside_now,
                    strangers: strangers_now,
                    worktree: _,
                    repo: _,
                },
            ) => {
                survey == survey_now
                    && shown.session.covers(&shown_now.session)
                    && background.covers(background_now)
                    && all_shown(inside_now, inside, SessionRemoval::covers)
                    && all_shown(strangers_now, strangers, Stranger::covers)
            }
            (Target::Agent { .. }, Target::Session(_))
            | (Target::Session(_), Target::Agent { .. }) => false,
        }
    }

    /// Killing the session alone instead, if it is running, which stops no
    /// more than the plan says.
    pub fn kill_only(&self) -> Option<Kill> {
        self.kill.clone()
    }

    /// What it does to the background session.
    pub fn background(&self) -> &BackgroundFate {
        match &self.target {
            Target::Agent { background, .. } => background,
            Target::Session(session) => &session.background,
        }
    }

    /// Approval without forcing, refused when anything could be lost.
    pub fn approve(self) -> Result<Approved, Hazardous> {
        if self.hazards().is_empty() {
            Ok(Approved(Box::new(Approval::Clean(self))))
        } else {
            Err(Hazardous(Box::new(self)))
        }
    }
}

fn all_shown<T>(now: &[T], shown: &[T], covers: impl Fn(&T, &T) -> bool) -> bool {
    let is_shown = |now| shown.iter().any(|shown| covers(shown, now));
    now.iter().all(is_shown)
}

/// What `name` refers to for removal: its agent worktree if it has one,
/// otherwise its session.
pub fn removable(svc: Services<'_>, name: &SessionName) -> Result<Removable> {
    if let Ok(agent) = name.as_str().parse::<AgentName>()
        && let Some(worktree) = find_worktree(svc, &agent)?
    {
        return Ok(Removable::Worktree(worktree));
    }
    match find_session(svc, name)? {
        Some(session) => Ok(Removable::Session(ListedSession::from(&session))),
        None => Err(Error::NotFound(name.clone())),
    }
}

/// The session this process runs in is never offered for killing, and
/// removing it is a [`Planned::Own`]. A worktree whose name another
/// checkout's session has is removed without that session, even from inside
/// it.
pub fn plan_removal(
    svc: Services<'_>,
    target: Removable,
) -> Result<Planned<RemovalPlan, OwnRemoval>> {
    let kill = |running: Running, alone| Kill {
        running,
        shown: Shown::Looked(alone),
    };
    match target {
        Removable::Session(listed) => {
            let census = Census::take(svc)?;
            let session = Picked::find(census.sessions.infos(), &listed)
                .ok_or(Error::SessionGone(listed.name))?;
            let conversant = session.conversant();
            let alone = Together::of([(Some(&conversant), session.presence())]);
            let removal = SessionRemoval::plan(svc, &census, &session, &alone)?;
            let background = removal.background.clone();
            let target = Target::Session(removal);
            planned(target, session.to_stop(svc.own), |running| {
                Ok(kill(running, background))
            })
        }
        Removable::Worktree(worktree) => {
            let (holder, census) = Holder::look(svc, &worktree)?;
            let Inside { agents, strangers } = Inside::look(svc, &census, &worktree);
            let conversant = holder.conversant(&worktree);
            let own = (conversant.as_ref(), holder.presence());
            let conversants: Vec<_> = agents.iter().map(Picked::conversant).collect();
            let seen = agents.iter().map(Picked::presence);
            let together =
                Together::of(std::iter::once(own).chain(conversants.iter().map(Some).zip(seen)));
            let name = worktree.name().session();
            let background = beside(svc, &name, &together)?;
            let mut inside = each(&agents, |agent| {
                SessionRemoval::plan(svc, &census, agent, &together)
            })?;
            // The end of a long list can be cut.
            inside.sort_by_key(SessionRemoval::interrupts);
            let repo = repo_of(svc, &worktree)?;
            let survey = Box::new(Survey::take(svc, &repo, &worktree)?);
            let to_stop = match caller(svc, &agents) {
                Some(caller) => ToStop::Caller(caller),
                None => holder.to_stop(&worktree, svc.own),
            };
            let target = Target::Agent {
                worktree,
                repo,
                survey,
                shown: holder.shown(),
                background,
                inside,
                strangers,
            };
            planned(target, to_stop, |running| {
                Ok(kill(running, beside(svc, &name, &Together::of([own]))?))
            })
        }
    }
}

fn planned(
    target: Target,
    to_stop: ToStop,
    kill: impl FnOnce(Running) -> Result<Kill>,
) -> Result<Planned<RemovalPlan, OwnRemoval>> {
    let plan = |kill| RemovalPlan { target, kill };
    Ok(match to_stop {
        ToStop::Caller(own) => Planned::Own(Own::new(own, OwnRemoval(plan(None)))),
        ToStop::Kill(running) => Planned::Elsewhere(plan(Some(kill(running)?))),
        ToStop::Nothing => Planned::Elsewhere(plan(None)),
    })
}

/// The one of `agents` that the caller runs in.
fn caller(svc: Services<'_>, agents: &[Picked]) -> Option<SessionName> {
    let own = svc.own?;
    agents
        .iter()
        .any(|agent| agent.name() == own)
        .then(|| own.clone())
}

fn repo_of(svc: Services<'_>, worktree: &AgentWorktree) -> Result<RepoRoot> {
    svc.vcs
        .repo_of(worktree.path())?
        .ok_or_else(|| Error::NotARepo(worktree.path().to_path_buf()))
}

#[derive(Debug)]
pub enum Removed {
    Session(SessionRemoval),
    /// The worktree was moved into the trash. [`sweep`](super::sweep)
    /// finishes deleting it. Later cleanup steps that failed are reported,
    /// not fatal.
    Agent {
        worktree: AgentWorktree,
        trashed: TrashSlot,
        /// The branches deleted, in the order the plan listed them.
        branches: Vec<BranchName>,
        session: SessionFate,
        background: BackgroundFate,
        /// The quick agents that were in it.
        inside: Vec<SessionRemoval>,
        /// Sessions that were in it and stay.
        strangers: Vec<Stranger>,
        warnings: Vec<String>,
    },
}

impl Removed {
    pub fn name(&self) -> SessionName {
        match self {
            Self::Session(session) => session.name().clone(),
            Self::Agent { worktree, .. } => worktree.name().session(),
        }
    }

    pub fn inside(&self) -> &[SessionRemoval] {
        match self {
            Self::Session(_) => &[],
            Self::Agent { inside, .. } => inside,
        }
    }

    pub fn warnings(&self) -> &[String] {
        match self {
            Self::Session(_) => &[],
            Self::Agent { warnings, .. } => warnings,
        }
    }

    /// What stays and why, a sentence each with no full stop. Each says whose
    /// it is when more than one agent went. The sessions that lost their folder
    /// come first, since the end of a status line can be cut.
    pub fn left_behind(&self) -> Vec<String> {
        let of_session = |session: &SessionRemoval| {
            let kept = [session.background.left(), session.scratch.left()];
            kept.into_iter().flatten().collect::<Vec<_>>()
        };
        match self {
            Self::Session(session) => of_session(session),
            Self::Agent {
                worktree,
                session,
                background,
                inside,
                strangers,
                ..
            } => {
                let name = worktree.name().session();
                let own = [background.left(), session.left(&name)];
                let own = own.into_iter().flatten().collect();
                let whose = |name: SessionName, left: Vec<String>| {
                    left.into_iter().map(move |left| {
                        if inside.is_empty() {
                            left
                        } else {
                            format!("{name}: {left}")
                        }
                    })
                };
                let inside = inside
                    .iter()
                    .flat_map(|agent| whose(agent.name().clone(), of_session(agent)));
                strangers
                    .iter()
                    .map(ToString::to_string)
                    .chain(whose(name, own))
                    .chain(inside)
                    .collect()
            }
        }
    }
}

/// Whose the worktree's name is now, refused when that or a session isn't
/// what was `shown`.
fn holder_as_shown(
    svc: Services<'_>,
    worktree: &AgentWorktree,
    shown: &ShownHolder,
) -> Result<(Holder, Census)> {
    let (holder, census) = Holder::look(svc, worktree)?;
    if shown.covers(&holder.shown()) {
        Ok((holder, census))
    } else {
        Err(Error::Changed(worktree.name().session()))
    }
}

/// Which of the quick agents that were `shown` are inside the worktree now,
/// refused when another is, or a stranger that isn't one of `strangers` as it
/// was shown. One that went is no change.
fn still_inside<'a, T: AsRef<SessionRemoval>>(
    now: &Inside,
    shown: &'a [T],
    strangers: &[Stranger],
) -> Result<Vec<&'a T>> {
    let was_shown = |now: &Stranger| strangers.iter().any(|shown| shown.covers(now));
    if let Some(stranger) = now.strangers.iter().find(|now| !was_shown(now)) {
        return Err(Error::Changed(stranger.name().clone()));
    }
    let find = |name: &SessionName| shown.iter().find(|shown| shown.as_ref().name() == name);
    let agents = now.agents.iter().map(Picked::name);
    agents
        .map(|name| find(name).ok_or_else(|| Error::Changed(name.clone())))
        .collect()
}

/// Every agent in a worktree once it was stopped, its own and those inside.
struct Emptied {
    holder: Halted<ShownHolder>,
    inside: Vec<Halted<SessionRemoval>>,
    /// Those the user was shown.
    strangers: Vec<Stranger>,
}

impl Emptied {
    /// Refused before touching any of them when more is there than was shown.
    fn halting(
        svc: Services<'_>,
        worktree: &AgentWorktree,
        shown: &ShownHolder,
        background: BackgroundFate,
        inside: &[SessionRemoval],
        strangers: Vec<Stranger>,
        patience: Patience,
    ) -> Result<Self> {
        let name = worktree.name().session();
        let (holder, census) = holder_as_shown(svc, worktree, shown)?;
        let now = Inside::look(svc, &census, worktree);
        if let Some(caller) = caller(svc, &now.agents) {
            return Err(ends_caller(caller, name));
        }
        let inside = still_inside(&now, inside, &strangers)?;
        let inside = each(&inside, |agent| agent.again(svc, &census))?;
        let own = ToHalt {
            name,
            agent: holder.conversant(worktree),
            running: running(holder.to_stop(worktree, svc.own))?,
            shown: background,
        };
        let others = inside.into_iter().map(|agent| agent.to_halt(svc));
        let (holder, inside) = halt_together(
            svc,
            (holder.shown().killed(), own),
            others.collect::<Result<_>>()?,
            patience,
        )?;
        Ok(Self {
            holder,
            inside,
            strangers,
        })
    }

    /// Keeps every session still there from being started until it is deleted,
    /// refused when one is running again. With no session of the worktree's
    /// own, one can be made until the last look.
    fn vacate<'a>(
        &self,
        svc: Services<'a>,
        worktree: &AgentWorktree,
    ) -> Result<(Vacated<'a>, Vec<Stranger>)> {
        let (holder, census) = holder_as_shown(svc, worktree, self.holder.of())?;
        let own = holder
            .stopped(worktree)
            .ok_or_else(|| Error::Changed(worktree.name().session()))?;
        let now = Inside::look(svc, &census, worktree);
        let inside = still_inside(&now, &self.inside, &self.strangers)?;
        let inside = each(&inside, |agent| {
            Ok((agent.of().name().clone(), agent.stopped(svc, &census)?))
        })?;
        let reserve =
            |(name, stopped): (SessionName, Stopped)| -> Result<(SessionName, Doomed<'a>)> {
                Ok((name, stopped.reserve(svc.host)?))
            };
        let left = Left {
            own: own.reserve(svc.host)?,
            inside: inside.into_iter().map(reserve).collect::<Result<_>>()?,
        };
        let vacated = Vacated::look(svc, worktree, left, &self.strangers)?;
        Ok((vacated, now.strangers))
    }
}

fn look_again(svc: Services<'_>, census: &Census, picked: &Picked) -> Result<Picked> {
    match picked.look_again(census, svc.own) {
        Relook::Same(session) => Ok(session),
        Relook::Changed => Err(Error::Changed(picked.name().clone())),
        Relook::Caller => Err(Error::OwnSession(picked.name().clone())),
    }
}

/// Removes a session that has no agent worktree. Stopping can take seconds,
/// so everything is looked at again after it.
fn remove_session(
    svc: Services<'_>,
    shown: &SessionRemoval,
    patience: Patience,
) -> Result<Removed> {
    let session = shown.again(svc, &Census::take(svc)?)?;
    let halted = halt(svc, session.to_halt(svc)?, patience)?;
    let stopped = halted.stopped(svc, &Census::take(svc)?)?;
    stopped.reserve(svc.host)?.delete(svc.store)?;
    Ok(Removed::Session(halted.removed()))
}

/// Removes what was approved. Stopping a background session can take seconds.
pub fn remove(svc: Services<'_>, approved: Approved) -> Result<Removed> {
    remove_within(svc, approved, Patience::SETTLE)
}

/// [`remove`], waiting `patience` for a background session to be gone.
pub(super) fn remove_within(
    svc: Services<'_>,
    approved: Approved,
    patience: Patience,
) -> Result<Removed> {
    let (plan, recheck) = match *approved.0 {
        Approval::Clean(plan) => (plan, Recheck::Hazards),
        Approval::Forced(plan) => (plan, Recheck::TargetOnly),
    };
    let (worktree, repo, planned, shown, background, inside, strangers) = match plan.target {
        Target::Session(session) => return remove_session(svc, &session, patience),
        Target::Agent {
            worktree,
            repo,
            survey,
            shown,
            background,
            inside,
            strangers,
        } => (worktree, repo, survey, shown, background, inside, strangers),
    };

    // Stop every agent in the worktree (resurrectably) and their background
    // sessions, so nothing changes under the final check. Only once the
    // worktree is safely in the trash are the sessions deleted for good.
    let emptied = Emptied::halting(
        svc, &worktree, &shown, background, &inside, strangers, patience,
    )?;
    // The reflogs that name the agent's branches go with the worktree's
    // admin dir when it is pruned, so the last look is before the move.
    let now = Survey::last(svc, &repo, &worktree, &emptied)?;
    if !now.same_target(&planned) {
        return Err(Error::Changed(worktree.name().session()));
    }
    if let Recheck::Hazards = recheck {
        let found = now.hazards();
        if !found.is_empty() {
            return Err(Error::Hazards(found));
        }
    }

    let trash = svc.layout.trash();
    std::fs::create_dir_all(&trash).map_err(io_error(format!("creating {}", trash.display())))?;
    let slot = svc.layout.trash_slot(worktree.name());
    let (vacated, strangers) = emptied.vacate(svc, &worktree)?;
    let left = vacated.move_to(&slot).map_err(io_error(format!(
        "moving {} to the trash",
        worktree.path().display()
    )))?;

    let mut warnings = Vec::new();
    let mut warn = |step: &str, result: Result<()>| match result {
        Ok(()) => true,
        Err(e) => {
            warnings.push(format!("{step}: {e}"));
            false
        }
    };
    warn(&says("forgetting the agent"), left.own.delete(svc.store));
    for (name, doomed) in left.inside {
        warn(&format!("forgetting {name}"), doomed.delete(svc.store));
    }
    warn(
        "pruning worktrees",
        svc.vcs.prune_worktrees(&repo).map_err(Error::from),
    );
    let branches = delete_branches(svc, &repo, planned.branches, &mut warn);
    if let Some(parent) = worktree.path().parent()
        && let Err(e) = std::fs::remove_dir(parent)
        && !matches!(
            e.kind(),
            io::ErrorKind::DirectoryNotEmpty | io::ErrorKind::NotFound
        )
    {
        warnings.push(format!("removing {}: {e}", parent.display()));
    }
    Ok(Removed::Agent {
        worktree,
        trashed: slot,
        branches,
        session: shown.fate,
        background: emptied.holder.into_parts().1,
        inside: emptied.inside.into_iter().map(Halted::removed).collect(),
        strangers,
        warnings,
    })
}

/// Deletes `branches`, saying through `warn` which couldn't be, and returns
/// those that were.
fn delete_branches(
    svc: Services<'_>,
    repo: &RepoRoot,
    branches: Option<Several<DoomedBranch>>,
    warn: &mut impl FnMut(&str, Result<()>) -> bool,
) -> Vec<BranchName> {
    let mut deleted = Vec::new();
    for branch in branches.into_iter().flat_map(Several::into_vec) {
        let delete = svc
            .vcs
            .local_branch(repo, &branch.name)
            .and_then(|found| match found {
                Some(local) => svc.vcs.delete_branch(repo, local),
                None => Ok(()),
            });
        if warn(
            &format!("deleting {}", branch.name),
            delete.map_err(Error::from),
        ) {
            deleted.push(branch.name);
        }
    }
    deleted
}

/// Agent worktrees that can be removed without losing anything, with the
/// branch each is on.
pub fn merged(svc: Services<'_>) -> Result<Vec<(AgentWorktree, Option<BranchName>)>> {
    let mut clean = Vec::new();
    for worktree in svc.layout.scan().map_err(io_error("scanning worktrees"))? {
        let Some(repo) = svc.vcs.repo_of(worktree.path())? else {
            continue;
        };
        let survey = Survey::take(svc, &repo, &worktree)?;
        if survey.hazards().is_empty() {
            clean.push((worktree, survey.head));
        }
    }
    Ok(clean)
}
