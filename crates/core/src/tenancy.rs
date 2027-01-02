//! Which checkout or folder a session belongs to. Session names are global, so
//! two can want the same one, and the directory a session was launched in says
//! whose it is.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use crate::conversation::OwnConversation;
use crate::discover::{self, Warning};
use crate::model::{
    Checkout, EntryKind, Head, HostedRepo, ListedSession, Presence, Running, Startable, ToStop,
};
use crate::names::{SessionName, same_ignoring_case};
use crate::ops::{self, Home, Landed};
use crate::paths::{AgentWorktree, Layout, OwnFolder, RepoRoot, WorktreeState, resolved};
use crate::ports::{HostError, Replaced, Reserved, SessionHost, Store, StoreError};
use crate::process::parallel_map;
use crate::record::{AgentRecord, Launches, Moving};
use crate::sessions::{SessionInfo, SessionStatus};

/// What is at the directory a session was launched in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Now {
    Standing,
    /// Gone from where agent worktrees or own folders live. A main checkout
    /// never lived there, so none can have moved from it.
    RemovedAgent,
    /// Gone from anywhere else, as when a repo is moved or renamed.
    Gone,
}

impl Now {
    /// A directory that can't be read, as when permission is denied, is
    /// taken to stand, so its session isn't given to another checkout.
    fn look(launched: &Path, real: &Path, layout: &Layout) -> Self {
        let stands = match std::fs::metadata(launched) {
            Ok(found) => found.is_dir(),
            Err(error) => !matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ),
        };
        if stands {
            Self::Standing
        } else if [launched, real]
            .iter()
            .any(|path| layout.enclosing(path).is_some() || layout.among_own_folders(path))
        {
            Self::RemovedAgent
        } else {
            Self::Gone
        }
    }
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
    fn look(launched: PathBuf, layout: &Layout) -> Self {
        let real = resolved(&launched);
        Self::Known {
            now: Now::look(&launched, &real, layout),
            launched,
            real,
        }
    }

    /// Where the agent of `record`, kept under `name`, works. An older binary
    /// says so only of an agent with no repo.
    fn home(record: &AgentRecord, name: &SessionName, layout: &Layout) -> Self {
        let in_folder = || {
            let name = record.task().and_then(|_| name.as_str().parse().ok())?;
            Some(layout.own_folder(name).path().to_path_buf())
        };
        let home = record.home().map(Path::to_path_buf).or_else(in_folder);
        home.map_or(Self::Unknown, |home| Self::look(home, layout))
    }

    fn or(self, other: &Self) -> Self {
        match self {
            Self::Unknown => other.clone(),
            Self::Known { .. } => self,
        }
    }

    fn is(&self, path: &Path) -> bool {
        match self {
            Self::Unknown => false,
            Self::Known { launched, real, .. } => {
                launched == path || real == path || *real == resolved(path)
            }
        }
    }

    /// The directory, when it isn't `path` and still stands or was an agent's,
    /// so `path` can't be where it was moved to.
    fn elsewhere(&self, path: &Path) -> Option<&Path> {
        match self {
            Self::Known {
                launched,
                now: Now::Standing | Now::RemovedAgent,
                ..
            } if !self.is(path) => Some(launched),
            Self::Known { .. } | Self::Unknown => None,
        }
    }

    /// Whether an agent can still work here, as one can in a listed repo on a
    /// volume that isn't mounted. That has no folder around it either, unlike
    /// one that was moved or deleted. Asks git about every repo.
    fn has_a_site(&self, svc: ops::Services<'_>) -> Result<bool, ops::Error> {
        if let Self::Known {
            launched,
            now: Now::Gone,
            ..
        } = self
            && launched.parent().is_some_and(Path::is_dir)
        {
            return Ok(false);
        }
        let sites = Sites::look(svc, &SessionListing::look(svc.host, svc.layout)?)?;
        let found = sites.found.iter().map(Site::path);
        let mut paths = found.chain(sites.listed.iter().map(RepoRoot::path));
        let hidden =
            |warning: &Warning| warning.may_hide(&sites.listed, |root| self.is(root.path()));
        Ok(paths.any(|path| self.is(path)) || sites.warnings.iter().any(hidden))
    }
}

fn record_and_home(
    store: &dyn Store,
    layout: &Layout,
    site: &Site,
) -> Option<(AgentRecord, LaunchDir)> {
    let name = site.name();
    let record = store.record(&name).ok()??;
    let home = LaunchDir::home(&record, &name, layout);
    Some((record, home))
}

