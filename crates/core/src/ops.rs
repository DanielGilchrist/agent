use crate::brand::says;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::SystemTime;

use crate::activity::{
    Activity, AgentId, Hold, Launched, Lineage, MainEvent, Move, Reported, Run, Standing, TaskId,
    TranscriptRef,
};
use crate::conversation::OwnConversation;
use crate::discover::{self, Warning};
use crate::model::{
    self, HostedRepo, HostedWorktree, Hosting, Presence, Snapshot, Startable, ToStop, Unremovable,
};
use crate::names::{
    AgentName, BranchName, Checkout, InvalidPrompt, NameError, NameLimit, Prompt, SessionName,
};
use crate::paths::{AgentWorktree, Layout, OwnFolder, PathError, RepoRoot, WorktreeState};
use crate::ports::{
    ActivityDetail, AgentRecord, Attachment, BranchPullRequest, CommandOutput, ConfigFile, Fetch,
    Forge, Harness, HarnessError, HarnessId, Harnesses, HostError, LaunchCtx, Launches, ListError,
    Listing, Log, Probe, ReadTo, SessionHost, SessionInfo, SessionStatus, Store, StoreError,
    TitleRead, TranscriptStamp, Unlisting, Vcs, WhenDown, Word, WorktreeStart,
};
use crate::predecessor::{Inheritance, Predecessor};
use crate::process::{CommandError, LaunchSpec, can_run};
use crate::sentence::Sentence;
use crate::tenancy::{self, Occupant, OwnRecord, SessionListing, Site, Tenancy, has_record};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Name(#[from] NameError),
    #[error(transparent)]
    Prompt(#[from] InvalidPrompt),
    #[error(transparent)]
    Path(#[from] PathError),
    #[error(transparent)]
    Command(#[from] CommandError),
    #[error(transparent)]
    Host(HostError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Harness(#[from] HarnessError),
    #[error(transparent)]
    Move(#[from] MoveError),
    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: io::Error,
    },
    #[error("multiple worktrees are named {name}. Remove the duplicates first: {}", display_paths(.paths))]
    Ambiguous {
        name: AgentName,
        paths: Vec<PathBuf>,
    },
    #[error("{}", self.told())]
    NotFound(SessionName),
    #[error("{0} is still being created. Try again in a moment")]
    Creating(AgentName),
    #[error("not inside a git repository (pass --repo)")]
    NoRepo,
    #[error("{0} is not inside a git repository")]
    NotARepo(PathBuf),
    #[error("{} is on a branch with no commits. Make one first", .0.path().display())]
    NoCommits(RepoRoot),
    #[error("{0} can't be listed: paths must be UTF-8 without newlines")]
    Unstorable(PathBuf),
    #[error("{0} already exists. Move it aside first")]
    Occupied(PathBuf),
    #[error("{}", self.told())]
    WorktreeGone { name: SessionName, path: PathBuf },
    #[error("{}", self.told())]
    NotRunning(SessionName),
    #[error("{}", self.told())]
    Held { name: SessionName, hold: Hold },
    #[error("{}", self.told())]
    NoImagePaste(SessionName),
    #[error("would lose work: {}", removal::describe_hazards(.0))]
    Hazards(Vec<Hazard>),
    #[error("{}", self.told())]
    ChangedWhileStarting(SessionName),
    #[error("{}", self.told())]
    OwnSession(SessionName),
    #[error("{}", self.told())]
    Changed(SessionName),
    #[error("{}", self.told())]
    SessionGone(SessionName),
    #[error("{}", self.told())]
    WouldStop {
        name: SessionName,
        stops: Box<Stops>,
    },
    #[error("{}", self.told())]
    Survives {
        name: SessionName,
        label: &'static str,
    },
    #[error("{}", self.told())]
    StillInTerminal {
        name: SessionName,
        label: &'static str,
    },
    #[error("{}", self.told())]
    OpenElsewhere {
        name: SessionName,
        label: &'static str,
    },
    #[error("{}", self.told())]
    Lingers(SessionName),
    #[error("{}", self.told())]
    NotStarted(SessionName),
    #[error(transparent)]
    StartFailed(#[from] StartFailed),
    #[error("{}", self.told())]
    NotStartedYet(SessionName),
    #[error("{}", self.told())]
    Taken { name: SessionName, path: PathBuf },
    #[error(transparent)]
    NamedRepo(#[from] NamedRepo),
    #[error("{0} appeared since it was checked. Try again")]
    Appeared(AgentName),
    #[error("{branch} is checked out at {}, {}", .path.display(), says("outside the agent worktrees"))]
    CheckedOutElsewhere { branch: BranchName, path: PathBuf },
    #[error("branch {0} not found locally or on origin")]
    BranchNotFound(BranchName),
    #[error("{name} is {} {}", says("already an agent on"), .on.as_ref().map_or("a detached HEAD".to_string(), ToString::to_string))]
    NameTaken {
        name: AgentName,
        on: Option<BranchName>,
    },
    #[error("{}", self.told())]
    NoRecord(SessionName),
    #[error("unknown harness {0}")]
    UnknownHarness(HarnessId),
    #[error("{label} isn't installed: {}", not_found(.program))]
    NotInstalled {
        label: &'static str,
        program: OsString,
    },
}

/// The repo that has the name a new agent would.
#[derive(Debug, thiserror::Error)]
pub enum NamedRepo {
    #[error("the repo {} has that name", .0.path().display())]
    There(RepoRoot),
    #[error(
        "the repo {path} has that name but is gone. `{me} forget {path}` drops it",
        path = .0.path().display(),
        me = crate::command::name()
    )]
    Gone(RepoRoot),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

fn not_found(program: &OsStr) -> String {
    let shown = program.display();
    if program.as_bytes().contains(&b'/') {
        format!("{shown} isn't a program that can be run")
    } else {
        format!("there is no `{shown}` on your PATH")
    }
}

fn display_paths(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

fn io_error(context: impl Into<String>) -> impl FnOnce(io::Error) -> Error {
    move |source| Error::Io {
        context: context.into(),
        source,
    }
}

/// Owned ports, for callers that outlive a borrow (the TUI's worker thread).
pub struct Backend {
    pub vcs: Box<dyn Vcs>,
    pub forge: Box<dyn Forge>,
    pub host: Box<dyn SessionHost>,
    pub store: Box<dyn Store>,
    pub harnesses: Box<dyn Harnesses>,
    pub config: Box<dyn ConfigFile>,
    pub layout: Layout,
    pub exe: PathBuf,
    /// The session this process runs in, read once at startup.
    pub own: Option<SessionName>,
    /// What the attach commands this process returns are for.
    pub attachment: Attachment,
}

impl Backend {
    pub fn services(&self) -> Services<'_> {
        Services {
            vcs: self.vcs.as_ref(),
            forge: self.forge.as_ref(),
            host: self.host.as_ref(),
            store: self.store.as_ref(),
            harnesses: self.harnesses.as_ref(),
            layout: &self.layout,
            exe: &self.exe,
            own: self.own.as_ref(),
            attachment: self.attachment,
        }
    }
}

impl Error {
    /// What it says, with the agent it is about kept apart.
    pub fn told(&self) -> Sentence {
        match self {
            Self::NotFound(name) => {
                Sentence::ending(format!("{} named ", says("no agent or session")), name)
            }
            Self::WorktreeGone { name, path } => Sentence::opening(
                name,
                format!(
                    "'s worktree {} is gone. Run this from its repo to recreate it",
                    path.display()
                ),
            ),
            Self::NotRunning(name) => Sentence::opening(
                name,
                " isn't running, so the prompt can't be delivered. Attach first, then send it",
            ),
            Self::Held { name, hold } => Sentence::naming(
                "nothing sent: ",
                name,
                format!("{} · {}", hold.says(&""), hold.hint()),
            ),
            Self::NoImagePaste(name) => {
                Sentence::opening(name, "'s harness has no way to paste an image")
            }
            Self::ChangedWhileStarting(name) => {
                Sentence::opening(name, " changed while it was starting. Try again")
            }
            Self::OwnSession(name) => Sentence::opening(
                name,
                " is the session this runs in. Do it from somewhere else",
            ),
            Self::Changed(name) => {
                Sentence::opening(name, " changed since it was shown. Check it again")
            }
            Self::SessionGone(name) => Sentence::naming(
                "the session ",
                name,
                " that was listed is gone. Check it again",
            ),
            Self::WouldStop { name, stops } => {
                Sentence::opening(name, format!(" {}", stops.became()))
            }
            Self::Survives { name, label } => Sentence::naming(
                format!("{label} is still running for "),
                name,
                " after it was stopped",
            ),
            Self::StillInTerminal { name, label } => {
                Sentence::naming(format!("{label} for "), name, " is still in a terminal")
            }
            Self::OpenElsewhere { name, label } => Sentence::naming(
                format!("{label} for "),
                name,
                " is open in another terminal",
            ),
            Self::Lingers(name) => Sentence::opening(name, " is still running after it was killed"),
            Self::NotStarted(name) => Sentence::opening(name, " didn't start"),
            Self::NotStartedYet(name) => Sentence::opening(
                name,
                " hasn't started yet. Attach to see what it's waiting for",
            ),
            Self::Taken { name, path } => {
                Sentence::opening(name, format!(" is taken by {}", path.display()))
            }
            Self::NoRecord(name) => Sentence::naming(
                format!("{} for ", says("no agent record")),
                name,
                format!(", so {} didn't start it", crate::command::name()),
            ),
            Self::Host(error) => error.told(),
            Self::StartFailed(error) => error.told(),
            Self::Move(error) => error.told(),
            Self::Name(_)
            | Self::Prompt(_)
            | Self::Path(_)
            | Self::Command(_)
            | Self::Store(_)
            | Self::Harness(_)
            | Self::Io { .. }
            | Self::Hazards(_)
            | Self::Ambiguous { .. }
            | Self::Creating(_)
            | Self::NoRepo
            | Self::NotARepo(_)
            | Self::NoCommits(_)
            | Self::Unstorable(_)
            | Self::Occupied(_)
            | Self::NamedRepo(_)
            | Self::Appeared(_)
            | Self::CheckedOutElsewhere { .. }
            | Self::BranchNotFound(_)
            | Self::NameTaken { .. }
            | Self::UnknownHarness(_)
            | Self::NotInstalled { .. } => self.to_string().into(),
        }
    }

    /// Why `name` wasn't removed.
    pub fn unremovable(name: SessionName, why: Unremovable) -> Self {
        match why {
            Unremovable::NothingThere => Self::NotFound(name),
        }
    }
}

impl From<HostError> for Error {
    fn from(error: HostError) -> Self {
        match error {
            HostError::Replaced(name) => Self::Changed(name),
            error @ (HostError::Io { .. } | HostError::Detach { .. } | HostError::Live(_)) => {
                Self::Host(error)
            }
        }
    }
}

/// The ports a use case runs against, plus the binary to put in pane commands.
#[derive(Clone, Copy)]
pub struct Services<'a> {
    pub vcs: &'a dyn Vcs,
    pub forge: &'a dyn Forge,
    pub host: &'a dyn SessionHost,
    pub store: &'a dyn Store,
    pub harnesses: &'a dyn Harnesses,
    pub layout: &'a Layout,
    pub exe: &'a Path,
    pub own: Option<&'a SessionName>,
    pub attachment: Attachment,
}

impl Services<'_> {
    /// Attaches to a live session. One that ended isn't started again, so a
    /// start that failed is never repeated by showing it.
    pub fn attach(&self, name: &SessionName) -> LaunchSpec {
        self.host.attach(name, self.attachment, WhenDown::Fail)
    }

    pub fn harness(&self, id: &HarnessId) -> Result<&dyn Harness> {
        self.harnesses
            .get(id)
            .ok_or_else(|| Error::UnknownHarness(id.clone()))
    }
}

pub fn snapshot(svc: Services<'_>) -> Result<(Snapshot, Vec<Warning>)> {
    let refreshed = refresh(svc, &discover::Catalogue::default())?;
    Ok((refreshed.snapshot, refreshed.warnings))
}

/// A snapshot and the pins that no longer point at anything. Nothing is
/// written: [`unpin_vanished`] does that, and only the TUI's refresh calls it.
pub struct Refreshed {
    pub snapshot: Snapshot,
    pub warnings: Vec<Warning>,
    pub vanished: discover::VanishedPins,
}

/// Discovers and assembles. `catalogue` names the repos a pin may stand for
/// beyond the ones discovered, so `vanished` is only trustworthy for the
/// refresh that has the real one. Callers that don't prune ignore it.
pub fn refresh(svc: Services<'_>, catalogue: &discover::Catalogue) -> Result<Refreshed> {
    let listed = svc.store.repos()?;
    let pins = svc.store.pinned()?;
    let mut obs = discover::observe(svc.vcs, svc.host, svc.store, svc.layout, &listed)?;
    let assembled =
        discover::assemble_checked(&obs, svc.layout, &pins, catalogue, svc.host.name_limit());
    let mut warnings = assembled.warnings;
    warnings.append(&mut obs.warnings);
    Ok(Refreshed {
        snapshot: assembled
            .snapshot
            .with_usual_parent(usual_parent(&listed).map(Path::to_path_buf)),
        warnings,
        vanished: assembled.vanished,
    })
}

/// Drops pins [`refresh`] found vanished. A failure is noted in the error
/// log, and the pin is tried again on the next refresh.
pub fn unpin_vanished(svc: Services<'_>, vanished: &discover::VanishedPins) {
    for name in vanished.names() {
        if let Err(error) = svc.store.unpin(name) {
            svc.store
                .note(&format!("unpinning vanished {name}: {error}"));
        }
    }
}

/// Pins an agent or repo session that exists, so a pin never starts out
/// pointing at nothing.
pub fn pin(svc: Services<'_>, name: &SessionName) -> Result<()> {
    let (snapshot, _) = snapshot(svc)?;
    if snapshot.entry(name).is_none() {
        return Err(Error::NotFound(name.clone()));
    }
    Ok(svc.store.pin(name)?)
}

pub fn repo_for(svc: Services<'_>, dir: &Path) -> Result<Option<RepoRoot>> {
    Ok(discover::repo_of(svc.vcs, svc.layout, dir)?)
}

/// Keeps the repo containing `dir` in the list, so the TUI shows it with
/// nothing running in it. The repo must be nameable as a session, or it
/// could never show.
pub fn list_repo(svc: Services<'_>, dir: &Path) -> Result<Listed> {
    let repo = repo_for(svc, dir)?.ok_or_else(|| Error::NotARepo(dir.to_path_buf()))?;
    listable(svc, &repo)?;
    let listing = svc.store.list_repo(&repo)?;
    Ok(Listed { repo, listing })
}

/// Why `repo` couldn't be listed: its name can't be a session, or its
/// path can't be stored.
fn listable(svc: Services<'_>, repo: &RepoRoot) -> Result<HostedRepo> {
    let hosted = HostedRepo::admit(svc.host.name_limit(), repo.clone())?;
    if repo.path().to_str().is_none_or(|p| p.contains('\n')) {
        return Err(Error::Unstorable(repo.path().to_path_buf()));
    }
    Ok(hosted)
}

/// What [`list_repo`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub repo: RepoRoot,
    pub listing: Listing,
}

/// Drops `dir` from the list: as written when it's listed that way (so a
/// path that isn't a repo any more can be forgotten), else the repo
/// containing it. The repo stays discovered while sessions or agent
/// worktrees belong to it.
pub fn unlist_repo(svc: Services<'_>, dir: &Path) -> Result<Unlisted> {
    let as_written = RepoRoot::new(dir.to_path_buf())?;
    let repo = if svc.store.repos()?.contains(&as_written) {
        as_written
    } else {
        repo_for(svc, dir)?.unwrap_or(as_written)
    };
    let unlisting = svc.store.unlist_repo(&repo)?;
    Ok(Unlisted { repo, unlisting })
}

/// The pull requests of the agents' `branches` in `repo`, from one ask of
/// the forge. Origin's default branch is left out, since forks open pull
/// requests from branches of the same name; when it can't be read, `main`
/// and `master` are.
pub fn branch_pull_requests(
    svc: Services<'_>,
    repo: &RepoRoot,
    branches: &BTreeSet<BranchName>,
) -> std::result::Result<Vec<BranchPullRequest>, ListError> {
    let trunk = svc.vcs.trunk(repo).ok().flatten();
    let asked: Vec<BranchName> = branches
        .iter()
        .filter(|branch| match &trunk {
            Some(trunk) => !trunk.tracks(branch),
            None => !matches!(branch.as_str(), "main" | "master"),
        })
        .cloned()
        .collect();
    if asked.is_empty() {
        return Ok(Vec::new());
    }
    svc.forge.branch_pull_requests(repo, &asked)
}

/// What [`unlist_repo`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unlisted {
    pub repo: RepoRoot,
    pub unlisting: Unlisting,
}

pub(crate) fn find_session(svc: Services<'_>, name: &SessionName) -> Result<Option<SessionInfo>> {
    Ok(svc.host.sessions()?.into_iter().find(|s| &s.name == name))
}

/// What the session named after `site` is to it.
fn tenancy(svc: Services<'_>, site: &Site) -> Result<Tenancy> {
    Ok(Tenancy::look(svc.host, svc.layout, site)?)
}

fn is_live(svc: Services<'_>, name: &SessionName) -> Result<bool> {
    Ok(matches!(
        find_session(svc, name)?.map(|s| s.status),
        Some(SessionStatus::Live { .. })
    ))
}

/// The session a checkout called `name` is opened with. One launched in an own
/// folder is refused, and any other goes by name.
fn checkout_session(svc: Services<'_>, name: &SessionName) -> Result<Option<SessionInfo>> {
    let session = find_session(svc, name)?;
    let folder = session
        .as_ref()
        .and_then(|session| tenancy::own_folder(session, svc.layout));
    match folder {
        Some(folder) => Err(Error::Taken {
            name: name.clone(),
            path: folder.path().to_path_buf(),
        }),
        None => Ok(session),
    }
}

fn find_folder(svc: Services<'_>, name: &AgentName) -> Result<Option<OwnFolder>> {
    let context = format!("scanning {}", svc.layout.own_folders_dir().display());
    let folders = svc.layout.own_folders().map_err(io_error(context))?;
    Ok(folders.into_iter().find(|folder| folder.name() == name))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Home {
    Worktree(AgentWorktree),
    Folder(OwnFolder),
}

impl Home {
    pub(crate) fn path(&self) -> &Path {
        match self {
            Self::Worktree(worktree) => worktree.path(),
            Self::Folder(folder) => folder.path(),
        }
    }

    pub(crate) fn name(&self) -> &AgentName {
        match self {
            Self::Worktree(worktree) => worktree.name(),
            Self::Folder(folder) => folder.name(),
        }
    }

    fn startable(&self, limit: NameLimit) -> Result<Startable, NameError> {
        match self {
            Self::Worktree(worktree) => Hosting::admit(limit, worktree.clone()).startable(),
            Self::Folder(folder) => Hosting::admit(limit, folder.clone()).startable(),
        }
    }
}

/// Where the agent `name` works, if it has a directory. `session` is the one of
/// its name. Whether a folder has the name goes as in discovery, and is settled
/// before any worktree is looked for.
fn find_home(
    svc: Services<'_>,
    name: &AgentName,
    session: Option<&SessionInfo>,
) -> Result<Option<Home>> {
    let sessions = SessionListing::seen(session.map_or(&[], std::slice::from_ref), svc.layout);
    let (folder, unread) = match find_folder(svc, name) {
        Ok(folder) => (folder, None),
        Err(unread) => (None, Some(unread)),
    };
    if let Some(folder) = folder {
        let site = Site::NoRepo(folder.clone());
        let has_the_name = match sessions.tenancy(&site) {
            Tenancy::Ours(_) => true,
            Tenancy::Theirs { .. } => false,
            Tenancy::Unplaced(_) | Tenancy::Vacant(_) => {
                holder(svc, &name.session())?.is_none() || has_record(svc.store, svc.layout, &site)
            }
        };
        if has_the_name {
            return Ok(Some(Home::Folder(folder)));
        }
    }
    let launched_in_one = sessions.dirs().any(|dir| svc.layout.among_own_folders(dir));
    let worktree = find_worktree(svc, name)?;
    match unread {
        // The name may be a folder's when its session was launched in one, or
        // when nothing else has it.
        Some(unread) if launched_in_one || (worktree.is_none() && session.is_none()) => Err(unread),
        Some(_) | None => Ok(worktree.map(Home::Worktree)),
    }
}

/// Where the checkout that discovery finds under `name` is. Asks git about
/// every repo.
pub(crate) fn holder(svc: Services<'_>, name: &SessionName) -> Result<Option<PathBuf>> {
    let listed = svc.store.repos()?;
    Ok(discover::checkout_named(svc, &listed, name)?)
}

/// The one agent worktree named `name`, if any.
/// One git is still creating is an error rather than absent, so nothing
/// tries to start or replace it. An unlinked one is still the agent's,
/// and an empty directory counts as absent.
fn find_worktree(svc: Services<'_>, name: &AgentName) -> Result<Option<AgentWorktree>> {
    let found = svc.layout.named(name).map_err(io_error(format!(
        "scanning {}",
        svc.layout.root().display()
    )))?;
    let mut ready: Vec<AgentWorktree> = Vec::new();
    for (wt, state) in found {
        match state {
            WorktreeState::Ready | WorktreeState::Unlinked(_) => ready.push(wt),
            WorktreeState::Initialising => return Err(Error::Creating(name.clone())),
            WorktreeState::Gone => {}
        }
    }
    if ready.len() > 1 {
        let paths = ready.iter().map(|wt| wt.path().to_path_buf()).collect();
        return Err(Error::Ambiguous {
            name: name.clone(),
            paths,
        });
    }
    Ok(ready.pop())
}

pub(crate) struct AttachFacts<'a> {
    pub name: &'a AgentName,
    pub existing: Option<&'a Home>,
    pub session: Option<&'a SessionInfo>,
    pub repo: Option<&'a RepoRoot>,
    pub layout: &'a Layout,
    pub limit: NameLimit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Plan {
    /// The session exists. Attach, resurrecting it if it exited.
    Attach {
        session: SessionName,
        presence: Presence,
        cwd: Option<PathBuf>,
    },
    Start(Start),
    /// The session is alive but its worktree is gone.
    Recreate {
        worktree: StillRunning,
        repo: RepoRoot,
    },
    /// Its folder is a repo somewhere else by now, and the rest of the move is
    /// still to do.
    FinishMove(Landed),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Start {
    Existing(Startable),
    New {
        worktree: HostedWorktree,
        repo: RepoRoot,
    },
}

/// How to reach an agent. Only [`plan`] makes these.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachPlan(Plan);

impl AttachPlan {
    pub fn session(&self) -> SessionName {
        match &self.0 {
            Plan::Attach { session, .. } => session.clone(),
            Plan::Start(Start::Existing(at)) => at.name(),
            Plan::Start(Start::New { worktree, .. }) => worktree.host().session().clone(),
            Plan::Recreate { worktree, .. } => worktree.hosted().host().session().clone(),
            Plan::FinishMove(landed) => landed.session().clone(),
        }
    }

    /// The worktree this will create, where a prompt would be the first
    /// message.
    pub fn new_worktree(&self) -> Option<&AgentWorktree> {
        match &self.0 {
            Plan::Start(Start::New { worktree, .. }) => Some(worktree.at()),
            _ => None,
        }
    }
}

pub(crate) fn plan_attach(facts: &AttachFacts<'_>) -> Result<AttachPlan> {
    let plan = match (facts.existing, facts.session) {
        // An exited agent starts again through `agent exec` rather than
        // whatever command the session host cached, so it gets today's launch.
        (
            Some(home),
            None
            | Some(SessionInfo {
                status: SessionStatus::Exited { .. },
                ..
            }),
        ) => Plan::Start(Start::Existing(home.startable(facts.limit)?)),
        (Some(home), Some(s)) => Plan::Attach {
            session: s.name.clone(),
            presence: s.status.presence(),
            cwd: Some(home.path().to_path_buf()),
        },
        (None, Some(s)) => match &s.status {
            SessionStatus::Exited { .. } => Plan::Attach {
                session: s.name.clone(),
                presence: Presence::Exited,
                cwd: None,
            },
            SessionStatus::Live { cwd: Some(cwd) } => {
                match StillRunning::find(s, facts.layout, facts.limit)? {
                    Some(worktree) => {
                        let gone = worktree.hosted().at();
                        let own_repo = facts
                            .repo
                            .filter(|r| facts.layout.worktree(r, facts.name.clone()) == *gone);
                        let repo = own_repo.ok_or_else(|| Error::WorktreeGone {
                            name: s.name.clone(),
                            path: gone.path().to_path_buf(),
                        })?;
                        Plan::Recreate {
                            repo: repo.clone(),
                            worktree,
                        }
                    }
                    None => Plan::Attach {
                        session: s.name.clone(),
                        presence: Presence::Live,
                        cwd: Some(cwd.clone()),
                    },
                }
            }
            SessionStatus::Live { cwd: None } => Plan::Attach {
                session: s.name.clone(),
                presence: Presence::Live,
                cwd: None,
            },
        },
        (None, None) => {
            let repo = facts.repo.ok_or(Error::NoRepo)?;
            Plan::Start(Start::New {
                worktree: HostedWorktree::admit(
                    facts.limit,
                    facts.layout.worktree(repo, facts.name.clone()),
                )?,
                repo: repo.clone(),
            })
        }
    };
    Ok(AttachPlan(plan))
}

/// How to reach a session that is no agent worktree, such as a repo's own
/// session. Nothing is created: it is attached or it isn't there.
pub fn plan_session(svc: Services<'_>, name: &SessionName) -> Result<AttachPlan> {
    if let Some(landed) = moving::landed(svc, name) {
        return Ok(AttachPlan(Plan::FinishMove(landed)));
    }
    let session = find_session(svc, name)?.ok_or_else(|| Error::NotFound(name.clone()))?;
    let cwd = match &session.status {
        SessionStatus::Live { cwd } | SessionStatus::Exited { cwd } => cwd.clone(),
    };
    Ok(AttachPlan(Plan::Attach {
        session: session.name.clone(),
        presence: session.status.presence(),
        cwd,
    }))
}

/// The repo an agent would be made in, and how it was given.
#[derive(Debug, Clone, Copy)]
pub enum MadeIn<'a> {
    /// The user asked for an agent in it, which one with no repo isn't.
    Asked(&'a RepoRoot),
    /// It is where the command was run, if that is in one.
    Here(Option<&'a RepoRoot>),
}

/// Gathers the facts for `name` and plans how to reach it. A new agent is
/// refused when its name is taken.
pub fn plan(svc: Services<'_>, name: &AgentName, made_in: MadeIn<'_>) -> Result<AttachPlan> {
    if let Some(landed) = moving::landed(svc, &name.session()) {
        return Ok(AttachPlan(Plan::FinishMove(landed)));
    }
    let session = find_session(svc, &name.session())?;
    let existing = find_home(svc, name, session.as_ref())?;
    let repo = match made_in {
        MadeIn::Asked(repo) => {
            let folder = match &existing {
                Some(Home::Folder(folder)) => Some(folder.clone()),
                Some(Home::Worktree(_)) | None => session
                    .as_ref()
                    .and_then(|session| tenancy::launch_folder(session, svc.layout)),
            };
            if let Some(folder) = folder {
                return Err(Error::Taken {
                    name: name.session(),
                    path: folder.path().to_path_buf(),
                });
            }
            Some(repo)
        }
        MadeIn::Here(repo) => repo,
    };
    let plan = plan_attach(&AttachFacts {
        name,
        existing: existing.as_ref(),
        session: session.as_ref(),
        repo,
        layout: svc.layout,
        limit: svc.host.name_limit(),
    })?;
    if let Plan::Start(Start::New { worktree, repo }) = &plan.0 {
        NewWorktree::find(svc, worktree)?;
        default_base(svc, repo)?;
    }
    Ok(plan)
}

/// As [`plan`], but for a checkout, so never the agent of an own folder.
fn plan_checkout(
    svc: Services<'_>,
    name: &AgentName,
    existing: Option<AgentWorktree>,
    repo: Option<&RepoRoot>,
) -> Result<AttachPlan> {
    let session = checkout_session(svc, &name.session())?;
    plan_attach(&AttachFacts {
        name,
        existing: existing.map(Home::Worktree).as_ref(),
        session: session.as_ref(),
        repo,
        layout: svc.layout,
        limit: svc.host.name_limit(),
    })
}

fn default_base(svc: Services<'_>, repo: &RepoRoot) -> Result<WorktreeStart> {
    let base = svc.vcs.base(repo)?;
    let base = base.ok_or_else(|| Error::NoCommits(repo.clone()))?;
    Ok(WorktreeStart::DefaultBase(base))
}

/// `git worktree add`, removing whatever it left behind if it fails.
fn create_worktree(
    svc: Services<'_>,
    repo: &RepoRoot,
    new: &NewWorktree<'_>,
    start: &WorktreeStart,
) -> Result<()> {
    let at = new.hosted().at();
    if at.path().exists() {
        return Err(Error::Occupied(at.path().to_path_buf()));
    }
    svc.vcs.prune_worktrees(repo)?;
    if let Err(e) = svc.vcs.add_worktree(repo, at, start) {
        if at.path().exists() {
            let _ = std::fs::remove_dir_all(at.path());
        }
        let _ = svc.vcs.prune_worktrees(repo);
        return Err(e.into());
    }
    Ok(())
}

/// Proof that the store showed nothing holding text typed into a session.
/// Only [`check_typeable`] makes one, and only [`type_into`] takes it.
struct Clear<'a> {
    name: &'a SessionName,
}

/// Refuses with [`Error::Held`] when the store says text typed into `name`
/// could land in a menu. While it is asking its transcript is read first,
/// since the TUI that would have seen it answered or interrupted may not be
/// running. A session with no activity record at all, one agent didn't start,
/// has nothing to refuse on.
fn check_typeable<'a>(svc: Services<'_>, name: &'a SessionName) -> Result<Clear<'a>> {
    let stored = || Ok::<_, Error>(svc.store.activities()?.remove(name));
    let mut activity = stored()?;
    let asking = activity
        .as_ref()
        .filter(|a| a.hold(SystemTime::now()) == Some(Hold::Asking));
    if let Some((at, standing)) = asking.and_then(Activity::probeable) {
        match probe_transcript(svc, name, at, &standing, None) {
            Ok((_, Some(_))) => activity = stored()?,
            Ok((_, None)) => {}
            Err(e) => svc.store.note(&format!("{name}: {e}")),
        }
    }
    match activity.and_then(|a| a.hold(SystemTime::now())) {
        Some(hold) => Err(Error::Held {
            name: name.clone(),
            hold,
        }),
        None => Ok(Clear { name }),
    }
}

/// What is typed into a running session. Text and a harness's own keys are
/// different variants, so a control byte never travels as text.
#[derive(Debug, Clone, Copy)]
pub enum Injection<'a> {
    /// A message, submitted.
    Message(&'a Prompt),
    /// The harness's key for attaching the image on the clipboard, which the
    /// harness reads itself.
    ImagePaste,
}

/// Types `injection` into the session `clear` is for, using its harness's
/// input encoding. Sessions agent didn't start get the default harness's.
fn type_into(svc: Services<'_>, clear: &Clear<'_>, injection: Injection<'_>) -> Result<()> {
    let harness = harness_for(svc, clear.name)?;
    let bytes = match injection {
        Injection::Message(prompt) => harness.submit(prompt),
        Injection::ImagePaste => harness
            .paste_image()
            .ok_or_else(|| Error::NoImagePaste(clear.name.clone()))?,
    };
    svc.host.write(clear.name, &bytes)?;
    Ok(())
}

/// Types `injection` into a running session unless the store shows a menu
/// could take it.
pub fn inject(svc: Services<'_>, name: &SessionName, injection: Injection<'_>) -> Result<()> {
    type_into(svc, &check_typeable(svc, name)?, injection)
}

/// The harness `name` runs, or the default one for a session agent didn't
/// start.
pub fn harness_for<'a>(svc: Services<'a>, name: &SessionName) -> Result<&'a dyn Harness> {
    match svc.store.record(name)? {
        Some(record) => harness_of(svc, &record),
        None => Ok(svc.harnesses.default_harness()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessAvailability {
    Installed,
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedHarness {
    pub id: HarnessId,
    pub availability: HarnessAvailability,
}

/// Checks which registered harnesses can currently be executed. Advisory for
/// UI pickers; [`Installed::find`] remains the authoritative launch check.
pub fn detect_harnesses(harnesses: &dyn Harnesses) -> Vec<DetectedHarness> {
    let path = std::env::var_os("PATH");
    harnesses
        .all()
        .into_iter()
        .map(|h| DetectedHarness {
            id: h.id().clone(),
            availability: if can_run(h.program(), path.as_deref()) {
                HarnessAvailability::Installed
            } else {
                HarnessAvailability::Missing
            },
        })
        .collect()
}

/// A harness whose program was found. A launch takes one, so what comes before
/// it (a new worktree, stopping the old session) isn't done for an agent that
/// can't start.
#[derive(Clone, Copy)]
struct Installed<'a>(&'a dyn Harness);

impl<'a> Installed<'a> {
    fn find(harness: &'a dyn Harness) -> Result<Self> {
        let program = harness.program();
        if can_run(program, std::env::var_os("PATH").as_deref()) {
            Ok(Self(harness))
        } else {
            Err(Error::NotInstalled {
                label: harness.label(),
                program: program.to_owned(),
            })
        }
    }

    /// The harness the agent `at` would start with: its own when it has a
    /// record, else `harness`.
    fn for_agent(svc: Services<'a>, at: &Startable, harness: &'a dyn Harness) -> Result<Self> {
        Self::of(svc, &OwnRecord::read(svc, at)?, harness)
    }

    fn of(svc: Services<'a>, record: &OwnRecord, harness: &'a dyn Harness) -> Result<Self> {
        Self::find(match record.get() {
            Some(record) => harness_of(svc, record)?,
            None => harness,
        })
    }
}

fn harness_of<'a>(svc: Services<'a>, record: &AgentRecord) -> Result<&'a dyn Harness> {
    svc.harnesses
        .get(record.harness())
        .ok_or_else(|| Error::UnknownHarness(record.harness().clone()))
}

/// Refuses when `plan` would start a harness that isn't installed, for a
/// caller about to ask the user for something first.
pub fn check_installed(svc: Services<'_>, plan: &AttachPlan, harness: &dyn Harness) -> Result<()> {
    match &plan.0 {
        Plan::Start(start) => {
            let at = match start {
                Start::Existing(at) => at.clone(),
                Start::New { worktree, .. } => worktree.clone().into(),
            };
            Installed::for_agent(svc, &at, harness).map(|_| ())
        }
        Plan::Attach { .. } | Plan::Recreate { .. } | Plan::FinishMove(_) => Ok(()),
    }
}

/// What the background command `task` of `name`, working in `workdir`, has
/// printed, as its harness can find it in the agent's own files and its
/// scratch directory.
pub fn command_output(
    svc: Services<'_>,
    name: &SessionName,
    workdir: &Path,
    task: &TaskId,
) -> Result<CommandOutput> {
    let harness = harness_for(svc, name)?;
    let scratch = svc.store.existing_scratch(name)?;
    let own = OwnConversation::of(svc.store, name)?;
    Ok(harness.command_output(workdir, scratch.as_deref(), &own, task)?)
}

/// What `name`, working in `workdir`, has done this activity, as its harness
/// recorded it in the agent's own conversation.
pub fn activity_detail(
    svc: Services<'_>,
    name: &SessionName,
    workdir: &Path,
) -> Result<Option<ActivityDetail>> {
    let own = OwnConversation::of(svc.store, name)?;
    Ok(harness_for(svc, name)?.activity_detail(workdir, &own)?)
}

/// What subagent `id` of `name`, working in `workdir`, was told and has done.
pub fn subagent(
    svc: Services<'_>,
    name: &SessionName,
    workdir: &Path,
    id: &AgentId,
) -> Result<Option<Log>> {
    let own = OwnConversation::of(svc.store, name)?;
    Ok(harness_for(svc, name)?.subagent(workdir, &own, id)?)
}

/// Records what a hook `payload` from the `harness` of `name` means, if it is
/// anything, as reported by a process of `lineage`.
pub fn report(
    store: &dyn Store,
    harness: &dyn Harness,
    name: &SessionName,
    payload: &str,
    lineage: impl FnOnce() -> Lineage,
) -> Result<()> {
    let activity = store.activity(name).ok().flatten();
    let current = activity.as_ref().and_then(Activity::transcript);
    let earlier = activity.iter().flat_map(|known| known.earlier().keys());
    let known: Vec<_> = current.into_iter().chain(earlier).collect();
    let Some(event) = harness.event(payload, &known) else {
        return Ok(());
    };
    let said = event.conversation.as_ref().map(|said| &said.at);
    let went_on =
        |from: &&TranscriptRef| said.is_some_and(|to| to != *from && harness.continued(from, to));
    let event = match current.filter(went_on) {
        Some(from) => event.continuing(from.clone()),
        None => event,
    };
    Ok(store.report(name, event.from_lineage(lineage()))?)
}

/// Reads `name`'s transcript for what `standing` asks, and records the move
/// the answer makes, if it makes one. Nothing is read while `seen` still
/// describes the file.
pub fn probe_transcript(
    svc: Services<'_>,
    name: &SessionName,
    at: &TranscriptRef,
    standing: &Standing,
    seen: Option<&TranscriptStamp>,
) -> Result<(Probe, Option<Move>)> {
    let probe = harness_for(svc, name)?.probe(at, standing, seen)?;
    let moved = standing.moved_by(&probe);
    if let Some(to) = &moved {
        svc.store.apply(name, to)?;
    }
    Ok((probe, moved))
}

/// Reads what the harness of `name` calls the conversation at `at` past
/// `from`, and keeps a title it finds with the agent's activity.
pub fn read_title(
    svc: Services<'_>,
    name: &SessionName,
    at: &TranscriptRef,
    from: Option<&ReadTo>,
) -> Result<Option<TitleRead>> {
    let read = harness_for(svc, name)?.title(at, from)?;
    if let Some(title) = read.as_ref().and_then(|read| read.newest.as_ref()) {
        svc.store.entitle(name, at, title)?;
    }
    Ok(read)
}

fn deliver(svc: Services<'_>, session: &SessionName, task: Option<&Prompt>) -> Result<Delivery> {
    match task {
        Some(task) => {
            inject(svc, session, Injection::Message(task))?;
            Ok(Delivery::Injected)
        }
        None => Ok(Delivery::None),
    }
}

/// A session `agent` has recorded as launching, until the launch is
/// settled. A launch that fails leaves nothing to report from the session,
/// so [`settle`](Self::settle) ends the record on an error.
#[must_use = "a launch mark must be settled with the launch's result"]
struct LaunchMark<'a> {
    svc: Services<'a>,
    name: SessionName,
}

impl LaunchMark<'_> {
    /// `launched`, after ending the record when it failed so a launch that
    /// never came up isn't left reading as starting.
    fn settle<T, E>(self, launched: Result<T, E>) -> Result<T, E> {
        if launched.is_err() {
            let _ = self
                .svc
                .store
                .report(&self.name, Reported::main(MainEvent::Ended));
        }
        launched
    }
}

/// Records that `name` is about to launch, so a record left by an earlier
/// run reads as booting from before the session can be listed. [`exec`]
/// refines it once the harness is started.
fn mark_launch<'a>(svc: Services<'a>, name: &SessionName) -> Result<LaunchMark<'a>> {
    svc.store
        .report(name, Reported::main(MainEvent::Launched(Launched::Marked)))?;
    Ok(LaunchMark {
        svc,
        name: name.clone(),
    })
}

