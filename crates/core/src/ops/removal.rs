use crate::brand::says;
use std::fmt;
use std::io;
use std::num::NonZeroUsize;

use super::background::{BackgroundFate, Halted, Kill, Shown, beside, halt};
use super::{
    Error, Own, Patience, Planned, Result, Services, find_session, find_worktree, io_error,
};
use crate::model::{ListedSession, Removable, Running, ToStop};
use crate::names::{AgentName, BranchName, SessionName};
use crate::paths::{AgentWorktree, RepoRoot, TrashSlot};
use crate::ports::{BranchAge, BranchState};
use crate::several::Several;
use crate::tenancy::{Holder, Picked, Relook, ScratchFate, SessionFate, Stopped};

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

    /// The survey a removal goes by, which only counts once nothing of the
    /// agent is left to change what is there.
    fn last(
        svc: Services<'_>,
        repo: &RepoRoot,
        worktree: &AgentWorktree,
        _: &Halted,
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

#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    Agent {
        worktree: AgentWorktree,
        repo: RepoRoot,
        survey: Box<Survey>,
        session: SessionFate,
    },
    Session {
        picked: Picked,
        scratch: ScratchFate,
    },
}

/// What removing an agent would do, as seen when it was planned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovalPlan {
    target: Target,
    /// The session it deletes, if running.
    running: Option<Running>,
    background: BackgroundFate,
}

/// What removing the caller's own session would do, which can't be done from
/// inside it. The plan isn't given out, since it could be approved.
#[derive(Debug)]
pub struct OwnRemoval(RemovalPlan);

impl OwnRemoval {
    pub fn hazards(&self) -> Vec<Hazard> {
        self.0.hazards()
    }

    pub fn deletes(&self) -> Deletes<'_> {
        self.0.deletes()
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
    /// on, and what `session` says of the session and all kept under its name.
    Agent {
        worktree: &'a AgentWorktree,
        session: &'a SessionFate,
        branches: Option<&'a Several<DoomedBranch>>,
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
            Target::Session { picked, .. } => picked.name().clone(),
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
                session,
                repo: _,
            } => Deletes::Agent {
                worktree,
                session,
                branches: survey.branches.as_ref(),
            },
            Target::Session { scratch, .. } => Deletes::Session { scratch },
        }
    }

    /// Killing the session alone instead, if it is running, which stops no
    /// more than the plan says.
    pub fn kill_only(&self) -> Option<Kill> {
        self.running.clone().map(|running| Kill {
            running,
            shown: Shown::Looked(self.background.clone()),
        })
    }

    /// What it does to the background session.
    pub fn background(&self) -> &BackgroundFate {
        &self.background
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
    let (target, to_stop, background) = match target {
        Removable::Session(listed) => {
            let session =
                Picked::look(svc.host, &listed)?.ok_or(Error::SessionGone(listed.name))?;
            let to_stop = session.to_stop(svc.own);
            let conversant = session.conversant();
            let background = beside(svc, session.name(), Some(conversant), session.presence())?;
            let target = Target::Session {
                scratch: session.scratch(svc)?,
                picked: session,
            };
            (target, to_stop, background)
        }
        Removable::Worktree(worktree) => {
            let holder = Holder::look(svc, &worktree)?;
            let name = worktree.name().session();
            let conversant = holder.conversant(&worktree);
            let background = beside(svc, &name, conversant, holder.presence())?;
            let repo = repo_of(svc, &worktree)?;
            let survey = Box::new(Survey::take(svc, &repo, &worktree)?);
            let to_stop = holder.to_stop(&worktree, svc.own);
            let target = Target::Agent {
                worktree,
                repo,
                survey,
                session: holder.fate(),
            };
            (target, to_stop, background)
        }
    };
    let plan = |running| RemovalPlan {
        target,
        running,
        background,
    };
    Ok(match to_stop {
        ToStop::Caller => {
            let plan = plan(None);
            Planned::Own(Own::new(plan.name(), OwnRemoval(plan)))
        }
        ToStop::Kill(running) => Planned::Elsewhere(plan(Some(running))),
        ToStop::Nothing => Planned::Elsewhere(plan(None)),
    })
}

fn repo_of(svc: Services<'_>, worktree: &AgentWorktree) -> Result<RepoRoot> {
    svc.vcs
        .repo_of(worktree.path())?
        .ok_or_else(|| Error::NotARepo(worktree.path().to_path_buf()))
}

#[derive(Debug)]
pub enum Removed {
    Session {
        name: SessionName,
        background: BackgroundFate,
        scratch: ScratchFate,
    },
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
        warnings: Vec<String>,
    },
}

