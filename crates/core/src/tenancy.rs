//! Which checkout a session belongs to. Session names are global, so two
//! checkouts can want the same one, and the directory a session was launched
//! in says whose it is.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use crate::conversation::OwnConversation;
use crate::discover::{self, Warning};
use crate::model::{
    AgentFolder, Folder, HostedRepo, ListedSession, Presence, Running, ToStop, Unclaimed, Whose,
};
use crate::names::{NameLimit, SessionName};
use crate::ops;
use crate::paths::{AgentWorktree, Layout, RepoRoot, WorktreeState, resolved};
use crate::ports::{
    AgentRecord, HostError, Replaced, Reserved, SessionHost, SessionInfo, SessionStatus, Store,
};
use crate::process::parallel_map;

mod claimed;
mod inside;
mod launcher;
pub use claimed::TakenBy;
pub(crate) use claimed::{ClaimedName, ClaimedWorktree};
pub use inside::Stranger;
pub(crate) use inside::{Inside, Left, Vacated};
use launcher::Launcher;

/// What is at the directory a session was launched in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Now {
    Standing,
    /// Gone from where agent worktrees live, or left there with no checkout in
    /// it. A main checkout never lived there, so none can have moved from it.
    RemovedWorktree,
    /// Gone from anywhere else, as when a repo is moved or renamed.
    Gone,
}

impl Now {
    /// A directory that can't be read, as when permission is denied, is
    /// taken to stand, so its session isn't given to another checkout.
    fn look(name: &SessionName, launched: &Path, real: &Path, layout: &Layout) -> Self {
        let stands = match std::fs::metadata(launched) {
            Ok(found) => found.is_dir(),
            Err(error) => !matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ),
        };
        let emptied = || {
            own_worktree(name, launched, real, layout)
                .is_some_and(|own| own.state() == WorktreeState::Gone)
        };
        if stands && !emptied() {
            Self::Standing
        } else if [launched, real]
            .iter()
            .any(|path| layout.enclosing(path).is_some())
        {
            Self::RemovedWorktree
        } else {
            Self::Gone
        }
    }
}