/// Whether the record kept under the name of `site` says it is that one's. One
/// that can't be read says nothing.
pub(crate) fn has_record(store: &dyn Store, layout: &Layout, site: &Site) -> bool {
    record_and_home(store, layout, site).is_some_and(|(_, home)| home.is(site.path()))
}

/// The record kept under the name of `site`, unless it says it is another's.
pub(crate) fn shown_record(store: &dyn Store, layout: &Layout, site: &Site) -> Option<AgentRecord> {
    let (record, home) = record_and_home(store, layout, site)?;
    (home == LaunchDir::Unknown || home.is(site.path())).then_some(record)
}

/// The harness recorded for `site`, with whether the record explicitly claims
/// `site` or is unplaced, in a single store read.
pub(crate) fn seen_record(
    store: &dyn Store,
    layout: &Layout,
    site: &Site,
) -> Option<crate::discover::SeenRecord> {
    let (record, home) = record_and_home(store, layout, site)?;
    if home.is(site.path()) {
        Some(crate::discover::SeenRecord::Own(record.harness().clone()))
    } else if home == LaunchDir::Unknown {
        Some(crate::discover::SeenRecord::Unplaced(
            record.harness().clone(),
        ))
    } else {
        None
    }
}

/// The record kept under an agent's name, as that agent may use it.
#[derive(Debug)]
pub(crate) enum OwnRecord {
    Missing,
    Own(Box<AgentRecord>),
    /// Of an agent that is gone, so it is only replaced.
    Left(Box<AgentRecord>),
}

impl OwnRecord {
    /// Refused when the record, or the session of a main checkout, is of an
    /// agent somewhere else. Reads the disk, and asks git about every repo
    /// unless the record is the agent's own.
    pub(crate) fn read(svc: ops::Services<'_>, at: &Startable) -> Result<Self, ops::Error> {
        let session = ops::find_session(svc, &at.name())?;
        let launched = session.as_ref().and_then(SessionInfo::cwd);
        Self::of(svc, &at.name(), at.cwd(), launched)
    }

    /// [`read`](Self::read) when the session of `name` was `launched` there, or
    /// there is none that says.
    pub(crate) fn of(
        svc: ops::Services<'_>,
        name: &SessionName,
        at: &Path,
        launched: Option<&Path>,
    ) -> Result<Self, ops::Error> {
        let session = launched.map_or(LaunchDir::Unknown, |launched| {
            LaunchDir::look(launched.to_path_buf(), svc.layout)
        });
        let taken = |path: &Path| {
            let (name, path) = (name.clone(), path.to_path_buf());
            Err(ops::Error::Taken { name, path })
        };
        let is_main = svc.layout.enclosing(at).is_none() && !svc.layout.among_own_folders(at);
        if is_main && let Some(launched) = session.elsewhere(at) {
            return taken(launched);
        }
        let Some(record) = svc.store.record(name)?.map(Box::new) else {
            return Ok(Self::Missing);
        };
        let home = LaunchDir::home(&record, name, svc.layout).or(&session);
        if home.is(at) {
            return Ok(Self::Own(record));
        }
        match &home {
            LaunchDir::Known {
                launched,
                now: Now::Standing | Now::Gone,
                ..
            } if home.has_a_site(svc)? => taken(launched),
            LaunchDir::Known {
                now: Now::Standing | Now::RemovedAgent,
                ..
            } => Ok(Self::Left(record)),
            LaunchDir::Known { now: Now::Gone, .. } | LaunchDir::Unknown => {
                match ops::holder(svc, name)? {
                    Some(first) if resolved(&first) != resolved(at) => taken(&first),
                    Some(_) | None if is_main || home == LaunchDir::Unknown => {
                        Ok(Self::Own(record))
                    }
                    Some(_) | None => Ok(Self::Left(record)),
                }
            }
        }
    }

    pub(crate) fn get(&self) -> Option<&AgentRecord> {
        match self {
            Self::Own(record) => Some(record),
            Self::Missing | Self::Left(_) => None,
        }
    }

    /// What is stored under the name now, for replacing it.
    pub(crate) fn stored(&self) -> Option<&AgentRecord> {
        match self {
            Self::Own(record) | Self::Left(record) => Some(record),
            Self::Missing => None,
        }
    }
}

/// The folder of an agent with no repo that `session` was launched in, while
/// that directory stands. Reads the disk.
pub(crate) fn own_folder(session: &SessionInfo, layout: &Layout) -> Option<OwnFolder> {
    match LaunchDir::look(session.cwd()?.to_path_buf(), layout) {
        LaunchDir::Known {
            now: Now::Standing, ..
        } => launch_folder(session, layout),
        LaunchDir::Known {
            now: Now::RemovedAgent | Now::Gone,
            ..
        }
        | LaunchDir::Unknown => None,
    }
}