/// Marks a resurrection when `agent` started the session. One it didn't
/// start runs no `agent exec`, so nothing would ever refine or end the mark
/// and the session's missing record, which tells the TUI it can't know what
/// is open in it, would be replaced by a false one.
fn mark_resurrection<'a>(svc: Services<'a>, name: &SessionName) -> Result<Option<LaunchMark<'a>>> {
    let Some(record) = svc.store.record(name)? else {
        return Ok(None);
    };
    Installed::find(harness_of(svc, &record)?)?;
    mark_launch(svc, name).map(Some)
}

/// Starts the exited session `session` again with the command its host kept,
/// and attaches to it.
pub fn resurrect(svc: Services<'_>, session: &SessionName) -> Result<Launch> {
    resurrect_in(svc, session, None)
}

fn resurrect_in(svc: Services<'_>, session: &SessionName, cwd: Option<PathBuf>) -> Result<Launch> {
    if is_live(svc, session)? {
        return join_in(svc, session, None, cwd);
    }
    if let Some(landed) = moving::landed(svc, session) {
        let at = landed.finish(svc)?;
        let harness = harness_for(svc, &at.at().name())?;
        return start_settled(svc, &at, harness, None);
    }
    let mark = mark_resurrection(svc, session)?;
    let word = svc.host.start_detached(session).map_err(Error::from);
    let word = match mark {
        Some(mark) => mark.settle(word),
        None => word,
    }?;
    Ok(launch_to(svc, session, cwd, word, Delivery::None))
}