/// The agent worktree called `name` that a session of that name was launched
/// in, going by the path alone.
fn own_worktree(
    name: &SessionName,
    launched: &Path,
    real: &Path,
    layout: &Layout,
) -> Option<AgentWorktree> {
    let mut at = [launched, real].into_iter();
    at.find_map(|path| layout.worktree_at(path))
        .filter(|own| own.name().session() == *name)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LaunchDir {
    /// The host doesn't know.
    Unknown,
    Known {
        launched: PathBuf,
        /// `launched` with links followed, and as the disk spells it.
        real: PathBuf,
        now: Now,
    },
}

impl LaunchDir {
    fn look(name: &SessionName, launched: PathBuf, layout: &Layout) -> Self {
        let real = resolved(&launched);
        Self::Known {
            now: Now::look(name, &launched, &real, layout),
            launched,
            real,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SeenSession {
    info: SessionInfo,
    dir: LaunchDir,
}

impl SeenSession {
    /// Reads the disk.
    fn look(session: SessionInfo, layout: &Layout) -> Self {
        let name = session.name.clone();
        Self::placed(session, |cwd| LaunchDir::look(&name, cwd, layout))
    }

    fn placed(session: SessionInfo, place: impl FnOnce(PathBuf) -> LaunchDir) -> Self {
        Self {
            dir: session
                .cwd()
                .map_or(LaunchDir::Unknown, |cwd| place(cwd.to_path_buf())),
            info: session,
        }
    }
}

/// The sessions the host listed, with what was at their directories then and
/// who launched each. It can't be searched for a checkout's session by name,
/// only asked for the [`Tenancy`] of a site.
#[derive(Debug)]
#[cfg_attr(any(test, feature = "testing"), derive(Default))]
pub struct SessionListing(Vec<(SeenSession, Launcher)>);

impl SessionListing {
    /// Reads the disk, so never on the UI thread. The records are listed after
    /// the sessions, since each is stored before its session is made.
    pub(crate) fn look(
        host: &dyn SessionHost,
        store: &dyn Store,
        layout: &Layout,
    ) -> Result<Self, ops::Error> {
        let sessions = host.sessions()?;
        let recorded = store.recorded()?.into_iter().collect();
        Ok(Self(parallel_map(&sessions, |session| {
            let launcher = Launcher::of(&session.name, &recorded);
            (SeenSession::look(session.clone(), layout), launcher)
        })))
    }

    /// Made-up sessions whose directories have no links in them. This app
    /// launched those that are `recorded`.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn made_up(
        sessions: impl IntoIterator<Item = (SessionInfo, Now)>,
        recorded: &[SessionName],
    ) -> Self {
        let recorded = recorded.iter().cloned().collect();
        let place = |(session, now): (SessionInfo, Now)| {
            let launcher = Launcher::of(&session.name, &recorded);
            let seen = SeenSession::placed(session, |launched| LaunchDir::Known {
                real: launched.clone(),
                launched,
                now,
            });
            (seen, launcher)
        };
        Self(sessions.into_iter().map(place).collect())
    }

    pub(crate) fn tenancy(&self, site: &Site) -> Tenancy {
        let name = site.name();
        let mut sessions = self.0.iter().map(|(session, _)| session);
        Tenancy::of(sessions.find(|session| session.info.name == name), site)
    }

    pub(crate) fn infos(&self) -> impl Iterator<Item = &SessionInfo> {
        self.0.iter().map(|(session, _)| &session.info)
    }

    /// The real paths of the directories sessions were launched in.
    pub(crate) fn dirs(&self) -> impl Iterator<Item = &Path> {
        self.0.iter().filter_map(|(session, _)| match &session.dir {
            LaunchDir::Unknown => None,
            LaunchDir::Known { real, .. } => Some(real.as_path()),
        })
    }

    /// The sessions whose name isn't `claimed` by a checkout.
    pub(crate) fn strays(
        &self,
        claimed: impl Fn(&SessionName) -> bool,
    ) -> impl Iterator<Item = Stray<'_>> {
        self.0
            .iter()
            .filter(move |(session, _)| !claimed(&session.info.name))
            .map(|(session, launcher)| Stray(session, *launcher))
    }
}

/// A session that is no checkout's own. Its presence is only given out as
/// an entry that says so.
#[derive(Debug)]
pub(crate) struct Stray<'a>(&'a SeenSession, Launcher);

impl Stray<'_> {
    pub(crate) fn name(&self) -> &SessionName {
        &self.0.info.name
    }

    pub(crate) fn is_within(&self, path: &Path) -> bool {
        match &self.0.dir {
            LaunchDir::Unknown => false,
            LaunchDir::Known { launched, real, .. } => {
                launched.starts_with(path) || real.starts_with(path)
            }
        }
    }

    /// Whether it is the session of `site`.
    fn is_ours(&self, site: &Site) -> bool {
        match Tenancy::of(Some(self.0), site) {
            Tenancy::Ours(_) => true,
            Tenancy::Vacant(_) | Tenancy::Theirs { .. } | Tenancy::Unplaced(_) => false,
        }
    }

    fn picked(&self) -> Picked {
        Picked(self.0.info.clone())
    }

    fn whose(&self, layout: &Layout, limit: NameLimit) -> Whose {
        let own = match &self.0.dir {
            LaunchDir::Unknown => None,
            LaunchDir::Known { launched, real, .. } => {
                own_worktree(self.name(), launched, real, layout)
            }
        };
        self.1.whose(self.name(), own, limit)
    }

    pub(crate) fn unclaimed(&self, layout: &Layout, limit: NameLimit) -> Unclaimed {
        let folder = match &self.0.dir {
            LaunchDir::Unknown => Folder::Unknown,
            LaunchDir::Known { launched, now, .. } => {
                let folder = AgentFolder::new(launched.clone());
                match now {
                    Now::Standing => Folder::There(folder),
                    Now::RemovedWorktree | Now::Gone => Folder::Gone(folder),
                }
            }
        };
        let whose = self.whose(layout, limit);
        Unclaimed::new(self.0.info.clone(), folder, whose)
    }
}

/// A checkout that can have a session of its own, launched at its path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Site {
    Main(HostedRepo),
    Agent(AgentWorktree),
}

impl Site {
    /// `None` when the repo's name can't be a session's.
    fn main(svc: ops::Services<'_>, root: &RepoRoot) -> Option<Self> {
        let repo = HostedRepo::admit(svc.host.name_limit(), root.clone());
        repo.ok().map(Self::Main)
    }

    pub(crate) fn name(&self) -> SessionName {
        match self {
            Self::Main(repo) => repo.host().session().clone(),
            Self::Agent(worktree) => worktree.name().session(),
        }
    }

    pub(crate) fn path(&self) -> &Path {
        match self {
            Self::Main(repo) => repo.root().path(),
            Self::Agent(worktree) => worktree.path(),
        }
    }
}

/// Proof that no session had a site's name.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Vacancy(());

/// A session launched at its site's path, by either spelling of it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct OurSession(SeenSession);

/// A session of a site's name that may be the site's.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct UnplacedSession(SeenSession);