/// As [`own_folder`], whether or not that directory still stands.
pub(crate) fn launch_folder(session: &SessionInfo, layout: &Layout) -> Option<OwnFolder> {
    let launched = session.cwd()?;
    layout
        .enclosing_folder(launched)
        .or_else(|| layout.enclosing_folder(&resolved(launched)))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SeenSession {
    info: SessionInfo,
    dir: LaunchDir,
}

impl SeenSession {
    fn look(session: SessionInfo, layout: &Layout) -> Self {
        Self::placed(session, |cwd| LaunchDir::look(cwd, layout))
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

/// The sessions the host listed, with what was at their directories then.
/// It can't be searched for a checkout's session by name, only asked for the
/// [`Tenancy`] of a site.
#[derive(Debug)]
#[cfg_attr(any(test, feature = "testing"), derive(Default))]
pub struct SessionListing(Vec<SeenSession>);

impl SessionListing {
    /// Reads the disk, so never on the UI thread.
    pub(crate) fn look(host: &dyn SessionHost, layout: &Layout) -> Result<Self, HostError> {
        Ok(Self::seen(&host.sessions()?, layout))
    }

    pub(crate) fn seen(sessions: &[SessionInfo], layout: &Layout) -> Self {
        Self(parallel_map(sessions, |session| {
            SeenSession::look(session.clone(), layout)
        }))
    }

    /// Made-up sessions whose directories have no links in them.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn made_up(sessions: impl IntoIterator<Item = (SessionInfo, Now)>) -> Self {
        let place = |(session, now)| {
            SeenSession::placed(session, |launched| LaunchDir::Known {
                real: launched.clone(),
                launched,
                now,
            })
        };
        Self(sessions.into_iter().map(place).collect())
    }

    pub(crate) fn tenancy(&self, site: &Site) -> Tenancy {
        let name = site.name();
        let Some(session) = self.0.iter().find(|s| s.info.name == name) else {
            return Tenancy::Vacant(Vacancy(()));
        };
        if let Some(launched) = session.dir.elsewhere(site.path()) {
            let at = launched.to_path_buf();
            Tenancy::Theirs { at }
        } else if session.dir.is(site.path()) {
            Tenancy::Ours(OurSession(session.clone()))
        } else {
            Tenancy::Unplaced(UnplacedSession(session.clone()))
        }
    }

    /// The real paths of the directories sessions were launched in.
    pub(crate) fn dirs(&self) -> impl Iterator<Item = &Path> {
        self.0.iter().filter_map(|session| match &session.dir {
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
            .filter(move |session| !claimed(&session.info.name))
            .map(Stray)
    }
}

/// A session that is no checkout's own. Its presence is only given out as
/// an entry that says so.
#[derive(Debug)]
pub(crate) struct Stray<'a>(&'a SeenSession);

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

    pub(crate) fn adopted(&self, checkout: Checkout, head: Head) -> EntryKind {
        EntryKind::Adopted {
            checkout,
            head,
            session: self.0.info.clone(),
        }
    }

    pub(crate) fn orphan(&self) -> EntryKind {
        EntryKind::Orphan {
            session: self.0.info.clone(),
        }
    }
}

/// A checkout or folder that can have a session of its own, launched at its
/// path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Site {
    Main(HostedRepo),
    Agent(AgentWorktree),
    NoRepo(OwnFolder),
}

impl From<Home> for Site {
    fn from(home: Home) -> Self {
        match home {
            Home::Worktree(worktree) => Self::Agent(worktree),
            Home::Folder(folder) => Self::NoRepo(folder),
        }
    }
}

impl Site {
    /// `None` when its name is one no session can have.
    fn main(svc: ops::Services<'_>, root: &RepoRoot) -> Option<Self> {
        let repo = HostedRepo::admit(svc.host.name_limit(), root.clone());
        repo.ok().map(Self::Main)
    }

    pub(crate) fn name(&self) -> SessionName {
        match self {
            Self::Main(repo) => repo.host().session().clone(),
            Self::Agent(worktree) => worktree.name().session(),
            Self::NoRepo(folder) => folder.name().session(),
        }
    }

    pub(crate) fn path(&self) -> &Path {
        match self {
            Self::Main(repo) => repo.root().path(),
            Self::Agent(worktree) => worktree.path(),
            Self::NoRepo(folder) => folder.path(),
        }
    }
}

/// Every agent worktree, main checkout and own folder there is.
pub(crate) struct Sites {
    pub(crate) found: Vec<Site>,
    pub(crate) listed: Vec<RepoRoot>,
    /// What may keep one out of `found`.
    pub(crate) warnings: Vec<Warning>,
}

impl Sites {
    /// Reads the disk and asks git about every repo.
    pub(crate) fn look(
        svc: ops::Services<'_>,
        sessions: &SessionListing,
    ) -> Result<Self, ops::Error> {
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
        let (folders, unread) = match discover::own_folders(svc.layout) {
            Ok(folders) => (folders, None),
            Err(warning) => (Vec::new(), Some(warning)),
        };
        let listed = svc.store.repos()?;
        let (roots, warnings) = discover::roots(svc.vcs, sessions, svc.layout, &listed);
        Ok(Self {
            found: worktrees
                .chain(roots.iter().filter_map(|root| Site::main(svc, root)))
                .chain(folders.into_iter().map(Site::NoRepo))
                .collect(),
            listed,
            warnings: unread.into_iter().chain(warnings).collect(),
        })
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
    /// agent's.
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
        let mut sessions = host.sessions()?;
        sessions.retain(|session| session.name == name);
        Ok(SessionListing::seen(&sessions, layout).tenancy(site))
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
/// the worktree or folder it belongs to. It is only as good as the look it was made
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

/// Sessions as the user was shown them. Each has a name of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ShownSessions(Vec<SessionInfo>);

impl ShownSessions {
    /// Whether each of `now` was shown, is from the same start and isn't
    /// running if it had exited. One that is gone since is no change.
    pub(crate) fn cover(&self, now: &Self) -> bool {
        now.0
            .iter()
            .all(|now| self.0.iter().any(|shown| is_still(shown, now)))
    }

    /// The same sessions once they were killed, so that finding one running
    /// again is a change.
    pub(crate) fn killed(self) -> Self {
        Self(self.0.into_iter().map(killed).collect())
    }
}

impl From<Option<SessionInfo>> for ShownSessions {
    fn from(session: Option<SessionInfo>) -> Self {
        Self(session.into_iter().collect())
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

/// A session the user picked to delete, whichever checkout it is in, as the
/// host listed it then.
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
    pub(crate) fn look(
        host: &dyn SessionHost,
        listed: &ListedSession,
    ) -> Result<Option<Self>, HostError> {
        let mut sessions = host.sessions()?.into_iter();
        Ok(sessions
            .find(|session| ListedSession::from(session) == *listed)
            .map(Self))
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

    /// As [`ShownSessions::killed`].
    pub(crate) fn killed(self) -> Self {
        Self(killed(self.0))
    }

    /// What goes with it, `None` while it is running or when its scratch
    /// directory isn't as the user was `shown`.
    pub(crate) fn stopped(
        self,
        svc: ops::Services<'_>,
        shown: &ScratchFate,
    ) -> Result<Option<Stopped>, ops::Error> {
        let name = self.name();
        let claim = self.claim(svc)?;
        Ok(match self.presence() {
            Presence::Exited if claim.scratch(svc, name)? == *shown => Some(Stopped {
                kept: claim.kept_under(name.clone()),
                session: Some(DeletableSession((&self.0).into())),
            }),
            Presence::Exited | Presence::Live => None,
        })
    }

    pub(crate) fn conversant(&self) -> Conversant {
        Conversant::in_session(&self.0)
    }

    /// What removing it does to the scratch directory of its name. Reads the
    /// disk and asks git about every repo.
    pub(crate) fn scratch(&self, svc: ops::Services<'_>) -> Result<ScratchFate, ops::Error> {
        self.claim(svc)?.scratch(svc, self.name())
    }

    /// A session whose directory isn't known is of the agent whose record was
    /// stored to start it.
    fn claim(&self, svc: ops::Services<'_>) -> Result<Claim, ops::Error> {
        let name = self.name();
        let session = SeenSession::look(self.0.clone(), svc.layout);
        let whose = |record: &AgentRecord| {
            let home = LaunchDir::home(record, name, svc.layout).or(&session.dir);
            Whose::of(svc, &home, self.0.cwd())
        };
        let listing = SessionListing(vec![session.clone()]);
        let is_it = |site: &Site, named| match site {
            Site::Main(_) => match listing.tenancy(site) {
                Tenancy::Ours(_) => true,
                Tenancy::Unplaced(_) => named == 1,
                Tenancy::Vacant(_) | Tenancy::Theirs { .. } => false,
            },
            Site::Agent(_) | Site::NoRepo(_) => false,
        };
        Claim::look(svc, name, svc.store.record(name), whose, is_it)
    }

    pub(crate) fn look_again(
        &self,
        host: &dyn SessionHost,
        own: Option<&SessionName>,
    ) -> Result<Relook, HostError> {
        let Some(now) = Self::look(host, &ListedSession::from(&self.0))? else {
            return Ok(Relook::Changed);
        };
        if let ToStop::Caller = now.to_stop(own) {
            return Ok(Relook::Caller);
        }
        Ok(if is_still(&self.0, &now.0) {
            Relook::Same(now)
        } else {
            Relook::Changed
        })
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
        Ok(Picked::look(host, session.listed())?.map(|picked| picked.conversant()))
    }

    /// The agent of `record`, which has no session.
    pub(crate) fn recorded(name: &SessionName, record: &AgentRecord) -> Self {
        Self {
            name: name.clone(),
            workdir: record.home().map(Path::to_path_buf),
        }
    }

    pub(crate) fn name(&self) -> &SessionName {
        &self.name
    }

    /// `None` when the host doesn't know.
    pub(crate) fn workdir(&self) -> Option<&Path> {
        self.workdir.as_deref()
    }
}

/// Why the scratch directory of a name outlives a session, worktree or folder
/// of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Keeper {
    /// The record says the agent of the name works at this path, or a checkout
    /// or folder there has the name too.
    Namesake(PathBuf),
    /// A repo or the own folders couldn't be read, and may have the name.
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

/// What is said of a [`ScratchFate::MayBeInUse`] or a
/// [`SessionFate::GoesButScratch`].
pub const SCRATCH_MAY_BE_IN_USE: &str =
    "Its scratch directory stays, since a background session may still be using it";

/// [`ScratchFate`] for a name no other checkout has.
#[derive(Debug, Clone, Copy)]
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

/// A session with the name of an agent's worktree or folder that isn't known
/// to be that agent's, so it outlives the directory.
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

/// What removing an agent worktree or folder does to the session of its name,
/// and to all that is kept under the name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionFate {
    /// Deleted, if there is any, with all that is kept.
    Goes,
    /// Deleted, if there is any, with all that is kept but the scratch
    /// directory, as with [`ScratchFate::MayBeInUse`].
    GoesButScratch,
    /// Deleted, if there is any, with a record that is its agent's. The scratch
    /// directory stays.
    GoesAlone(Keeper),
    Stays(Bystander),
}

/// Whose the record kept under an agent's name is, and with it the activity and
/// pin.
enum Whose {
    Its,
    /// Of the agent that works at this path, which stands or can't be reached.
    Anothers(PathBuf),
    /// It says nowhere, or a place that is gone.
    Unsaid,
}

impl Whose {
    /// `home` is where the agent of the record works, and `at` where the one
    /// that is asked about does. Asks git about every repo when `home` is gone.
    fn of(svc: ops::Services<'_>, home: &LaunchDir, at: Option<&Path>) -> Result<Self, ops::Error> {
        let LaunchDir::Known { launched, now, .. } = home else {
            return Ok(Self::Unsaid);
        };
        if at.is_none_or(|at| home.is(at)) {
            return Ok(Self::Its);
        }
        let remains = match now {
            Now::Standing => true,
            Now::RemovedAgent => false,
            Now::Gone => home.has_a_site(svc)?,
        };
        Ok(if remains {
            Self::Anothers(launched.clone())
        } else {
            Self::Unsaid
        })
    }
}

impl Keeper {
    /// `None` when the name is unshared. Looks for an agent worktree, main checkout or own folder called `name`
    /// other than the one `is_it` picks, which is told how many have the name.
    /// Case is ignored, since the store's files can be on a disk that ignores
    /// it. Reads the disk and asks git about every repo.
    fn of(
        svc: ops::Services<'_>,
        name: &SessionName,
        is_it: impl Fn(&Site, usize) -> bool,
    ) -> Result<Option<Self>, ops::Error> {
        let has_name = |site: &Site| same_ignoring_case(site.name().as_str(), name.as_str());
        let sites = Sites::look(svc, &SessionListing::look(svc.host, svc.layout)?)?;
        let named: Vec<&Site> = sites.found.iter().filter(|site| has_name(site)).collect();
        let other = |site: &Site| has_name(site) && !is_it(site, named.len());
        if let Some(site) = named.iter().find(|site| other(site)) {
            return Ok(Some(Self::Namesake(site.path().to_path_buf())));
        }
        let wanted = |root: &RepoRoot| Site::main(svc, root).is_some_and(|site| other(&site));
        Ok(sites
            .warnings
            .iter()
            .find(|warning| warning.may_hide(&sites.listed, wanted))
            .map(|warning| Self::Unread(warning.to_string())))
    }
}

/// Whose the name of an agent's worktree or folder is, for removing that.
#[derive(Debug)]
pub(crate) enum Holder {
    Agent {
        session: Option<OurSession>,
        claim: Claim,
    },
    Bystander(Bystander),
}

/// What goes with an agent of what is kept under its name.
#[derive(Debug)]
pub(crate) enum Claim {
    Own {
        scratch: OwnScratch,
        record: Option<Box<AgentRecord>>,
    },
    Shared {
        keeper: Keeper,
        /// `None` when it isn't known to be the agent's own.
        record: Option<Box<AgentRecord>>,
    },
}

impl Claim {
    /// The scratch directory of a record that stays does too, and any other
    /// goes by [`Keeper::of`], as does a record that doesn't say `whose` it
    /// is. A record that can't be read only matters when the name is unshared.
    fn look(
        svc: ops::Services<'_>,
        name: &SessionName,
        record: Result<Option<AgentRecord>, StoreError>,
        whose: impl FnOnce(&AgentRecord) -> Result<Whose, ops::Error>,
        is_it: impl Fn(&Site, usize) -> bool,
    ) -> Result<Self, ops::Error> {
        let whose = match &record {
            Ok(Some(record)) => whose(record)?,
            Ok(None) | Err(_) => Whose::Unsaid,
        };
        let keeper = match &whose {
            Whose::Anothers(at) => Some(Keeper::Namesake(at.clone())),
            Whose::Its | Whose::Unsaid => Keeper::of(svc, name, is_it)?,
        };
        let its_own = matches!(whose, Whose::Its);
        Ok(match keeper {
            None => Self::Own {
                record: record?.map(Box::new),
                scratch: OwnScratch::look(svc, name)?,
            },
            Some(keeper) => Self::Shared {
                keeper,
                record: record.ok().flatten().filter(|_| its_own).map(Box::new),
            },
        })
    }

    fn scratch(
        &self,
        svc: ops::Services<'_>,
        name: &SessionName,
    ) -> Result<ScratchFate, ops::Error> {
        Ok(match self {
            Self::Own { scratch, .. } => (*scratch).into(),
            Self::Shared { keeper, .. } => match svc.store.existing_scratch(name)? {
                Some(_) => ScratchFate::Stays(keeper.clone()),
                None => ScratchFate::Missing,
            },
        })
    }

    fn kept_under(self, name: SessionName) -> Option<KeptUnder> {
        let (record, scratch) = match self {
            Self::Own { record, scratch } => {
                let goes = matches!(scratch, OwnScratch::Goes);
                (record, goes.then(|| OwnName(name.clone())))
            }
            Self::Shared { record, .. } => (Some(record?), None),
        };
        Some(KeptUnder {
            record: Deletable { name, record },
            scratch,
        })
    }
}

/// What removing a worktree or folder, or moving a folder, was shown to do to
/// the session of its agent and what is kept under its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ShownHolder {
    pub(crate) fate: SessionFate,
    pub(crate) sessions: ShownSessions,
}

impl ShownHolder {
    pub(crate) fn presence(&self) -> Presence {
        let mut shown = self.sessions.0.iter().map(|s| s.status.presence());
        shown
            .find(|presence| *presence == Presence::Live)
            .unwrap_or(Presence::Exited)
    }

    pub(crate) fn covers(&self, now: &Self) -> bool {
        self.fate == now.fate && self.sessions.cover(&now.sessions)
    }

    /// As [`ShownSessions::killed`].
    pub(crate) fn killed(self) -> Self {
        Self {
            sessions: self.sessions.killed(),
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

/// What goes with an agent that is removed, or on to the repo it is moved to,
/// and proof that no session of its own was running. Nothing can be done to it
/// before it is reserved.
#[derive(Debug)]
pub(crate) struct Stopped {
    session: Option<DeletableSession>,
    kept: Option<KeptUnder>,
}

impl Stopped {
    /// The agent of `record`, which has no session, worktree or folder to
    /// remove, and what becomes of its scratch directory.
    pub(crate) fn recorded(
        svc: ops::Services<'_>,
        name: &SessionName,
        record: AgentRecord,
    ) -> Result<(Self, ScratchFate), ops::Error> {
        let home = LaunchDir::home(&record, name, svc.layout);
        let is_it = |site: &Site, _| home.is(site.path());
        let claim = Claim::look(svc, name, Ok(Some(record)), |_| Ok(Whose::Its), is_it)?;
        let scratch = claim.scratch(svc, name)?;
        let stopped = Self {
            session: None,
            kept: claim.kept_under(name.clone()),
        };
        Ok((stopped, scratch))
    }

    /// [`HostError::Replaced`] when the session was started since the look.
    pub(crate) fn reserve(self, host: &dyn SessionHost) -> Result<Doomed<'_>, HostError> {
        let session = self.session.map(|session| host.reserve(&session));
        Ok(Doomed {
            session: session.transpose()?,
            kept: self.kept,
        })
    }
}

/// A [`Stopped`] agent whose session, if it has one, can't be started.
pub(crate) struct Doomed<'a> {
    session: Option<Box<dyn Reserved + 'a>>,
    kept: Option<KeptUnder>,
}

impl<'a> Doomed<'a> {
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
        if let Some(session) = self.session {
            session.delete()?;
        }
        Ok(())
    }

    /// Refused unless all that is kept is the agent's own and its record is of
    /// the move `by`, so nothing is in the way once its folder was moved.
    pub(crate) fn leaving(
        self,
        name: &SessionName,
        by: &Moving,
    ) -> Result<Leaving<'a>, ops::Error> {
        let Some(KeptUnder { record: old, .. }) = self.kept else {
            return Err(ops::MoveError::NotItsOwn(name.clone()).into());
        };
        match old.record().filter(|record| record.leaving() == Some(by)) {
            Some(record) => Ok(Leaving {
                session: self.session,
                record: Box::new(record.clone()),
                old,
            }),
            None => Err(ops::Error::Changed(name.clone())),
        }
    }
}

/// A [`Doomed`] agent that becomes the one of the repo its folder is moved to.
pub(crate) struct Leaving<'a> {
    session: Option<Box<dyn Reserved + 'a>>,
    old: Deletable,
    record: Box<AgentRecord>,
}

impl Leaving<'_> {
    /// Gives all that is kept under the old name to the agent in the repo,
    /// but for the activity. The old record goes last, since it alone says
    /// there was a move, so this can be done again wherever it was cut short.
    pub(crate) fn hand_over(self, store: &dyn Store, landed: &Landed) -> Result<(), ops::Error> {
        let Self {
            session,
            old,
            record,
        } = self;
        let to = landed.session();
        let own = OwnConversation::of(store, &old.name)?;
        let new = record.arriving(landed.by(), &own);
        let keeps_its_name = *to == old.name;
        if !keeps_its_name {
            arrive(store, &old, landed, &new)?;
            store.move_scratch(&old, to)?;
            if store.pinned()?.contains(&old.name) {
                store.pin(to)?;
            }
        }
        if let Some(session) = session {
            session.delete()?;
        }
        let done = if keeps_its_name {
            store.replace_record(to, old.record(), &new)?
        } else {
            store.forget(&old)?
        };
        match done {
            Replaced::Done => Ok(()),
            Replaced::Changed => Err(ops::Error::Changed(old.name)),
        }
    }
}