/// Attaches to the live session `session`, typing `task` into it first.
pub fn join(svc: Services<'_>, session: &SessionName, task: Option<&Prompt>) -> Result<Launch> {
    join_in(svc, session, task, None)
}

fn join_in(
    svc: Services<'_>,
    session: &SessionName,
    task: Option<&Prompt>,
    cwd: Option<PathBuf>,
) -> Result<Launch> {
    let delivery = deliver(svc, session, task)?;
    Ok(launch_to(svc, session, cwd, Word::Never, delivery))
}

/// Creates the agent `name` in `repo`, refusing if anything has taken the
/// name since the caller checked it was free.
pub fn create(
    svc: Services<'_>,
    name: &AgentName,
    repo: &RepoRoot,
    task: Option<&Prompt>,
    harness: &dyn Harness,
) -> Result<Launch> {
    let (worktree, repo) = new_worktree(svc, name, repo)?;
    list_new(svc, &repo)?;
    Ok(start_new(svc, &worktree, &repo, task, None, harness)?)
}

/// [`create`], for an agent that is told what there is of `from`.
pub fn continue_in(
    svc: Services<'_>,
    name: &AgentName,
    repo: &RepoRoot,
    task: Option<&Prompt>,
    from: &Predecessor,
    harness: &dyn Harness,
) -> Result<Launch, Unfinished> {
    let (worktree, repo) = new_worktree(svc, name, repo)?;
    let inheritance = continuing::inheritance(svc, from)?;
    list_new(svc, &repo)?;
    start_new(svc, &worktree, &repo, task, Some(inheritance), harness)
}