/// What the session of a site's name is to that site. Matches on it list
/// every variant, so each caller says what it does with an unplaced one.
/// Only a [`SessionListing`] makes one that holds a session.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Tenancy {
    Vacant(Vacancy),
    Ours(OurSession),
    /// Launched `at` another directory, which is still there or was an
    /// agent's worktree.
    Theirs {
        at: PathBuf,
    },
    /// Launched somewhere the host doesn't know, or that is gone, as when
    /// the repo was moved or renamed.
    Unplaced(UnplacedSession),
}

impl Tenancy {
    /// Reads the disk, but only for the session of the site's name.
    pub(crate) fn look(
        host: &dyn SessionHost,
        layout: &Layout,
        site: &Site,
    ) -> Result<Self, HostError> {
        let name = site.name();
        let sessions = host.sessions()?;
        let session = sessions.into_iter().find(|session| session.name == name);
        let session = session.map(|session| SeenSession::look(session, layout));
        Ok(Self::of(session.as_ref(), site))
    }

    fn of(session: Option<&SeenSession>, site: &Site) -> Self {
        let Some(session) = session.filter(|session| session.info.name == site.name()) else {
            return Self::Vacant(Vacancy(()));
        };
        match &session.dir {
            LaunchDir::Known { launched, real, .. }
                if launched == site.path() || real == site.path() =>
            {
                Self::Ours(OurSession(session.clone()))
            }
            LaunchDir::Known {
                launched,
                now: Now::Standing | Now::RemovedWorktree,
                ..
            } => Self::Theirs {
                at: launched.clone(),
            },
            LaunchDir::Known { now: Now::Gone, .. } | LaunchDir::Unknown => {
                Self::Unplaced(UnplacedSession(session.clone()))
            }
        }
    }
}

/// The session a checkout is shown and opened with, or that it has none.
/// Made only from what a [`Tenancy`] holds, and never from one that is
/// another directory's.
#[derive(Debug)]
pub(crate) struct Occupant(Option<SeenSession>);

impl Occupant {
    pub(crate) fn presence(&self) -> Option<Presence> {
        let session = self.0.as_ref();
        session.map(|session| session.info.status.presence())
    }

    pub(crate) fn session(&self) -> Option<SessionInfo> {
        self.0.as_ref().map(|session| session.info.clone())
    }
}

impl From<Vacancy> for Occupant {
    fn from(Vacancy(()): Vacancy) -> Self {
        Self(None)
    }
}

impl From<OurSession> for Occupant {
    fn from(OurSession(session): OurSession) -> Self {
        Self(Some(session))
    }
}

impl From<UnplacedSession> for Occupant {
    fn from(UnplacedSession(session): UnplacedSession) -> Self {
        Self(Some(session))
    }
}

/// Proof that a session can be deleted: the user picked it, or it goes with
/// the worktree it belongs to. It is only as good as the look it was made
/// from, so it can't be cloned or kept in a plan, and it is of that one start.
#[derive(Debug)]
pub struct DeletableSession(ListedSession);

impl DeletableSession {
    /// What a host compares with the session it finds.
    pub fn listed(&self) -> &ListedSession {
        &self.0
    }

    /// For tests of a host outside this crate.
    #[cfg(any(test, feature = "testing"))]
    pub fn for_testing(session: ListedSession) -> Self {
        Self(session)
    }
}

/// Proof that the record and activity kept under a session's name can be
/// deleted, as long as the record is still the one that was read.
#[derive(Debug)]
pub struct Deletable {
    name: SessionName,
    record: Option<Box<AgentRecord>>,
}

impl Deletable {
    pub fn name(&self) -> &SessionName {
        &self.name
    }

    pub fn record(&self) -> Option<&AgentRecord> {
        self.record.as_deref()
    }

    /// For tests of a store outside this crate.
    #[cfg(any(test, feature = "testing"))]
    pub fn for_testing(name: SessionName, record: Option<AgentRecord>) -> Self {
        let record = record.map(Box::new);
        Self { name, record }
    }
}

/// The session the user was shown under a name, or that it had none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ShownSession(Option<SessionInfo>);

impl ShownSession {
    /// Whether `now` was shown, is from the same start and isn't running if
    /// it had exited. One that is gone since is no change.
    pub(crate) fn covers(&self, now: &Self) -> bool {
        match (&self.0, &now.0) {
            (_, None) => true,
            (None, Some(_)) => false,
            (Some(shown), Some(now)) => is_still(shown, now),
        }
    }

    /// The same session once it was killed, so that finding it running again
    /// is a change.
    pub(crate) fn killed(self) -> Self {
        Self(self.0.map(killed))
    }
}

impl From<Option<SessionInfo>> for ShownSession {
    fn from(session: Option<SessionInfo>) -> Self {
        Self(session)
    }
}