/// Stores `new` in the repo, in place of what the same move stored before. The
/// old agent can have reported another conversation since. Nothing is stored
/// once another run has forgotten the old record, since `new` was then made
/// from less than that run had.
fn arrive(
    store: &dyn Store,
    old: &Deletable,
    landed: &Landed,
    new: &AgentRecord,
) -> Result<(), ops::Error> {
    let to = landed.session();
    let before = store.record(to)?;
    if let Some(before) = &before {
        if !before.has_arrived_by(landed.by()) {
            return Err(ops::MoveError::NameTaken(to.clone()).into());
        }
        // Another run finished the move and started it.
        if let Launches::Into(_) = before.launches() {
            return Err(ops::Error::Changed(to.clone()));
        }
    }
    match store.replace_record_from(old, to, before.as_ref(), new)? {
        Replaced::Done => Ok(()),
        Replaced::Changed => Err(ops::Error::Changed(to.clone())),
    }
}

impl Holder {
    /// Reads the disk, and asks git about every repo unless the session is a
    /// bystander.
    pub(crate) fn look(svc: ops::Services<'_>, home: &Home) -> Result<Self, ops::Error> {
        let site = Site::from(home.clone());
        let name = site.name();
        // Before the session, so a start since is in one or the other.
        let record = svc.store.record(&name);
        let session = match Tenancy::look(svc.host, svc.layout, &site)? {
            Tenancy::Vacant(Vacancy(())) => None,
            Tenancy::Ours(session) => Some(session),
            Tenancy::Theirs { at } => {
                return Ok(Self::Bystander(Bystander { launched: Some(at) }));
            }
            Tenancy::Unplaced(UnplacedSession(session)) => {
                return Ok(Self::Bystander(Bystander {
                    launched: session.info.cwd().map(Path::to_path_buf),
                }));
            }
        };
        let its_repo = match (home, &record) {
            (Home::Folder(_), Ok(Some(record))) => record
                .leaving()
                .filter(|by| by.accounts_for_its_repo())
                .map(|by| by.to().clone()),
            (Home::Folder(_), Ok(None) | Err(_)) | (Home::Worktree(_), _) => None,
        };
        let is_it = |other: &Site, _| match other {
            Site::Main(repo) => Some(repo.root()) == its_repo.as_ref(),
            Site::Agent(_) | Site::NoRepo(_) => *other == site,
        };
        let whose = |record: &AgentRecord| {
            let session = session.as_ref().map(|ours| &ours.0.dir);
            let home = LaunchDir::home(record, &name, svc.layout);
            let home = home.or(session.unwrap_or(&LaunchDir::Unknown));
            Whose::of(svc, &home, Some(site.path()))
        };
        let claim = Claim::look(svc, &name, record, whose, is_it)?;
        Ok(Self::Agent { session, claim })
    }