/// How far a new agent got before it failed.
#[derive(Debug)]
pub enum Unfinished {
    /// It isn't known to have been made.
    Failed(Error),
    /// Its worktree and record are there, so it can be started again.
    AgentMade {
        worktree: Box<AgentWorktree>,
        why: Error,
    },
}

impl From<Error> for Unfinished {
    fn from(why: Error) -> Self {
        Self::Failed(why)
    }
}

impl From<Unfinished> for Error {
    fn from(unfinished: Unfinished) -> Self {
        match unfinished {
            Unfinished::Failed(why) | Unfinished::AgentMade { why, .. } => why,
        }
    }
}

fn new_worktree(
    svc: Services<'_>,
    name: &AgentName,
    repo: &RepoRoot,
) -> Result<(HostedWorktree, RepoRoot)> {
    let Plan::Start(Start::New { worktree, repo }) = plan(svc, name, MadeIn::Asked(repo))?.0 else {
        return Err(Error::Appeared(name.clone()));
    };
    Ok((worktree, repo))
}

/// The worktree makes the repo show either way, so one that can't be listed
/// just doesn't stay once the agent is gone.
fn list_new(svc: Services<'_>, repo: &RepoRoot) -> Result<()> {
    if listable(svc, repo).is_ok() {
        svc.store.list_repo(repo)?;
    }
    Ok(())
}