/// A host too old to give each start an identity can have started `shown`
/// again, so one that had exited and is running is another.
fn is_still(shown: &SessionInfo, now: &SessionInfo) -> bool {
    let ran_again = match (shown.status.presence(), now.status.presence()) {
        (Presence::Exited, Presence::Live) => true,
        (Presence::Live, _) | (Presence::Exited, Presence::Exited) => false,
    };
    ListedSession::from(shown) == ListedSession::from(now) && !ran_again
}

fn killed(session: SessionInfo) -> SessionInfo {
    let cwd = session.cwd().map(Path::to_path_buf);
    SessionInfo {
        status: SessionStatus::Exited { cwd },
        ..session
    }
}

/// A session to delete, whichever checkout it is in, as the host listed it
/// then: one the user picked, or a quick agent [`Inside`] a worktree that is
/// removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Picked(SessionInfo);

/// What a second look at a [`Picked`] session found.
#[derive(Debug)]
pub(crate) enum Relook {
    Same(Picked),
    /// It is gone, another start has its name, or it had exited and is
    /// running.
    Changed,
    /// The caller runs in it.
    Caller,
}

impl Picked {
    /// `None` when the session that was `listed` is gone, even if another has
    /// its name.
    pub(crate) fn find<'a>(
        sessions: impl IntoIterator<Item = &'a SessionInfo>,
        listed: &ListedSession,
    ) -> Option<Self> {
        let mut sessions = sessions.into_iter();
        sessions
            .find(|session| ListedSession::from(*session) == *listed)
            .map(|session| Self(session.clone()))
    }

    pub(crate) fn listed(&self) -> ListedSession {
        (&self.0).into()
    }

    pub(crate) fn name(&self) -> &SessionName {
        &self.0.name
    }

    pub(crate) fn presence(&self) -> Presence {
        self.0.status.presence()
    }

    pub(crate) fn to_stop(&self, own: Option<&SessionName>) -> ToStop {
        ToStop::of(&self.0, own)
    }

    /// As [`ShownSession::killed`].
    pub(crate) fn killed(self) -> Self {
        Self(killed(self.0))
    }

    /// What goes with it, `None` while it is running or when its scratch
    /// directory isn't as the user was `shown`.
    pub(crate) fn stopped(
        self,
        svc: ops::Services<'_>,
        census: &Census,
        shown: &ScratchFate,
    ) -> Result<Option<Stopped>, ops::Error> {
        let name = self.name().clone();
        let record = svc.store.record(&name)?.map(Box::new);
        let (kept, scratch) = self.kept(svc, census)?;
        Ok(match self.presence() {
            Presence::Exited if scratch == *shown => Some(Stopped {
                kept: match (kept, scratch) {
                    (Kept::Own, ScratchFate::Goes) => Some(KeptUnder::all(name, record)),
                    (
                        Kept::Own,
                        ScratchFate::Missing | ScratchFate::MayBeInUse | ScratchFate::Stays(_),
                    ) => Some(KeptUnder::but_scratch(name, record)),
                    (Kept::Shared(_), _) => None,
                },
                session: Some(DeletableSession(self.listed())),
            }),
            Presence::Exited | Presence::Live => None,
        })
    }

    pub(crate) fn conversant(&self) -> Conversant {
        Conversant::in_session(&self.0)
    }

    /// What removing it does to the scratch directory of its name.
    pub(crate) fn scratch(
        &self,
        svc: ops::Services<'_>,
        census: &Census,
    ) -> Result<ScratchFate, ops::Error> {
        self.kept(svc, census).map(|(_, scratch)| scratch)
    }

    fn kept(
        &self,
        svc: ops::Services<'_>,
        census: &Census,
    ) -> Result<(Kept, ScratchFate), ops::Error> {
        let name = self.name();
        let seen = SeenSession::look(self.0.clone(), svc.layout);
        let kept = Kept::of(svc, census, name, |site, named| match site {
            Site::Main(_) => match Tenancy::of(Some(&seen), site) {
                Tenancy::Ours(_) => true,
                Tenancy::Unplaced(_) => named == 1,
                Tenancy::Vacant(_) | Tenancy::Theirs { .. } => false,
            },
            Site::Agent(_) => false,
        });
        let scratch = match &kept {
            Kept::Own => OwnScratch::look(svc, name)?.into(),
            Kept::Shared(keeper) => match svc.store.existing_scratch(name)? {
                Some(_) => ScratchFate::Stays(keeper.clone()),
                None => ScratchFate::Missing,
            },
        };
        Ok((kept, scratch))
    }

    /// Whether `now` is the same start and isn't running if it had exited.
    pub(crate) fn covers(&self, now: &Self) -> bool {
        is_still(&self.0, &now.0)
    }

    pub(crate) fn look_again(&self, census: &Census, own: Option<&SessionName>) -> Relook {
        let Some(now) = Self::find(census.sessions.infos(), &self.listed()) else {
            return Relook::Changed;
        };
        if let ToStop::Caller(_) = now.to_stop(own) {
            return Relook::Caller;
        }
        if self.covers(&now) {
            Relook::Same(now)
        } else {
            Relook::Changed
        }
    }
}

