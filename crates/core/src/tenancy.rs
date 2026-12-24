//! Which checkout a session belongs to. Session names are global, so two
//! checkouts can want the same one, and the directory a session was launched
//! in says whose it is.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use crate::conversation::OwnConversation;
use crate::discover;
use crate::model::{
    Checkout, CheckoutSession, EntryKind, Head, HostedRepo, ListedSession, Presence, Running,
    ToStop,
};
use crate::names::SessionName;
use crate::ops;
use crate::paths::{AgentWorktree, Layout, RepoRoot, WorktreeState, resolved};
use crate::ports::{HostError, SessionHost, SessionInfo, SessionStatus};
use crate::process::parallel_map;

/// What is at the directory a session was launched in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Now {
    Standing,
    /// Gone from where agent worktrees live. A main checkout never lived
    /// there, so none can have moved from it.
    RemovedWorktree,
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
            .any(|path| layout.enclosing(path).is_some())
        {
            Self::RemovedWorktree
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

    fn launched(&self) -> Option<&Path> {
        match self {
            Self::Unknown => None,
            Self::Known { launched, .. } => Some(launched),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SeenSession {
    name: SessionName,
    presence: Presence,
    dir: LaunchDir,
}

impl SeenSession {
    fn placed(session: SessionInfo, place: impl FnOnce(PathBuf) -> LaunchDir) -> Self {
        Self {
            presence: session.status.presence(),
            dir: session
                .cwd()
                .map_or(LaunchDir::Unknown, |cwd| place(cwd.to_path_buf())),
            name: session.name,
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

    fn seen(sessions: &[SessionInfo], layout: &Layout) -> Self {
        Self(parallel_map(sessions, |session| {
            SeenSession::placed(session.clone(), |cwd| LaunchDir::look(cwd, layout))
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
        let Some(session) = self.0.iter().find(|s| s.name == name) else {
            return Tenancy::Vacant(Vacancy(()));
        };
        match &session.dir {
            LaunchDir::Known { launched, real, .. }
                if launched == site.path() || real == site.path() =>
            {
                Tenancy::Ours(OurSession(session.clone()))
            }
            LaunchDir::Known {
                launched,
                now: Now::Standing | Now::RemovedWorktree,
                ..
            } => Tenancy::Theirs {
                at: launched.clone(),
            },
            LaunchDir::Known { now: Now::Gone, .. } | LaunchDir::Unknown => {
                Tenancy::Unplaced(UnplacedSession(session.clone()))
            }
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
            .filter(move |session| !claimed(&session.name))
            .map(Stray)
    }
}

/// A session that is no checkout's own. Its presence is only given out as
/// an entry that says so.
#[derive(Debug)]
pub(crate) struct Stray<'a>(&'a SeenSession);

impl Stray<'_> {
    pub(crate) fn name(&self) -> &SessionName {
        &self.0.name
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
            cwd: self.0.dir.launched().map(Path::to_path_buf),
            presence: self.0.presence,
        }
    }

    pub(crate) fn orphan(&self) -> EntryKind {
        EntryKind::Orphan {
            cwd: self.0.dir.launched().map(Path::to_path_buf),
            presence: self.0.presence,
        }
    }
}

/// A checkout that can have a session of its own, launched at its path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Site {
    Main(HostedRepo),
    Agent(AgentWorktree),
}

impl Site {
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
        self.0.as_ref().map(|session| session.presence)
    }

    pub(crate) fn session(&self) -> Option<CheckoutSession> {
        self.0.as_ref().map(|session| CheckoutSession {
            presence: session.presence,
            cwd: session.dir.launched().map(Path::to_path_buf),
        })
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

/// Proof that a session, and the record and activity kept under its name,
/// can be deleted: the user picked the session itself, or it goes with the
/// worktree it belongs to. It is only as good as the look it was made from,
/// so it can't be cloned or kept in a plan.
#[derive(Debug)]
pub struct Deletable(SessionName);

impl Deletable {
    pub fn name(&self) -> &SessionName {
        &self.0
    }

    /// For tests of a host or a store outside this crate.
    #[cfg(any(test, feature = "testing"))]
    pub fn for_testing(name: SessionName) -> Self {
        Self(name)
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
    /// It is gone, was launched somewhere else, or had exited and is running.
    Changed,
    /// The caller runs in it.
    Caller,
}

impl Picked {
    /// `None` when the session that was `listed` is gone, even if another
    /// launched somewhere else has its name.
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
        ToStop::of(ListedSession::from(&self.0), self.presence(), own)
    }

    /// The same session once it was killed, so that finding it running again
    /// is a change.
    pub(crate) fn killed(self) -> Self {
        let cwd = self.0.cwd().map(Path::to_path_buf);
        Self(SessionInfo {
            name: self.0.name,
            status: SessionStatus::Exited { cwd },
        })
    }

    /// What goes with it, `None` while it is running or when its scratch
    /// directory isn't as the user was `shown`.
    pub(crate) fn stopped(
        self,
        svc: ops::Services<'_>,
        shown: &ScratchFate,
    ) -> Result<Option<Stopped>, ops::Error> {
        let (kept, scratch) = self.kept(svc)?;
        Ok(match self.presence() {
            Presence::Exited if scratch == *shown => {
                let name = self.0.name;
                Some(Stopped {
                    record: match kept {
                        Kept::Own => Some(Deletable(name.clone())),
                        Kept::Shared(_) => None,
                    },
                    scratch: match scratch {
                        ScratchFate::Goes => Some(OwnName(name.clone())),
                        ScratchFate::Missing | ScratchFate::MayBeInUse | ScratchFate::Stays(_) => {
                            None
                        }
                    },
                    session: Some(Deletable(name)),
                })
            }
            Presence::Exited | Presence::Live => None,
        })
    }

    pub(crate) fn conversant(&self) -> Conversant {
        Conversant::in_session(&self.0)
    }

    /// What removing it does to the scratch directory of its name. Reads the
    /// disk and asks git about every repo.
    pub(crate) fn scratch(&self, svc: ops::Services<'_>) -> Result<ScratchFate, ops::Error> {
        self.kept(svc).map(|(_, scratch)| scratch)
    }

    fn kept(&self, svc: ops::Services<'_>) -> Result<(Kept, ScratchFate), ops::Error> {
        let name = self.name();
        let listing = SessionListing::seen(std::slice::from_ref(&self.0), svc.layout);
        let kept = Kept::of(svc, name, |site, named| match site {
            Site::Main(_) => match listing.tenancy(site) {
                Tenancy::Ours(_) => true,
                Tenancy::Unplaced(_) => named == 1,
                Tenancy::Vacant(_) | Tenancy::Theirs { .. } => false,
            },
            Site::Agent(_) => false,
        })?;
        let scratch = match &kept {
            Kept::Own => OwnScratch::look(svc, name)?.into(),
            Kept::Shared(keeper) => match svc.store.existing_scratch(name)? {
                Some(_) => ScratchFate::Stays(keeper.clone()),
                None => ScratchFate::Missing,
            },
        };
        Ok((kept, scratch))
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
        let started = match (self.0.status.presence(), now.0.status.presence()) {
            (Presence::Exited, Presence::Live) => true,
            (Presence::Live, _) | (Presence::Exited, Presence::Exited) => false,
        };
        Ok(if started {
            Relook::Changed
        } else {
            Relook::Same(now)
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

    /// `None` when the session is gone, or another launched somewhere else has
    /// its name.
    pub(crate) fn running(
        host: &dyn SessionHost,
        session: &Running,
    ) -> Result<Option<Self>, HostError> {
        Ok(Picked::look(host, session.listed())?.map(|picked| picked.conversant()))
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

/// What is said of a [`ScratchFate::MayBeInUse`] or a
/// [`SessionFate::GoesButScratch`].
pub const SCRATCH_MAY_BE_IN_USE: &str =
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

/// Whose what is kept under a name is: the record, activity, pin and scratch
/// directory.
#[derive(Debug)]
pub(crate) enum Kept {
    Own,
    Shared(Keeper),
}

impl Kept {
    /// Looks for an agent worktree or main checkout called `name` other than
    /// the one `is_it` picks, which is told how many have the name. Case is ignored, since the store's files can be
    /// on a disk that ignores it. Reads the disk and asks git about every
    /// repo.
    fn of(
        svc: ops::Services<'_>,
        name: &SessionName,
        is_it: impl Fn(&Site, usize) -> bool,
    ) -> Result<Self, ops::Error> {
        let has_name = |site: &Site| site.name().as_str().eq_ignore_ascii_case(name.as_str());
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
        let main = |root: &RepoRoot| {
            let repo = HostedRepo::admit(svc.host.name_limit(), root.clone());
            repo.ok().map(Site::Main)
        };
        let listed = svc.store.repos()?;
        let sessions = SessionListing::look(svc.host, svc.layout)?;
        let (roots, warnings) = discover::roots(svc.vcs, &sessions, svc.layout, &listed);
        let named: Vec<Site> = worktrees
            .chain(roots.iter().filter_map(main))
            .filter(&has_name)
            .collect();
        let other = |site: &Site| has_name(site) && !is_it(site, named.len());
        if let Some(site) = named.iter().find(|site| other(site)) {
            return Ok(Self::Shared(Keeper::Namesake(site.path().to_path_buf())));
        }
        let wanted = |root: &RepoRoot| main(root).is_some_and(|site| other(&site));
        Ok(warnings
            .iter()
            .find(|warning| warning.may_hide(&listed, wanted))
            .map_or(Self::Own, |warning| {
                Self::Shared(Keeper::Unread(warning.to_string()))
            }))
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

/// [`Kept`] for a worktree, with what becomes of the scratch directory when
/// the name is its own.
#[derive(Debug)]
pub(crate) enum Claim {
    Own(OwnScratch),
    Shared(Keeper),
}

/// What goes with an agent that is removed, and proof that no session of its
/// own was running.
#[derive(Debug)]
pub(crate) struct Stopped {
    pub(crate) session: Option<Deletable>,
    /// Its record, activity and pin.
    pub(crate) record: Option<Deletable>,
    pub(crate) scratch: Option<OwnName>,
}

impl Holder {
    /// Reads the disk, and asks git about every repo unless the session is a
    /// bystander.
    pub(crate) fn look(
        svc: ops::Services<'_>,
        worktree: &AgentWorktree,
    ) -> Result<Self, ops::Error> {
        let site = Site::Agent(worktree.clone());
        let session = match Tenancy::look(svc.host, svc.layout, &site)? {
            Tenancy::Vacant(Vacancy(())) => None,
            Tenancy::Ours(session) => Some(session),
            Tenancy::Theirs { at } => {
                return Ok(Self::Bystander(Bystander { launched: Some(at) }));
            }
            Tenancy::Unplaced(UnplacedSession(session)) => {
                return Ok(Self::Bystander(Bystander {
                    launched: session.dir.launched().map(Path::to_path_buf),
                }));
            }
        };
        let name = site.name();
        let claim = match Kept::of(svc, &name, |other, _| *other == site)? {
            Kept::Own => Claim::Own(OwnScratch::look(svc, &name)?),
            Kept::Shared(keeper) => Claim::Shared(keeper),
        };
        Ok(Self::Worktree { session, claim })
    }

    pub(crate) fn fate(&self) -> SessionFate {
        match self {
            Self::Worktree {
                claim: Claim::Own(OwnScratch::Missing | OwnScratch::Goes),
                ..
            } => SessionFate::Goes,
            Self::Worktree {
                claim: Claim::Own(OwnScratch::MayBeInUse),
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
                claim: Claim::Own(_),
            } => Some(Conversant {
                name: worktree.name().session(),
                workdir: Some(worktree.path().to_path_buf()),
            }),
            Self::Worktree {
                session: None,
                claim: Claim::Shared(_),
            }
            | Self::Bystander(_) => None,
        }
    }

    pub(crate) fn presence(&self) -> Presence {
        match self {
            Self::Worktree {
                session: Some(OurSession(session)),
                ..
            } => session.presence,
            Self::Worktree { session: None, .. } | Self::Bystander(_) => Presence::Exited,
        }
    }

    /// With no session, the caller can still run in what the worktree's
    /// agent left running.
    pub(crate) fn to_stop(&self, worktree: &AgentWorktree, own: Option<&SessionName>) -> ToStop {
        let cwd = match self {
            Self::Worktree {
                session: Some(OurSession(session)),
                ..
            } => session.dir.launched().map(Path::to_path_buf),
            Self::Worktree { session: None, .. } => None,
            Self::Bystander(_) => return ToStop::Nothing,
        };
        let name = worktree.name().session();
        ToStop::of(ListedSession { name, cwd }, self.presence(), own)
    }

    /// `None` while the worktree's own session is running.
    pub(crate) fn stopped(self, worktree: &AgentWorktree) -> Option<Stopped> {
        let (session, claim) = match (self.presence(), self) {
            (Presence::Live, _) => return None,
            (Presence::Exited, Self::Worktree { session, claim }) => (session, claim),
            (Presence::Exited, Self::Bystander(_)) => {
                return Some(Stopped {
                    session: None,
                    record: None,
                    scratch: None,
                });
            }
        };
        let name = worktree.name().session();
        let (record, scratch) = match claim {
            Claim::Own(OwnScratch::Goes) => (Some(name.clone()), Some(name)),
            Claim::Own(OwnScratch::Missing | OwnScratch::MayBeInUse) => (Some(name), None),
            Claim::Shared(_) => (None, None),
        };
        Some(Stopped {
            session: session.map(|OurSession(session)| Deletable(session.name)),
            record: record.map(Deletable),
            scratch: scratch.map(OwnName),
        })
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
        for removed in ["w/web/api", "w/web/api/sub"] {
            let removed = base.path().join(removed);
            assert_eq!(now(&removed, &layout), Now::RemovedWorktree);
            std::fs::create_dir_all(&removed).expect("creates");
            assert_eq!(now(&removed, &layout), Now::Standing);
            std::fs::remove_dir_all(base.path().join("w")).expect("removes");
        }
    }
}