fn start_new(
    svc: Services<'_>,
    worktree: &HostedWorktree,
    repo: &RepoRoot,
    task: Option<&Prompt>,
    inheritance: Option<Inheritance>,
    harness: &dyn Harness,
) -> Result<Launch, Unfinished> {
    let (at, installed) = make_new(svc, worktree, repo, inheritance, harness)?;
    start_found(svc, &at, installed, task.cloned()).map_err(|why| Unfinished::AgentMade {
        worktree: Box::new(worktree.at().clone()),
        why,
    })
}

fn make_new<'a>(
    svc: Services<'a>,
    worktree: &HostedWorktree,
    repo: &RepoRoot,
    inheritance: Option<Inheritance>,
    harness: &'a dyn Harness,
) -> Result<(Settled, Installed<'a>)> {
    let at = settle(svc, worktree.clone().into())?;
    let before = OwnRecord::read(svc, at.at())?;
    let installed = Installed::of(svc, &before, harness)?;
    let new = NewWorktree::find(svc, worktree)?;
    create_worktree(svc, repo, &new, &default_base(svc, repo)?)?;
    let opened = AgentRecord::in_new_worktree(installed.0.id().clone(), inheritance);
    recorded::replace(svc, at.at(), &before, opened)?;
    Ok((at, installed))
}