    pub(crate) fn shown(&self) -> ShownHolder {
        ShownHolder {
            fate: self.fate(),
            sessions: self.session().cloned().into(),
        }
    }

    fn fate(&self) -> SessionFate {
        match self {
            Self::Agent { claim, .. } => match claim {
                Claim::Own { scratch, .. } => match scratch {
                    OwnScratch::Missing | OwnScratch::Goes => SessionFate::Goes,
                    OwnScratch::MayBeInUse => SessionFate::GoesButScratch,
                },
                Claim::Shared { keeper, .. } => SessionFate::GoesAlone(keeper.clone()),
            },
            Self::Bystander(bystander) => SessionFate::Stays(bystander.clone()),
        }
    }

    /// `None` when the conversation kept under the name is, or could be,
    /// another agent's.
    pub(crate) fn conversant(&self, home: &Home) -> Option<Conversant> {
        match self {
            Self::Agent {
                session: None,
                claim: Claim::Shared { record: None, .. },
            }
            | Self::Bystander(_) => None,
            Self::Agent { .. } => Some(Conversant {
                name: home.name().session(),
                workdir: Some(home.path().to_path_buf()),
            }),
        }
    }

    /// The agent's own.
    fn session(&self) -> Option<&SessionInfo> {
        match self {
            Self::Agent { session, .. } => session.as_ref().map(|ours| &ours.0.info),
            Self::Bystander(_) => None,
        }
    }