/// The name of an agent being removed when its scratch directory can go too:
/// no other checkout is called that, and its session isn't running.
#[derive(Debug)]
pub struct OwnName(SessionName);

impl OwnName {
    pub fn name(&self) -> &SessionName {
        &self.0
    }

    /// For tests of a store outside this crate.
    #[cfg(any(test, feature = "testing"))]
    pub fn for_testing(name: SessionName) -> Self {
        Self(name)
    }
}

/// An agent being stopped, when the conversation kept under its name is its
/// own and not that of another agent called the same. Its background session
/// is only looked for through this.
#[derive(Debug)]
pub(crate) struct Conversant {
    name: SessionName,
    workdir: Option<PathBuf>,
}

impl Conversant {
    /// The last launch under a name made its session, and its conversation.
    fn in_session(session: &SessionInfo) -> Self {
        Self {
            name: session.name.clone(),
            workdir: session.cwd().map(Path::to_path_buf),
        }
    }

    /// `None` when the session is gone, or another has its name.
    pub(crate) fn running(
        host: &dyn SessionHost,
        session: &Running,
    ) -> Result<Option<Self>, HostError> {
        let picked = Picked::find(&host.sessions()?, session.listed());
        Ok(picked.map(|picked| picked.conversant()))
    }

    pub(crate) fn name(&self) -> &SessionName {
        &self.name
    }

    /// `None` when the host doesn't know.
    pub(crate) fn workdir(&self) -> Option<&Path> {
        self.workdir.as_deref()
    }
}

/// Why what is kept under a name outlives a session or worktree of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Keeper {
    /// The checkout at this path has the name too, and starts with what is
    /// kept under it.
    Namesake(PathBuf),
    /// A repo couldn't be read, and it may have the name.
    Unread(String),
}

impl fmt::Display for Keeper {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Any scratch directory stays")?;
        match self {
            Self::Namesake(at) => {
                write!(f, " for the agent of the same name in {}", at.display())
            }
            Self::Unread(why) => write!(f, ", since another agent may have the name. {why}"),
        }
    }
}

/// What removing a session with no agent worktree does to the scratch
/// directory of its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScratchFate {
    Missing,
    Goes,
    /// Its conversation isn't known, so nothing looked for a background
    /// session that may need it.
    MayBeInUse,
    Stays(Keeper),
}

impl ScratchFate {
    /// Why it is left, as a sentence with no full stop.
    pub fn left(&self) -> Option<String> {
        match self {
            Self::Missing | Self::Goes => None,
            Self::MayBeInUse => Some(SCRATCH_MAY_BE_IN_USE.to_string()),
            Self::Stays(keeper) => Some(keeper.to_string()),
        }
    }
}

/// What is said of a [`ScratchFate::MayBeInUse`] or a
/// [`SessionFate::GoesButScratch`].
const SCRATCH_MAY_BE_IN_USE: &str =
    "Its scratch directory stays, since a background session may still be using it";

/// [`ScratchFate`] for a name no other checkout has.
#[derive(Debug)]
pub(crate) enum OwnScratch {
    Missing,
    Goes,
    MayBeInUse,
}

impl OwnScratch {
    fn look(svc: ops::Services<'_>, name: &SessionName) -> Result<Self, ops::Error> {
        if svc.store.existing_scratch(name)?.is_none() {
            return Ok(Self::Missing);
        }
        Ok(match OwnConversation::of(svc.store, name)? {
            OwnConversation::Unrecorded { .. } => Self::MayBeInUse,
            OwnConversation::NotYet | OwnConversation::Last { .. } => Self::Goes,
        })
    }
}

impl From<OwnScratch> for ScratchFate {
    fn from(scratch: OwnScratch) -> Self {
        match scratch {
            OwnScratch::Missing => Self::Missing,
            OwnScratch::Goes => Self::Goes,
            OwnScratch::MayBeInUse => Self::MayBeInUse,
        }
    }
}

/// A session with an agent worktree's name that isn't known to be the
/// worktree's, so it outlives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bystander {
    /// `None` when the host doesn't know.
    launched: Option<PathBuf>,
}

impl fmt::Display for Bystander {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.launched {
            Some(path) => write!(f, "It was launched in {}", path.display()),
            None => f.write_str("Where it was launched isn't known"),
        }
    }
}