/// Carries out an [`AttachPlan`]. `task` is typed into a running agent or
/// passed at launch to a new one. It's an error if neither is possible. `harness`
/// only applies to agents that don't already have one.
pub fn execute(
    svc: Services<'_>,
    plan: AttachPlan,
    task: Option<&Prompt>,
    harness: &dyn Harness,
) -> Result<Launch> {
    let session = plan.session();
    match plan.0 {
        Plan::Attach {
            presence: Presence::Exited,
            ..
        } if task.is_some() => Err(Error::NotRunning(session)),
        Plan::Attach {
            cwd,
            presence: Presence::Exited,
            ..
        } => resurrect_in(svc, &session, cwd),
        Plan::Attach {
            cwd,
            presence: Presence::Live,
            ..
        } => join_in(svc, &session, task, cwd),
        // The session is live while git checks the files out again, so the
        // TUI lists it as an orphan until the next refresh after this.
        Plan::Recreate { worktree, repo } => {
            let base = default_base(svc, &repo)?;
            let clear = task.map(|_| check_typeable(svc, &session)).transpose()?;
            let new = NewWorktree::again(&worktree);
            let at = new.hosted().at();
            create_worktree(svc, &repo, &new, &base)?;
            let delivery = match clear.zip(task) {
                Some((clear, task)) => {
                    type_into(svc, &clear, Injection::Message(task))?;
                    Delivery::Injected
                }
                None => Delivery::None,
            };
            let cwd = Some(at.path().to_path_buf());
            Ok(launch_to(svc, &session, cwd, Word::Never, delivery))
        }
        Plan::Start(Start::New { worktree, repo }) => {
            Ok(start_new(svc, &worktree, &repo, task, None, harness)?)
        }
        Plan::Start(Start::Existing(at)) => start(svc, &at, harness, task.cloned()),
        Plan::FinishMove(landed) => {
            let at = landed.finish(svc)?;
            start_settled(svc, &at, harness, task.cloned())
        }
    }
}

fn launch_to(
    svc: Services<'_>,
    name: &SessionName,
    cwd: Option<PathBuf>,
    word: Word,
    delivery: Delivery,
) -> Launch {
    let spec = svc.attach(name);
    Launch {
        session: name.clone(),
        spec: match cwd {
            Some(cwd) => spec.cwd(cwd),
            None => spec,
        },
        delivery,
        word,
    }
}

pub fn attach(
    svc: Services<'_>,
    name: &AgentName,
    task: Option<&Prompt>,
    repo: Option<&RepoRoot>,
    harness: &dyn Harness,
) -> Result<Launch> {
    execute(svc, plan(svc, name, MadeIn::Here(repo))?, task, harness)
}

/// Start a session whose pane runs `agent exec`, which asks the agent's
/// harness to resume or launch. An agent that already has a record keeps
/// its harness. A `prompt` is passed at the next launch. Without one, an
/// unacknowledged pending prompt carries over.
pub fn start(
    svc: Services<'_>,
    at: &Startable,
    harness: &dyn Harness,
    prompt: Option<Prompt>,
) -> Result<Launch> {
    start_settled(svc, &settle(svc, at.clone())?, harness, prompt)
}

fn start_settled(
    svc: Services<'_>,
    at: &Settled,
    harness: &dyn Harness,
    prompt: Option<Prompt>,
) -> Result<Launch> {
    let installed = Installed::for_agent(svc, at.at(), harness)?;
    start_found(svc, at, installed, prompt)
}

fn start_found(
    svc: Services<'_>,
    at: &Settled,
    installed: Installed<'_>,
    prompt: Option<Prompt>,
) -> Result<Launch> {
    let Installed(harness) = installed;
    let recorded = Recorded::store(svc, at, harness, prompt)?;
    let delivery = recorded.delivery();
    let word = recorded.create()?;
    let at = at.at();
    let cwd = Some(at.cwd().to_path_buf());
    Ok(launch_to(svc, &at.name(), cwd, word, delivery))
}

/// What opening a repo's main checkout does when a session is already there
/// running a different harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepoSwitch {
    /// Join an existing live session whatever harness it runs, and resume an
    /// exited one with its recorded harness.
    Keep,
    /// When the existing session runs a different harness, stop it if live,
    /// replace its record with the requested harness, and carry over the
    /// previous harness's conversation context (or resume the new harness's
    /// latest conversation if there is none to carry over).
    Switch,
}

/// Estimate the size of the conversation that switching `at` to another
/// harness would transfer.
pub fn handoff_preview(
    svc: Services<'_>,
    at: &Startable,
) -> Option<crate::handoff::HandoffPreview> {
    let record = OwnRecord::read(svc, at).ok()?;
    let old_harness = record
        .get()
        .and_then(|record| svc.harnesses.get(record.harness()))?;
    let own = OwnConversation::of(svc.store, &at.name()).ok()?;
    let history = old_harness.conversation(at.cwd(), &own).ok().flatten()?;
    Some(crate::handoff::HandoffPreview {
        approx_tokens: history.approx_tokens(),
        turns: history.turns().len(),
        from_label: old_harness.label(),
        truncated: history.truncated(),
    })
}

/// Switch an existing repo main checkout, agent worktree, or no-repo folder to
/// `harness`. Refused when the target harness is missing, when the session is
/// the caller's own, or when the session was launched in another directory.
pub fn switch_harness(
    svc: Services<'_>,
    at: &Startable,
    harness: &dyn Harness,
    model: Option<&crate::names::ModelName>,
    mode: crate::handoff::SwitchMode,
) -> Result<Launch> {
    let settled = settle(svc, at.clone())?;
    let name = settled.at().name();
    let occupant: Occupant = match tenancy(svc, &settled.at().site())? {
        Tenancy::Theirs { at } => return Err(Error::Taken { name, path: at }),
        Tenancy::Ours(session) => session.into(),
        Tenancy::Unplaced(session) => session.into(),
        Tenancy::Vacant(vacancy) => vacancy.into(),
    };
    let before = OwnRecord::read(svc, settled.at())?;
    let same = before
        .get()
        .is_some_and(|record| record.harness() == harness.id());
    if same {
        return if occupant.presence() == Some(Presence::Live) {
            join_in(svc, &name, None, Some(settled.at().cwd().to_path_buf()))
        } else {
            start_settled(svc, &settled, harness, None)
        };
    }
    switch_harness_in_place(
        svc,
        &settled,
        &before,
        occupant.session(),
        harness,
        model,
        mode,
    )
}

/// Attach to the session for `repo`'s main checkout, starting it if there
/// isn't one (named after the repo, running `harness`). Either way the
/// repo joins the list, so it stays shown once the session is gone.
/// Refused when the session of that name was launched in another directory.
pub fn open_repo(svc: Services<'_>, repo: &RepoRoot, harness: &dyn Harness) -> Result<Launch> {
    open_repo_with(svc, repo, harness, RepoSwitch::Keep)
}