/// Whose the worktree's name is now, refused when that isn't what the plan
/// `showed`.
fn holder_as_shown(
    svc: Services<'_>,
    worktree: &AgentWorktree,
    showed: &SessionFate,
) -> Result<Holder> {
    let holder = Holder::look(svc, worktree)?;
    if holder.fate() == *showed {
        Ok(holder)
    } else {
        Err(Error::Changed(worktree.name().session()))
    }
}

fn look_again(svc: Services<'_>, picked: &Picked) -> Result<Picked> {
    match picked.look_again(svc.host, svc.own)? {
        Relook::Same(session) => Ok(session),
        Relook::Changed => Err(Error::Changed(picked.name().clone())),
        Relook::Caller => Err(Error::OwnSession(picked.name().clone())),
    }
}

/// Removes a session that has no agent worktree. Stopping can take seconds,
/// so everything is looked at again after it. The session goes last: until it
/// does it is listed, so a removal that failed part way can be tried again.
fn remove_session(
    svc: Services<'_>,
    picked: &Picked,
    scratch: ScratchFate,
    shown: &BackgroundFate,
    patience: Patience,
) -> Result<Removed> {
    let name = picked.name().clone();
    let picked = look_again(svc, picked)?;
    if picked.scratch(svc)? != scratch {
        return Err(Error::Changed(name));
    }
    let running = match picked.to_stop(svc.own) {
        ToStop::Caller => return Err(Error::OwnSession(name)),
        ToStop::Kill(running) => Some(running),
        ToStop::Nothing => None,
    };
    let agent = Some(picked.conversant());
    let halted = halt(svc, &name, agent, running.as_ref(), shown, patience)?;
    let stopped = look_again(svc, &picked.killed())?
        .stopped(svc, &scratch)?
        .ok_or_else(|| Error::Changed(name.clone()))?;
    if let Some(own) = &stopped.scratch {
        svc.store.remove_scratch(own)?;
    }
    if let Some(record) = &stopped.record {
        svc.store.forget(record)?;
    }
    if let Some(session) = &stopped.session {
        svc.host.delete(session)?;
    }
    Ok(Removed::Session {
        name,
        background: halted.into_background(),
        scratch,
    })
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
    let name = plan.name();
    let (worktree, repo, planned, session) = match plan.target {
        Target::Session { picked, scratch } => {
            return remove_session(svc, &picked, scratch, &plan.background, patience);
        }
        Target::Agent {
            worktree,
            repo,
            survey,
            session,
        } => (worktree, repo, survey, session),
    };

    // Stop the agent (resurrectably) and its background session, which works
    // in the same worktree, so nothing changes under the final check. Only
    // once the worktree is safely in the trash is the session deleted for
    // good. The session may have been started since the plan.
    let holder = holder_as_shown(svc, &worktree, &session)?;
    let running = match holder.to_stop(&worktree, svc.own) {
        ToStop::Caller => return Err(Error::OwnSession(name)),
        ToStop::Kill(running) => Some(running),
        ToStop::Nothing => None,
    };
    let agent = holder.conversant(&worktree);
    let halted = halt(
        svc,
        &name,
        agent,
        running.as_ref(),
        &plan.background,
        patience,
    )?;
    // The reflogs that name the agent's branches go with the worktree's
    // admin dir when it is pruned, so the last look is before the move.
    let now = Survey::last(svc, &repo, &worktree, &halted)?;
    if !now.same_target(&planned) {
        return Err(Error::Changed(name));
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
    // The name can have changed hands since the kill, or the session be running
    // again and have written files since the survey. No lock is held across a
    // start and a removal, so a session started under the name between this
    // look and the deletes below is still deleted.
    let stopped = holder_as_shown(svc, &worktree, &session)?
        .stopped(&worktree)
        .ok_or(Error::Changed(name))?;
    std::fs::rename(worktree.path(), slot.path()).map_err(io_error(format!(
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
    delete_kept(svc, &stopped, &mut warn);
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
        session,
        background: halted.into_background(),
        warnings,
    })
}

/// Deletes the session, and what is kept under its name, that go with a
/// worktree, saying through `warn` what couldn't be.
fn delete_kept(
    svc: Services<'_>,
    stopped: &Stopped,
    warn: &mut impl FnMut(&str, Result<()>) -> bool,
) {
    if let Some(session) = &stopped.session {
        warn(
            "deleting the session",
            svc.host.delete(session).map_err(Error::from),
        );
    }
    if let Some(record) = &stopped.record {
        warn(
            &says("forgetting the agent"),
            svc.store.forget(record).map_err(Error::from),
        );
    }
    if let Some(own) = &stopped.scratch {
        warn(
            "deleting its scratch directory",
            svc.store.remove_scratch(own).map_err(Error::from),
        );
    }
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