/// What removing an agent worktree does to the session of its name, and to
/// all that is kept under the name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionFate {
    /// Deleted, if there is any, with all that is kept.
    Goes,
    /// Deleted, if there is any, with all that is kept but the scratch
    /// directory, as with [`ScratchFate::MayBeInUse`].
    GoesButScratch,
    /// Deleted, if there is any. All that is kept stays.
    GoesAlone(Keeper),
    Stays(Bystander),
}

impl SessionFate {
    /// Why `session` or what is kept under its name is left, as a sentence
    /// with no full stop.
    pub fn left(&self, session: &SessionName) -> Option<String> {
        match self {
            Self::Goes => None,
            Self::GoesButScratch => Some(SCRATCH_MAY_BE_IN_USE.to_string()),
            Self::GoesAlone(keeper) => Some(keeper.to_string()),
            Self::Stays(bystander) => Some(format!("The session {session} stays. {bystander}")),
        }
    }
}

/// Every session, agent worktree and main checkout there is. Taking one reads
/// the disk and asks git about every repo, so everything decided at one moment
/// shares one.
pub(crate) struct Census {
    pub(crate) sessions: SessionListing,
    sites: Vec<Site>,
    listed: Vec<RepoRoot>,
    warnings: Vec<Warning>,
}

impl Census {
    pub(crate) fn take(svc: ops::Services<'_>) -> Result<Self, ops::Error> {
        let worktrees = svc.layout.scan_states().map_err(|source| ops::Error::Io {
            context: format!("scanning {}", svc.layout.root().display()),
            source,
        })?;
        let worktrees = worktrees.into_iter().filter_map(|(at, state)| match state {
            WorktreeState::Ready | WorktreeState::Initialising | WorktreeState::Unlinked(_) => {
                Some(Site::Agent(at))
            }
            WorktreeState::Gone => None,
        });
        let listed = svc.store.repos()?;
        let sessions = SessionListing::look(svc.host, svc.store, svc.layout)?;
        let (roots, warnings) = discover::roots(svc.vcs, &sessions, svc.layout, &listed);
        let main = roots.iter().filter_map(|root| Site::main(svc, root));
        Ok(Self {
            sites: worktrees.chain(main).collect(),
            sessions,
            listed,
            warnings,
        })
    }

    /// The agent worktree or main checkout called `name`, however it is
    /// spelt. A listed repo counts even when it can't be read.
    fn checkout(&self, svc: ops::Services<'_>, name: &SessionName) -> Option<Site> {
        let listed = self.listed.iter().filter_map(|root| Site::main(svc, root));
        let mut sites = self.sites.iter().cloned().chain(listed);
        sites.find(|site| is_same(&site.name(), name))
    }

    fn sessions_called<'a>(
        &'a self,
        name: &'a SessionName,
    ) -> impl Iterator<Item = &'a SeenSession> {
        let sessions = self.sessions.0.iter().map(|(session, _)| session);
        sessions.filter(move |session| is_same(&session.info.name, name))
    }
}

/// Whether two names are one on a disk that ignores case, as the store's can.
fn is_same(one: &SessionName, other: &SessionName) -> bool {
    one.as_str().eq_ignore_ascii_case(other.as_str())
}

/// Whose what is kept under a name is: the record, activity, pin and scratch
/// directory.
#[derive(Debug)]
pub(crate) enum Kept {
    Own,
    Shared(Keeper),
}

impl Kept {
    /// Looks for an agent worktree or main checkout called `name` other than
    /// the one `is_it` picks, which is told how many have the name. Case is
    /// ignored, since the store's files can be on a disk that ignores it.
    fn of(
        svc: ops::Services<'_>,
        census: &Census,
        name: &SessionName,
        is_it: impl Fn(&Site, usize) -> bool,
    ) -> Self {
        let has_name = |site: &Site| is_same(&site.name(), name);
        let named: Vec<&Site> = census.sites.iter().filter(|site| has_name(site)).collect();
        let other = |site: &Site| has_name(site) && !is_it(site, named.len());
        if let Some(site) = named.iter().find(|site| other(site)) {
            return Self::Shared(Keeper::Namesake(site.path().to_path_buf()));
        }
        let wanted = |root: &RepoRoot| Site::main(svc, root).is_some_and(|site| other(&site));
        let mut warnings = census.warnings.iter();
        warnings
            .find(|warning| warning.may_hide(&census.listed, wanted))
            .map_or(Self::Own, |warning| {
                Self::Shared(Keeper::Unread(warning.to_string()))
            })
    }
}

/// Whose an agent worktree's name is, for removing the worktree.
#[derive(Debug)]
pub(crate) enum Holder {
    Worktree {
        session: Option<OurSession>,
        claim: Claim,
    },
    Bystander(Bystander),
}

