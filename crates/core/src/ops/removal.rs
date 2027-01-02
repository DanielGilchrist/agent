use crate::brand::says;
use std::fmt;
use std::io;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use super::background::{BackgroundFate, Halted, Kill, Shown, beside, halt};
use super::moving::unmoved;
use super::stop::{Stopping, holder_as_shown};
use super::{
    Error, Home, Own, Patience, Planned, Result, Services, find_home, find_session, io_error,
};
use crate::branches::{BranchAge, BranchState};
use crate::contents::{Contents, FileCount, Gap, Held, Place, RepoLoss, RepoWork, Tally, plural};
use crate::model::{Checkout, ListedSession, Presence, Removable, Running, ToStop};
use crate::names::{AgentName, BranchName, SessionName};
use crate::paths::{AgentWorktree, OwnFolder, RepoRoot, TrashSlot};
use crate::record::AgentRecord;
use crate::several::Several;
use crate::tenancy::{
    Conversant, Holder, Keeper, OwnRecord, Picked, Relook, ScratchFate, SessionFate, ShownHolder,
    Stopped,
};

/// Something a removal would destroy that exists nowhere else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hazard {
    /// Modified, staged or untracked files.
    Uncommitted {
        files: NonZeroUsize,
    },
    /// Commits on a detached HEAD that no branch or remote holds.
    Detached {
        commits: NonZeroUsize,
    },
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
    Unverifiable {
        branch: BranchName,
    },
    Files {
        tally: Tally,
        place: Place,
    },
    /// What else could be lost with them.
    Unseen(Gap),
    /// Work in a repo inside them that no remote has.
    Nested(RepoLoss),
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
            Self::Files { tally, place } => {
                let size = tally.size().map(|size| format!(" ({size})"));
                let place = match place {
                    Place::Folder => "folder",
                    Place::Scratch => "scratch directory",
                };
                write!(
                    f,
                    "{}{} in its {place}",
                    tally.count(),
                    size.unwrap_or_default()
                )
            }
            Self::Unseen(gap) => gap.fmt(f),
            Self::Nested(repo) => repo.fmt(f),
        }
    }
}

/// What removing all of `plans` loses, each kind counted over all of them.
/// `None` when nothing would be. Branches are counted and not their commits,
/// since one made on another has the other's commits too.
pub fn counted_losses<'a>(plans: impl IntoIterator<Item = &'a RemovalPlan>) -> Option<String> {
    let (mut files, mut repos, mut branches) = (Vec::new(), 0, 0);
    let (mut commits, mut unchecked) = (0, None);
    for hazard in plans.into_iter().flat_map(RemovalPlan::hazards) {
        match hazard {
            Hazard::Files { tally, .. } => files.push(tally.count()),
            Hazard::Uncommitted { files: n } => files.push(FileCount::Exact(n)),
            Hazard::Detached { commits: n } => commits += n.get(),
            Hazard::Unmerged { .. } | Hazard::UpstreamGone { .. } => branches += 1,
            Hazard::Nested(repo) => match repo.work() {
                RepoWork::Unsaved(_) => repos += 1,
                RepoWork::Unknown => unchecked = Some(UNCHECKED),
            },
            Hazard::Unverifiable { .. } | Hazard::Unseen(_) => unchecked = Some(UNCHECKED),
        }
    }
    let counted = |n, one, many| Some(plural(NonZeroUsize::new(n)?, one, many));
    let files = files.into_iter().reduce(FileCount::and);
    let all = [
        files.map(|files| files.to_string()),
        counted(
            repos,
            "repo with work only here",
            "repos with work only here",
        ),
        counted(
            branches,
            "branch with unmerged commits",
            "branches with unmerged commits",
        ),
        counted(commits, "commit on no branch", "commits on no branch"),
        unchecked.map(str::to_string),
    ];
    Several::of(all.into_iter().flatten()).map(|all| all.into_vec().join(" · "))
}