/// Like [`open_repo`], optionally switching an existing session on the repo's
/// main checkout to `harness` when it runs a different one.
pub fn open_repo_with(
    svc: Services<'_>,
    repo: &RepoRoot,
    harness: &dyn Harness,
    switch: RepoSwitch,
) -> Result<Launch> {
    let hosted = listable(svc, repo)?;
    // Before the session is looked at, since the one of the name can be what
    // is left of the move.
    let at = settle(svc, Startable::main(hosted.clone()))?;
    let name = hosted.host().session().clone();
    let occupant: Occupant = match tenancy(svc, &Site::Main(hosted))? {
        Tenancy::Theirs { at } => return Err(Error::Taken { name, path: at }),
        Tenancy::Ours(session) => session.into(),
        Tenancy::Unplaced(session) => session.into(),
        Tenancy::Vacant(vacancy) => vacancy.into(),
    };
    let launch = match (occupant.presence(), switch) {
        (Some(Presence::Live), RepoSwitch::Keep) => {
            join_in(svc, &name, None, Some(repo.path().to_path_buf()))?
        }
        (Some(Presence::Exited) | None, RepoSwitch::Keep) => {
            start_settled(svc, &at, harness, None)?
        }
        (presence, RepoSwitch::Switch) => {
            let before = OwnRecord::read(svc, at.at())?;
            let same = before
                .get()
                .is_some_and(|record| record.harness() == harness.id());
            if same {
                if presence == Some(Presence::Live) {
                    join_in(svc, &name, None, Some(repo.path().to_path_buf()))?
                } else {
                    start_settled(svc, &at, harness, None)?
                }
            } else {
                switch_harness_in_place(
                    svc,
                    &at,
                    &before,
                    occupant.session(),
                    harness,
                    None,
                    crate::handoff::SwitchMode::Transfer,
                )?
            }
        }
    };
    svc.store.list_repo(repo)?;
    Ok(launch)
}

fn switch_harness_in_place(
    svc: Services<'_>,
    at: &Settled,
    before: &OwnRecord,
    session: Option<SessionInfo>,
    harness: &dyn Harness,
    model: Option<&crate::names::ModelName>,
    mode: crate::handoff::SwitchMode,
) -> Result<Launch> {
    let name = at.at().name();
    let installed = Installed::find(harness)?;
    if let Some(session) = session {
        match ToStop::of(&session, svc.own) {
            ToStop::Kill(running) => {
                svc.host.kill(&running)?;
                if !Patience::SETTLE.wait(|| Ok(!is_live(svc, &name)?))? {
                    return Err(Error::Lingers(name));
                }
            }
            ToStop::Caller => return Err(Error::OwnSession(name)),
            ToStop::Nothing => {
                if is_live(svc, &name)? {
                    return Err(Error::Lingers(name));
                }
            }
        }
    } else if is_live(svc, &name)? {
        return Err(Error::Lingers(name));
    }
    let has_repo = at.at().has_repo();
    let preserved_task = before.get().and_then(AgentRecord::task).cloned();
    let mut handoff_prompt = None;
    if let Some(old_harness) = before
        .get()
        .and_then(|record| svc.harnesses.get(record.harness()))
    {
        let own = OwnConversation::of(svc.store, &name)?;
        restart::clear(
            &name,
            old_harness.label(),
            || Ok(old_harness.survivor(Some(at.at().cwd()), &own)?),
            Patience::SETTLE,
        )?;
        if mode == crate::handoff::SwitchMode::Transfer {
            match old_harness.conversation(at.at().cwd(), &own) {
                Ok(Some(history)) => {
                    let saved_to = save_handoff(svc, &name, old_harness.label(), &history);
                    handoff_prompt = crate::handoff::prompt(
                        old_harness.label(),
                        &history,
                        saved_to.as_deref(),
                        has_repo,
                    );
                }
                Ok(None) => {}
                Err(e) => {
                    svc.store.note(&format!(
                        "{name}: couldn't read {} conversation for handoff: {e}",
                        old_harness.label()
                    ));
                }
            }
        }
    }
    let fresh = match handoff_prompt {
        Some(prompt) => AgentRecord::new(harness.id().clone(), Some(prompt)),
        None => AgentRecord::new(harness.id().clone(), None).resume_latest(),
    }
    .with_task(preserved_task)
    .with_model(model.cloned());
    recorded::replace(svc, at.at(), before, fresh)?;
    start_found(svc, at, installed, None)
}

fn save_handoff(
    svc: Services<'_>,
    name: &SessionName,
    from_label: &str,
    history: &crate::ports::ConversationHistory,
) -> Option<PathBuf> {
    let scratch = svc
        .store
        .scratch(name)
        .inspect_err(|e| {
            svc.store
                .note(&format!("{name}: no scratch directory for handoff: {e}"));
        })
        .ok()?;
    let path = scratch.join("handoff.md");
    let content = crate::handoff::markdown(from_label, history);
    if let Err(e) = std::fs::write(&path, content) {
        svc.store
            .note(&format!("{name}: couldn't write handoff transcript: {e}"));
        return None;
    }
    Some(path)
}

/// Attach to the agent whose worktree is `worktree`, starting its session
/// if it exited or never began. Nothing is created: a worktree without a
/// checkout is reported, not replaced. Refused when the session of its name
/// was launched in an own folder.
pub fn attach_here(
    svc: Services<'_>,
    worktree: &AgentWorktree,
    harness: &dyn Harness,
) -> Result<Launch> {
    match worktree.state() {
        WorktreeState::Ready => {}
        WorktreeState::Initialising => return Err(Error::Creating(worktree.name().clone())),
        WorktreeState::Unlinked(_) | WorktreeState::Gone => {
            return Err(Error::WorktreeGone {
                name: worktree.name().session(),
                path: worktree.path().to_path_buf(),
            });
        }
    }
    let plan = plan_checkout(svc, worktree.name(), Some(worktree.clone()), None)?;
    execute(svc, plan, None, harness)
}

/// Gives `run` the harness command for a session's pane, to replace this
/// process with, and ends the record when it comes back with why it couldn't.
/// A pending prompt is passed until the agent shows activity after it was
/// recorded, then dropped, so a crash before the agent saw it retries and a
/// resurrection doesn't replay it.
pub fn exec<T, E: From<Error>>(
    svc: Services<'_>,
    name: &SessionName,
    workdir: &Path,
    run: impl FnOnce(LaunchSpec) -> Result<T, E>,
) -> Result<T, E> {
    let name = moving::unmoved(svc, name)?;
    let mark = mark_launch(svc, name.name()).ok();
    let ran = launch_spec(svc, &name, workdir)
        .map_err(E::from)
        .and_then(run);
    match mark {
        Some(mark) => mark.settle(ran),
        None => ran,
    }
}

/// Drops the pending prompt of `record` once its agent has seen it. If
/// activity can't be read, the prompt is kept: resending beats losing it.
fn drop_seen(
    record: &mut AgentRecord,
    harness: &dyn Harness,
    workdir: &Path,
    own: &OwnConversation,
) {
    let seen = record
        .pending()
        .and_then(|p| harness.acknowledged(workdir, own, p).ok().flatten());
    if let Some(seen) = seen {
        record.acknowledge(seen);
    }
}

fn launch_spec(
    svc: Services<'_>,
    name: &moving::Unmoved<'_>,
    workdir: &Path,
) -> Result<LaunchSpec> {
    let name = name.name();
    let read = OwnRecord::of(svc, name, workdir, Some(workdir))?;
    let read = read.get().ok_or_else(|| Error::NoRecord(name.clone()))?;
    let mut record = read.clone().at_home(workdir);
    let Installed(harness) = Installed::find(svc.harness(record.harness())?)?;
    let own = OwnConversation::of(svc.store, name)?;
    drop_seen(&mut record, harness, workdir, &own);
    let bootstrap = record.pending().map(|p| &p.prompt);
    // A scratch directory that can't be made leaves the system's temporary
    // directory in place rather than stopping the agent.
    let scratch = svc
        .store
        .scratch(name)
        .inspect_err(|e| {
            svc.store
                .note(&format!("{name}: no scratch directory: {e}"));
        })
        .ok();
    let launching = harness.launch(&LaunchCtx {
        session: name,
        workdir,
        conversation: &own,
        bootstrap,
        report: svc.exe,
        scratch: scratch.as_deref(),
        model: read.model(),
    })?;
    let run = match read.launches() {
        Launches::Never | Launches::ResumeLatest => Run::First {
            current: None,
            earlier: BTreeMap::new(),
        },
        Launches::Continuing { current, earlier } => Run::First {
            current: Some(current.clone()),
            earlier: earlier.clone(),
        },
        Launches::Unrecorded | Launches::Into(_) => Run::Again,
    };
    let spec = launching
        .recorded(svc.store, name, run, read.clone(), record)?
        .ok_or_else(|| Error::NoRecord(name.clone()))?;
    let spec = match scratch {
        Some(scratch) => spec.env("TMPDIR", scratch),
        None => spec,
    };
    for note in spec.notes() {
        svc.store.note(note);
    }
    Ok(spec)
}