/// [`Kept`] for a worktree, with the record and what becomes of the scratch
/// directory when the name is its own.
#[derive(Debug)]
pub(crate) enum Claim {
    Own {
        scratch: OwnScratch,
        record: Option<Box<AgentRecord>>,
    },
    Shared(Keeper),
}

/// What a removal of a worktree was shown to do to the session of its agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ShownHolder {
    pub(crate) fate: SessionFate,
    pub(crate) session: ShownSession,
}

impl ShownHolder {
    pub(crate) fn covers(&self, now: &Self) -> bool {
        self.fate == now.fate && self.session.covers(&now.session)
    }

    /// As [`ShownSession::killed`].
    pub(crate) fn killed(self) -> Self {
        Self {
            session: self.session.killed(),
            ..self
        }
    }
}

/// Proof that what is kept under an agent's name can be deleted: its record,
/// activity and pin, then its scratch directory.
#[derive(Debug)]
struct KeptUnder {
    record: Deletable,
    scratch: Option<OwnName>,
}

impl KeptUnder {
    fn all(name: SessionName, record: Option<Box<AgentRecord>>) -> Self {
        Self {
            scratch: Some(OwnName(name.clone())),
            ..Self::but_scratch(name, record)
        }
    }

    fn but_scratch(name: SessionName, record: Option<Box<AgentRecord>>) -> Self {
        Self {
            record: Deletable { name, record },
            scratch: None,
        }
    }
}

/// What goes with an agent that is removed, and proof that no session of its
/// own was running. Nothing can be deleted before it is reserved.
#[derive(Debug)]
pub(crate) struct Stopped {
    session: Option<DeletableSession>,
    kept: Option<KeptUnder>,
}

impl Stopped {
    /// [`HostError::Replaced`] when the session was started since the look.
    pub(crate) fn reserve(self, host: &dyn SessionHost) -> Result<Doomed<'_>, HostError> {
        let reserve = |session: DeletableSession| Ok((host.reserve(&session)?, session.0));
        Ok(Doomed {
            session: self.session.map(reserve).transpose()?,
            kept: self.kept,
        })
    }
}

/// A [`Stopped`] agent whose session, if it has one, can't be started.
pub(crate) struct Doomed<'a> {
    session: Option<(Box<dyn Reserved + 'a>, ListedSession)>,
    kept: Option<KeptUnder>,
}

impl Doomed<'_> {
    pub(crate) fn session(&self) -> Option<&ListedSession> {
        self.session.as_ref().map(|(_, listed)| listed)
    }

    /// The session goes last, so it is listed for another try when a step
    /// fails. With no session, only a changed record tells of a start since
    /// the look, and then nothing is deleted.
    pub(crate) fn delete(self, store: &dyn Store) -> Result<(), ops::Error> {
        if let Some(kept) = self.kept {
            match store.forget(&kept.record)? {
                Replaced::Done => {}
                Replaced::Changed => return Err(ops::Error::Changed(kept.record.name)),
            }
            if let Some(own) = &kept.scratch {
                store.remove_scratch(own)?;
            }
        }
        if let Some((session, _)) = self.session {
            session.delete()?;
        }
        Ok(())
    }
}

impl Holder {
    /// With the census it was found in, for what else is asked at the same
    /// moment.
    pub(crate) fn look(
        svc: ops::Services<'_>,
        worktree: &AgentWorktree,
    ) -> Result<(Self, Census), ops::Error> {
        let site = Site::Agent(worktree.clone());
        let name = site.name();
        // Before the session, so a start since is in one or the other. One
        // that can't be read only matters when the name is the worktree's own.
        let record = svc.store.record(&name);
        let census = Census::take(svc)?;
        let session = match census.sessions.tenancy(&site) {
            Tenancy::Vacant(Vacancy(())) => None,
            Tenancy::Ours(session) => Some(session),
            Tenancy::Theirs { at } => {
                let launched = Some(at);
                return Ok((Self::Bystander(Bystander { launched }), census));
            }
            Tenancy::Unplaced(UnplacedSession(session)) => {
                let launched = session.info.cwd().map(Path::to_path_buf);
                return Ok((Self::Bystander(Bystander { launched }), census));
            }
        };
        let claim = match Kept::of(svc, &census, &name, |other, _| *other == site) {
            Kept::Own => Claim::Own {
                record: record?.map(Box::new),
                scratch: OwnScratch::look(svc, &name)?,
            },
            Kept::Shared(keeper) => Claim::Shared(keeper),
        };
        Ok((Self::Worktree { session, claim }, census))
    }

    pub(crate) fn shown(&self) -> ShownHolder {
        ShownHolder {
            fate: self.fate(),
            session: self.session().cloned().into(),
        }
    }