const UNCHECKED: &str = "some can't be checked";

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
/// [`Worktrees::created_branches`](crate::ports::Worktrees::created_branches) finds and
/// the head branch unless [`Worktrees::branch_age`](crate::ports::Worktrees::branch_age)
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
        .created_branches(worktree)?
        .into_iter()
        .map(|local| (local.name().clone(), Doom::Created))
        .collect();
    if let Some(head) = head
        && !named.iter().any(|(name, _)| name == head)
        && svc.vcs.branch_age(worktree, head)? == BranchAge::Unproven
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
        if trunk.is(&name) || elsewhere.contains(&&name) {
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
        let checkout = Checkout::Agent(worktree.clone());
        let head = svc.vcs.head(&checkout)?.into_branch();
        let mut losses = Vec::new();
        if let Some(files) = NonZeroUsize::new(svc.vcs.dirty_files(&checkout)?) {
            losses.push(WorktreeLoss::Uncommitted { files });
        }
        if head.is_none()
            && let Some(commits) = NonZeroUsize::new(svc.vcs.unreachable_commits(&checkout)?)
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

fn folder_hazards(contents: &Contents) -> Vec<Hazard> {
    let folder = match contents.folder() {
        Held::Files { tally, .. } => Some((tally, Place::Folder)),
        Held::Nothing | Held::NoFiles | Held::Unread => None,
    };
    let scratch = contents.scratch().map(|tally| (tally, Place::Scratch));
    folder
        .into_iter()
        .chain(scratch)
        .map(|(tally, place)| Hazard::Files { tally, place })
        .chain(contents.gaps().into_iter().map(Hazard::Unseen))
        .chain(contents.repos().iter().cloned().map(Hazard::Nested))
        .collect()
}

/// An agent's directory as a removal would find it, which goes to the trash.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Estate {
    Worktree {
        worktree: AgentWorktree,
        repo: RepoRoot,
        survey: Box<Survey>,
    },
    Folder {
        folder: OwnFolder,
        contents: Box<Contents>,
    },
}

impl Estate {
    fn take(svc: Services<'_>, home: Home, fate: &SessionFate) -> Result<Self> {
        Ok(match home {
            Home::Worktree(worktree) => {
                let repo = repo_of(svc, &worktree)?;
                let survey = Box::new(Survey::take(svc, &repo, &worktree)?);
                Self::Worktree {
                    worktree,
                    repo,
                    survey,
                }
            }
            Home::Folder(folder) => {
                let contents = Box::new(Contents::look(svc, &folder, fate)?);
                Self::Folder { folder, contents }
            }
        })
    }

    fn home(&self) -> Home {
        match self {
            Self::Worktree { worktree, .. } => Home::Worktree(worktree.clone()),
            Self::Folder { folder, .. } => Home::Folder(folder.clone()),
        }
    }

    fn hazards(&self) -> Vec<Hazard> {
        match self {
            Self::Worktree { survey, .. } => survey.hazards(),
            Self::Folder { contents, .. } => folder_hazards(contents),
        }
    }

    /// The look a removal goes by, which only counts once nothing of the
    /// agent is left to change what is there. Refused when more would be
    /// lost than was agreed to.
    fn look_again(
        &self,
        svc: Services<'_>,
        fate: &SessionFate,
        agreed: Agreed,
        _: &Halted,
    ) -> Result<()> {
        self.compare(svc, fate, agreed)
    }