/// Ensure an agent worktree exists for `target`. Returns its name. With
/// no `name`, a pull request's agent is named after its number and branch.
/// A pull request from the repo itself is its branch, so the agent can push
/// to it. One from a fork is its head under `pr/N`.
fn checkout(
    svc: Services<'_>,
    repo: &RepoRoot,
    target: &Checkout,
    name: Option<AgentName>,
    harness: &dyn Harness,
) -> Result<AgentName> {
    let (fetch, name) = match target {
        Checkout::Branch(branch) => (Fetch::Branch(branch.clone()), name),
        Checkout::PullRequest(pr) => {
            let head = svc.forge.pull_request_head(pr)?;
            let name = name.or_else(|| {
                crate::naming::for_pull_request(pr.number, &head.branch, svc.host.name_limit())
            });
            (head.fetch(pr.number), name)
        }
    };
    checkout_from(svc, repo, &fetch, name, harness)
}

/// The agent for `fetch`'s branch in `repo`: the worktree already on it,
/// or a new one named `name` (else after the branch). A branch is taken
/// from the local branch, else origin's, fetched if unknown. A pull
/// request head is always fetched, since origin's copy may be stale or
/// another branch's altogether, and reset onto its `pr/N` branch.
fn checkout_from(
    svc: Services<'_>,
    repo: &RepoRoot,
    fetch: &Fetch,
    name: Option<AgentName>,
    harness: &dyn Harness,
) -> Result<AgentName> {
    let branch = fetch.branch();
    let worktrees = svc.vcs.worktrees(repo)?;
    if worktrees.main.head.branch() == Some(&branch) {
        return Err(Error::CheckedOutElsewhere {
            branch,
            path: worktrees.main.path,
        });
    }
    if let Some(wt) = worktrees
        .linked
        .iter()
        .find(|wt| wt.head.branch() == Some(&branch))
    {
        return match svc.layout.worktree_at(&wt.path) {
            Some(aw) => Ok(aw.name().clone()),
            None => Err(Error::CheckedOutElsewhere {
                branch,
                path: wt.path.clone(),
            }),
        };
    }
    let name = match name {
        Some(name) => name,
        None => AgentName::from_branch(&branch, svc.host.name_limit())?,
    };
    let at = svc.layout.worktree(repo, name.clone());
    if let Some(existing) = find_worktree(svc, &name)? {
        let checkout = model::Checkout::Agent(existing.clone());
        // Only this repo's own path can be the branch's worktree: another
        // repo's branches are its own. The scan above misses this path
        // only when git can't read it.
        if existing.path() != at.path() {
            return Err(Error::NameTaken {
                name,
                on: svc
                    .vcs
                    .head(&checkout)
                    .ok()
                    .and_then(|h| h.branch().cloned()),
            });
        }
        let Ok(head) = svc.vcs.head(&checkout) else {
            return Err(Error::Occupied(existing.path().to_path_buf()));
        };
        if head.branch() == Some(&branch) {
            return Ok(name);
        }
        return Err(Error::NameTaken {
            name,
            on: head.branch().cloned(),
        });
    }
    let hosted = HostedWorktree::admit(svc.host.name_limit(), at)?;
    let settled = settle(svc, hosted.clone().into())?;
    let new = NewWorktree::find(svc, &hosted)?;
    checkout_session(svc, hosted.host().session())?;
    Installed::for_agent(svc, settled.at(), harness)?;
    let start = match fetch {
        Fetch::PullRequest(_) => {
            svc.vcs.fetch(repo, fetch)?;
            match svc.vcs.remote_branch(repo, &branch)? {
                Some(remote) => WorktreeStart::AtRemote(remote),
                None => return Err(Error::BranchNotFound(branch)),
            }
        }
        Fetch::Branch(_) => {
            if let Some(local) = svc.vcs.local_branch(repo, &branch)? {
                WorktreeStart::Branch(local)
            } else {
                let mut remote = svc.vcs.remote_branch(repo, &branch)?;
                if remote.is_none() {
                    svc.vcs.fetch(repo, fetch)?;
                    remote = svc.vcs.remote_branch(repo, &branch)?;
                }
                match remote {
                    Some(remote) => WorktreeStart::TrackRemote(remote),
                    None => return Err(Error::BranchNotFound(branch)),
                }
            }
        }
    };
    create_worktree(svc, repo, &new, &start)?;
    if listable(svc, repo).is_ok() {
        svc.store.list_repo(repo)?;
    }
    Ok(name)
}

/// Checks `target` out as the agent `name` in `repo` and attaches to it with
/// no prompt.
pub fn checkout_launch(
    svc: Services<'_>,
    repo: &RepoRoot,
    target: &Checkout,
    name: Option<AgentName>,
    harness: &dyn Harness,
) -> Result<Launch> {
    let name = checkout(svc, repo, target, name, harness)?;
    let plan = plan_checkout(svc, &name, find_worktree(svc, &name)?, Some(repo))?;
    execute(svc, plan, None, harness)
}

/// A plan for a session other than the caller's own, the only kind that can
/// be approved. `O` is what is known of the caller's own session.
#[derive(Debug)]
pub enum Planned<E, O> {
    Elsewhere(E),
    Own(Own<O>),
}

impl<E, O> Planned<E, O> {
    /// The plan, or [`Error::OwnSession`] when it targets the caller's own session.
    pub fn elsewhere(self) -> Result<E> {
        match self {
            Self::Elsewhere(plan) => Ok(plan),
            Self::Own(own) => Err(Error::OwnSession(own.name)),
        }
    }
}

/// A plan for the session the caller runs in. It has no approval because
/// stopping the session would kill the work halfway.
#[derive(Debug)]
pub struct Own<P> {
    name: SessionName,
    plan: P,
}

impl<P> Own<P> {
    fn new(name: SessionName, plan: P) -> Self {
        Self { name, plan }
    }

    pub fn name(&self) -> SessionName {
        self.name.clone()
    }

    pub fn plan(&self) -> &P {
        &self.plan
    }

    pub fn into_plan(self) -> P {
        self.plan
    }
}

/// Delete everything in the trash, and any `removed` worktree directories
/// that came back without a `.git` (editor tooling rooted in a removed
/// worktree recreates cache dirs for a few seconds).
pub fn sweep(layout: &Layout, removed: &[AgentWorktree]) -> io::Result<()> {
    match std::fs::read_dir(layout.trash()) {
        Ok(entries) => {
            for entry in entries {
                std::fs::remove_dir_all(entry?.path())?;
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    for worktree in removed {
        let path = worktree.path();
        if path.exists() && !path.join(".git").exists() {
            std::fs::remove_dir_all(path)?;
        }
    }
    Ok(())
}

/// Run [`sweep`] in a detached `agent sweep` process, which outlives the
/// caller and waits out editor tooling first.
pub fn spawn_sweep(svc: Services<'_>, removed: &[AgentWorktree]) -> Result<()> {
    Command::new(svc.exe)
        .arg("sweep")
        .args(removed.iter().map(AgentWorktree::path))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(io_error("starting the background sweep"))?;
    Ok(())
}

mod background;
pub use background::{BackgroundFate, Kill, kill};
mod continuing;
mod launch;
pub use launch::{Delivery, Launch, Reached, StartFailed};
mod moving;
pub(crate) use moving::Landed;
pub use moving::{
    DestinationError, Does, GoesOn, HandOver, MoveError, MovePlan, Moved, OwnMove, movable,
    move_to_repo, plan_move, typed_destination, usual_parent,
};
use moving::{Settled, settle};
mod no_repo;
pub use no_repo::{make_no_repo, start_no_repo};
mod recorded;
use recorded::Recorded;
mod removal;
pub use removal::{
    Approved, BranchLoss, Consent, Deletes, Doom, DoomedBranch, Hazard, Hazardous, OwnRemoval,
    RecordOnly, RemovalPlan, Removed, ToRemove, counted_losses, merged, plan_removal, remove,
    to_remove,
};

mod restart;
pub use restart::{
    Approvals, Asked, End, Fleet, Interrupts, OnExited, OwnRestart, Patience, Restart,
    RestartApproval, RestartPlan, Restarted, StopPolicy, Stops, WouldStop, plan_restart,
    plan_restarts, restart, restart_within,
};

mod stop;
mod taken;
use taken::{NewWorktree, StillRunning};

#[cfg(test)]
mod tests;