    fn fate(&self) -> SessionFate {
        match self {
            Self::Worktree {
                claim:
                    Claim::Own {
                        scratch: OwnScratch::Missing | OwnScratch::Goes,
                        ..
                    },
                ..
            } => SessionFate::Goes,
            Self::Worktree {
                claim:
                    Claim::Own {
                        scratch: OwnScratch::MayBeInUse,
                        ..
                    },
                ..
            } => SessionFate::GoesButScratch,
            Self::Worktree {
                claim: Claim::Shared(keeper),
                ..
            } => SessionFate::GoesAlone(keeper.clone()),
            Self::Bystander(bystander) => SessionFate::Stays(bystander.clone()),
        }
    }

    /// `None` when the conversation kept under the name is, or could be,
    /// another agent's.
    pub(crate) fn conversant(&self, worktree: &AgentWorktree) -> Option<Conversant> {
        match self {
            Self::Worktree {
                session: Some(_), ..
            }
            | Self::Worktree {
                session: None,
                claim: Claim::Own { .. },
                ..
            } => Some(Conversant {
                name: worktree.name().session(),
                workdir: Some(worktree.path().to_path_buf()),
            }),
            Self::Worktree {
                session: None,
                claim: Claim::Shared(_),
                ..
            }
            | Self::Bystander(_) => None,
        }
    }

    /// The worktree's own.
    fn session(&self) -> Option<&SessionInfo> {
        match self {
            Self::Worktree { session, .. } => session.as_ref().map(|ours| &ours.0.info),
            Self::Bystander(_) => None,
        }
    }

    pub(crate) fn presence(&self) -> Presence {
        self.session()
            .map_or(Presence::Exited, |session| session.status.presence())
    }

    /// With no session, the caller can still run in what the worktree's
    /// agent left running.
    pub(crate) fn to_stop(&self, worktree: &AgentWorktree, own: Option<&SessionName>) -> ToStop {
        match (self, self.session()) {
            (Self::Worktree { .. }, Some(session)) => ToStop::of(session, own),
            (Self::Worktree { .. }, None) if own == Some(&worktree.name().session()) => {
                ToStop::Caller(worktree.name().session())
            }
            (Self::Worktree { .. }, None) | (Self::Bystander(_), _) => ToStop::Nothing,
        }
    }

    /// What goes with the worktree, `None` while its own session is running.
    pub(crate) fn stopped(self, worktree: &AgentWorktree) -> Option<Stopped> {
        let name = worktree.name().session();
        match (self.presence(), self) {
            (Presence::Live, _) => None,
            (Presence::Exited, Self::Bystander(_)) => Some(Stopped {
                session: None,
                kept: None,
            }),
            (Presence::Exited, Self::Worktree { session, claim }) => Some(Stopped {
                session: session.map(|ours| DeletableSession((&ours.0.info).into())),
                kept: match claim {
                    Claim::Own {
                        scratch: OwnScratch::Goes,
                        record,
                    } => Some(KeptUnder::all(name, record)),
                    Claim::Own {
                        scratch: OwnScratch::Missing | OwnScratch::MayBeInUse,
                        record,
                    } => Some(KeptUnder::but_scratch(name, record)),
                    Claim::Shared(_) => None,
                },
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now(launched: &Path, layout: &Layout) -> Now {
        now_of("other", launched, layout)
    }

    fn now_of(name: &str, launched: &Path, layout: &Layout) -> Now {
        let name = name.parse().expect("parses");
        match LaunchDir::look(&name, launched.to_path_buf(), layout) {
            LaunchDir::Known { now, .. } => now,
            LaunchDir::Unknown => panic!("a path was given"),
        }
    }

    #[test]
    fn only_a_directory_that_is_there_stands_and_one_gone_from_the_layout_was_a_worktree() {
        let base = tempfile::tempdir().expect("a temp dir");
        let layout = Layout::new(base.path().join("w")).expect("absolute");
        let file = base.path().join("file");
        std::fs::write(&file, "").expect("writes");
        assert_eq!(now(base.path(), &layout), Now::Standing);
        for gone in [
            file.clone(),
            file.join("under"),
            base.path().join("missing"),
        ] {
            assert_eq!(now(&gone, &layout), Now::Gone, "{}", gone.display());
        }
        for removed in ["w/web/api", "w/web/api/sub"] {
            let removed = base.path().join(removed);
            assert_eq!(now(&removed, &layout), Now::RemovedWorktree);
            std::fs::create_dir_all(&removed).expect("creates");
            assert_eq!(now(&removed, &layout), Now::Standing);
            let own = now_of("api", &base.path().join("w/web/api"), &layout);
            assert_eq!(own, Now::RemovedWorktree, "it has no checkout");
            std::fs::remove_dir_all(base.path().join("w")).expect("removes");
        }
    }
}