    pub(crate) fn presence(&self) -> Presence {
        self.session()
            .map_or(Presence::Exited, |session| session.status.presence())
    }

    /// With no session, the caller can still run in what the agent
    /// left running.
    pub(crate) fn to_stop(&self, home: &Home, own: Option<&SessionName>) -> ToStop {
        match (self, self.session()) {
            (Self::Agent { .. }, Some(session)) => ToStop::of(session, own),
            (Self::Agent { .. }, None) if own == Some(&home.name().session()) => ToStop::Caller,
            (Self::Agent { .. }, None) | (Self::Bystander(_), _) => ToStop::Nothing,
        }
    }

    /// What goes with the worktree or folder, `None` while its own session is running.
    pub(crate) fn stopped(self, home: &Home) -> Option<Stopped> {
        let name = home.name().session();
        match (self.presence(), self) {
            (Presence::Live, _) => None,
            (Presence::Exited, Self::Bystander(_)) => Some(Stopped {
                session: None,
                kept: None,
            }),
            (Presence::Exited, Self::Agent { session, claim }) => Some(Stopped {
                session: session.map(|ours| DeletableSession((&ours.0.info).into())),
                kept: claim.kept_under(name),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now(launched: &Path, layout: &Layout) -> Now {
        match LaunchDir::look(launched.to_path_buf(), layout) {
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
        for removed in ["w/web/api", "w/web/api/sub", "w/.no-repo/api"] {
            let removed = base.path().join(removed);
            assert_eq!(now(&removed, &layout), Now::RemovedAgent);
            std::fs::create_dir_all(&removed).expect("creates");
            assert_eq!(now(&removed, &layout), Now::Standing);
            std::fs::remove_dir_all(base.path().join("w")).expect("removes");
        }
    }
}