    fn compare(&self, svc: Services<'_>, fate: &SessionFate, agreed: Agreed) -> Result<()> {
        let changed = || Err(Error::Changed(self.home().name().session()));
        match self {
            Self::Worktree {
                worktree,
                repo,
                survey,
            } => {
                let now = Survey::take(svc, repo, worktree)?;
                if !now.same_target(survey) {
                    return changed();
                }
                let found = now.hazards();
                match agreed {
                    Agreed::Nothing if !found.is_empty() => Err(Error::Hazards(found)),
                    Agreed::Nothing | Agreed::Shown | Agreed::Anything => Ok(()),
                }
            }
            Self::Folder { folder, contents } => {
                let same = match agreed {
                    Agreed::Nothing | Agreed::Shown => {
                        contents.covers(&Contents::look(svc, folder, fate)?)
                    }
                    Agreed::Anything => contents.is_of(svc.layout, folder)?,
                };
                if same { Ok(()) } else { changed() }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    Agent {
        estate: Estate,
        shown: ShownHolder,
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

    pub fn background(&self) -> &BackgroundFate {
        self.0.background()
    }

    /// Refused when removing it now would lose or stop more than this says,
    /// with `gone` as for [`Approved::once_gone`]. The caller still runs, so
    /// it can write more after this.
    pub fn look_again(&self, svc: Services<'_>, gone: &[PathBuf]) -> Result<()> {
        let shown = self.0.clone().approve().unwrap_or_else(Hazardous::force);
        let Approved { plan, agreed } = shown.once_gone(svc, gone)?;
        let changed = || Err(Error::Changed(plan.name()));
        match &plan.target {
            Target::Session { picked, scratch } => {
                match picked.look_again(svc.host, svc.own)? {
                    Relook::Same(_) | Relook::Caller => {}
                    Relook::Changed => return changed(),
                }
                let agent = Some(picked.conversant());
                let found = beside(svc, picked.name(), agent, picked.presence())?;
                if picked.scratch(svc)? != *scratch || found.stops() > plan.background.stops() {
                    return changed();
                }
                Ok(())
            }
            Target::Agent { estate, shown } => {
                let home = estate.home();
                let holder = holder_as_shown(svc, &home, shown)?;
                let agent = holder.conversant(&home);
                let found = beside(svc, &plan.name(), agent, holder.presence())?;
                if found.stops() > plan.background.stops() {
                    return changed();
                }
                estate.compare(svc, &shown.fate, agreed)
            }
        }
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
        Approved {
            plan: self.0,
            agreed: Agreed::Shown,
        }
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
    /// The folder of an agent with no repo, with all that is in it, and what
    /// `session` says of the session and all kept under its name.
    Folder {
        session: &'a SessionFate,
        contents: &'a Contents,
    },
}

impl<'a> Deletes<'a> {
    pub fn branches(self) -> Option<&'a Several<DoomedBranch>> {
        match self {
            Self::Agent { branches, .. } => branches,
            Self::Session { .. } | Self::Folder { .. } => None,
        }
    }
}

/// What the user agreed to lose, which the last look goes by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Agreed {
    Nothing,
    /// The hazards of the plan. A folder may hold no more than those. A
    /// worktree has to be on the same branch with the same branches to delete.
    Shown,
    /// Whatever is in the folder by then, as long as it is the same folder.
    Anything,
}

/// A removal the user has agreed to. Only [`RemovalPlan::approve`],
/// [`Hazardous::force`] and [`RemovalPlan::discard`] make one.
#[derive(Debug)]
pub struct Approved {
    plan: Box<RemovalPlan>,
    agreed: Agreed,
}

/// What the user agreed to lose without being shown it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Consent {
    /// Nothing: refuse if anything would be lost.
    Clean,
    /// Unmerged commits and uncommitted files, or whatever is in the folder of
    /// an agent with no repo when it goes. See [`RemovalPlan::discard`].
    Discard,
}

impl Approved {
    pub fn plan(&self) -> &RemovalPlan {
        &self.plan
    }

    pub fn name(&self) -> SessionName {
        self.plan().name()
    }

    /// The same removal after those of the worktrees and folders `gone`,
    /// which the user was shown with it. When one of them was why all that is
    /// kept under the name would stay, that is looked at again.
    pub fn once_gone(mut self, svc: Services<'_>, gone: &[PathBuf]) -> Result<Self> {
        if let Target::Agent { estate, shown } = &mut self.plan.target
            && let SessionFate::GoesAlone(Keeper::Namesake(other)) = &shown.fate
            && gone.contains(other)
        {
            match Holder::look(svc, &estate.home())?.shown().fate {
                SessionFate::Stays(_) => {}
                fate => shown.fate = fate,
            }
        }
        Ok(self)
    }
}

impl RemovalPlan {
    pub fn name(&self) -> SessionName {
        match &self.target {
            Target::Agent { estate, .. } => estate.home().name().session(),
            Target::Session { picked, .. } => picked.name().clone(),
        }
    }

    /// Everything the removal would lose, the worktree's own first.
    pub fn hazards(&self) -> Vec<Hazard> {
        match &self.target {
            Target::Agent { estate, .. } => estate.hazards(),
            Target::Session { .. } => Vec::new(),
        }
    }

    /// What the worktree itself would lose, apart from its branches.
    pub fn worktree_hazards(&self) -> Vec<Hazard> {
        match &self.target {
            Target::Agent {
                estate: Estate::Worktree { survey, .. },
                ..
            } => survey.losses.iter().map(|l| l.hazard()).collect(),
            Target::Agent {
                estate: Estate::Folder { .. },
                ..
            }
            | Target::Session { .. } => Vec::new(),
        }
    }

    /// What removal deletes, for describing it.
    pub fn deletes(&self) -> Deletes<'_> {
        match &self.target {
            Target::Agent { estate, shown } => match estate {
                Estate::Worktree {
                    worktree,
                    survey,
                    repo: _,
                } => Deletes::Agent {
                    worktree,
                    session: &shown.fate,
                    branches: survey.branches.as_ref(),
                },
                Estate::Folder {
                    folder: _,
                    contents,
                } => Deletes::Folder {
                    session: &shown.fate,
                    contents,
                },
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
            Ok(Approved {
                plan: Box::new(self),
                agreed: Agreed::Nothing,
            })
        } else {
            Err(Hazardous(Box::new(self)))
        }
    }

    /// Approval by a user who wasn't shown the plan and asked for everything
    /// to be discarded. A worktree that would have lost nothing when it was
    /// planned is still held to that.
    pub fn discard(self) -> Approved {
        match &self.target {
            Target::Agent {
                estate: Estate::Folder { .. },
                ..
            } => Approved {
                plan: Box::new(self),
                agreed: Agreed::Anything,
            },
            Target::Agent {
                estate: Estate::Worktree { .. },
                ..
            }
            | Target::Session { .. } => self.approve().unwrap_or_else(Hazardous::force),
        }
    }
}

/// What a name refers to for removal.
#[derive(Debug)]
pub enum ToRemove {
    Agent(Removable),
    Record(Box<RecordOnly>),
}

/// An agent that only its record keeps under its name: it has no session, and
/// any worktree or folder of the name is another's.
#[derive(Debug)]
pub struct RecordOnly {
    name: SessionName,
    record: AgentRecord,
}

/// The agent worktree or folder that has `name`, otherwise its session,
/// otherwise its record.
pub fn to_remove(svc: Services<'_>, name: &SessionName) -> Result<ToRemove> {
    unmoved(svc, name)?;
    let session = find_session(svc, name)?;
    let mut home = match name.as_str().parse::<AgentName>() {
        Ok(agent) => find_home(svc, &agent, session.as_ref())?,
        Err(_) => None,
    };
    if session.is_none()
        && let Some(at) = &home
        && let Err(Error::Taken { .. }) = OwnRecord::of(svc, name, at.path(), None)
    {
        home = None;
    }
    let removable = match (home, session) {
        (Some(Home::Worktree(worktree)), _) => Removable::Worktree(worktree),
        (Some(Home::Folder(folder)), _) => Removable::Folder(folder),
        (None, Some(session)) => Removable::Session(ListedSession::from(&session)),
        (None, None) => {
            let record = svc.store.record(name)?;
            let record = record.ok_or_else(|| Error::NotFound(name.clone()))?;
            let name = name.clone();
            return Ok(ToRemove::Record(Box::new(RecordOnly { name, record })));
        }
    };
    Ok(ToRemove::Agent(removable))
}

impl RecordOnly {
    /// Where it works, when its record says.
    pub fn home(&self) -> Option<&Path> {
        self.record.home()
    }

    /// Frees its name. What it was working on stays.
    pub fn remove(self, svc: Services<'_>) -> Result<(BackgroundFate, ScratchFate)> {
        let Self { name, record } = self;
        let agent = || Some(Conversant::recorded(&name, &record));
        let shown = beside(svc, &name, agent(), Presence::Exited)?;
        let halted = halt(svc, &name, agent(), None, &shown, Patience::SETTLE)?;
        let (stopped, scratch) = Stopped::recorded(svc, &name, record)?;
        stopped.reserve(svc.host)?.delete(svc.store)?;
        Ok((halted.into_background(), scratch))
    }
}

struct Seen {
    target: Target,
    to_stop: ToStop,
    background: BackgroundFate,
}

impl Seen {
    fn session(svc: Services<'_>, listed: ListedSession) -> Result<Self> {
        let session = Picked::look(svc.host, &listed)?.ok_or(Error::SessionGone(listed.name))?;
        let conversant = session.conversant();
        Ok(Self {
            to_stop: session.to_stop(svc.own),
            background: beside(svc, session.name(), Some(conversant), session.presence())?,
            target: Target::Session {
                scratch: session.scratch(svc)?,
                picked: session,
            },
        })
    }

    fn agent(svc: Services<'_>, home: Home) -> Result<Self> {
        let holder = Holder::look(svc, &home)?;
        let name = home.name().session();
        let shown = holder.shown();
        Ok(Self {
            to_stop: holder.to_stop(&home, svc.own),
            background: beside(svc, &name, holder.conversant(&home), holder.presence())?,
            target: Target::Agent {
                estate: Estate::take(svc, home, &shown.fate)?,
                shown,
            },
        })
    }
}

/// The session this process runs in is never offered for killing, and
/// removing it is a [`Planned::Own`]. A worktree or folder whose name
/// another checkout's session has is removed without that session, even from
/// inside it.
pub fn plan_removal(
    svc: Services<'_>,
    target: Removable,
) -> Result<Planned<RemovalPlan, OwnRemoval>> {
    let name = match &target {
        Removable::Session(listed) => listed.name.clone(),
        Removable::Worktree(worktree) => worktree.name().session(),
        Removable::Folder(folder) => folder.name().session(),
    };
    unmoved(svc, &name)?;
    let Seen {
        target,
        to_stop,
        background,
    } = match target {
        Removable::Session(listed) => Seen::session(svc, listed)?,
        Removable::Worktree(worktree) => Seen::agent(svc, Home::Worktree(worktree))?,
        Removable::Folder(folder) => Seen::agent(svc, Home::Folder(folder))?,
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
        .repo_of(worktree.searchable())?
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
    Folder {
        folder: OwnFolder,
        session: SessionFate,
        background: BackgroundFate,
        warnings: Vec<String>,
    },
}

fn look_again(svc: Services<'_>, picked: &Picked) -> Result<Picked> {
    match picked.look_again(svc.host, svc.own)? {
        Relook::Same(session) => Ok(session),
        Relook::Changed => Err(Error::Changed(picked.name().clone())),
        Relook::Caller => Err(Error::OwnSession(picked.name().clone())),
    }
}

/// Removes a session that has no agent worktree. Stopping can take seconds,
/// so everything is looked at again after it.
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
    look_again(svc, &picked.killed())?
        .stopped(svc, &scratch)?
        .ok_or_else(|| Error::Changed(name.clone()))?
        .reserve(svc.host)?
        .delete(svc.store)?;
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
    let Approved { plan, agreed } = approved;
    unmoved(svc, &plan.name())?;
    let (estate, shown) = match plan.target {
        Target::Session { picked, scratch } => {
            return remove_session(svc, &picked, scratch, &plan.background, patience);
        }
        Target::Agent { estate, shown } => (estate, shown),
    };
    let home = estate.home();

    // Only once the directory is safely in the trash is the session deleted
    // for good.
    let stopping = Stopping::look(svc, &home, &shown)?;
    let stopped = stopping.stop(svc, &plan.background, patience)?;
    // The reflogs that name the agent's branches go with the worktree's
    // admin dir when it is pruned, so the last look is before the move.
    estate.look_again(svc, &shown.fate, agreed, stopped.halted())?;

    let trash = svc.layout.trash();
    std::fs::create_dir_all(&trash).map_err(io_error(format!("creating {}", trash.display())))?;
    let slot = svc.layout.trash_slot(home.name());
    let doomed = stopped.reserve(svc)?;
    std::fs::rename(home.path(), slot.path()).map_err(io_error(format!(
        "moving {} to the trash",
        home.path().display()
    )))?;

    let mut warnings = Vec::new();
    let mut warn = |step: &str, result: Result<()>| match result {
        Ok(()) => true,
        Err(e) => {
            warnings.push(format!("{step}: {e}"));
            false
        }
    };
    warn(&says("forgetting the agent"), doomed.delete(svc.store));
    let (worktree, repo, planned) = match estate {
        Estate::Worktree {
            worktree,
            repo,
            survey,
        } => (worktree, repo, survey),
        Estate::Folder { folder, .. } => {
            return Ok(Removed::Folder {
                folder,
                session: shown.fate,
                background: stopped.into_background(),
                warnings,
            });
        }
    };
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
        background: stopped.into_background(),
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
        let Some(repo) = svc.vcs.repo_of(worktree.searchable())? else {
            continue;
        };
        let survey = Survey::take(svc, &repo, &worktree)?;
        if survey.hazards().is_empty() {
            clean.push((worktree, survey.head));
        }
    }
    Ok(clean)
}
