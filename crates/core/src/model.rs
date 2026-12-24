use std::borrow::Cow;
use std::cmp::Ordering;
use std::path::{Path, PathBuf};

use crate::names::{BranchName, HostName, NameError, NameLimit, SessionName};
use crate::paths::{AgentWorktree, RepoRoot};
use crate::ports::{Identity, SessionInfo};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Head {
    Branch(BranchName),
    Detached,
}

impl Head {
    pub fn branch(&self) -> Option<&BranchName> {
        match self {
            Self::Branch(branch) => Some(branch),
            Self::Detached => None,
        }
    }

    pub fn into_branch(self) -> Option<BranchName> {
        match self {
            Self::Branch(branch) => Some(branch),
            Self::Detached => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    pub path: PathBuf,
    pub head: Head,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Presence {
    Live,
    Exited,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Checkout {
    Main(RepoRoot),
    Agent(AgentWorktree),
    /// A linked worktree outside the agent layout.
    External(PathBuf),
}

impl Checkout {
    pub fn path(&self) -> &Path {
        match self {
            Self::Main(root) => root.path(),
            Self::Agent(wt) => wt.path(),
            Self::External(path) => path,
        }
    }
}

/// How an entry relates to repos and sessions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryKind {
    /// A repo's main checkout, named after the repo.
    Main {
        repo: HostedRepo,
        head: Head,
        session: Option<SessionInfo>,
    },
    /// An agent worktree, named after its directory.
    Agent {
        worktree: Hosting,
        head: Head,
        session: Option<SessionInfo>,
    },
    /// A session with its own name whose terminal is inside a known checkout.
    Adopted {
        checkout: Checkout,
        head: Head,
        session: Unclaimed,
    },
    /// A session inside no repo we know of.
    Orphan { session: Unclaimed },
}

/// The folder an agent runs in, which its harness keeps files under. Only an
/// entry's launch folder gives one, since a checkout's root can be around it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentFolder(PathBuf);

impl AgentFolder {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self(path)
    }

    #[cfg(any(test, feature = "testing"))]
    pub fn for_testing(path: impl Into<PathBuf>) -> Self {
        Self(path.into())
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

/// An entry's launch folder, as discovery found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Folder {
    There(AgentFolder),
    Gone(AgentFolder),
    /// The host doesn't say where it was launched.
    Unknown,
}

impl Folder {
    /// The folder, even when it's gone, since its harness still has files on
    /// it.
    pub fn known(self) -> Option<AgentFolder> {
        match self {
            Self::There(folder) | Self::Gone(folder) => Some(folder),
            Self::Unknown => None,
        }
    }

    fn path(&self) -> Option<&Path> {
        match self {
            Self::There(folder) | Self::Gone(folder) => Some(folder.path()),
            Self::Unknown => None,
        }
    }

    fn there(&self) -> Result<&AgentFolder, Stuck> {
        match self {
            Self::There(folder) => Ok(folder),
            Self::Gone(folder) => Err(Stuck::FolderGone(folder.path().to_path_buf())),
            Self::Unknown => Err(Stuck::FolderUnknown),
        }
    }
}

/// A session no checkout was found for by its name. Only discovery decides
/// whose it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unclaimed {
    session: SessionInfo,
    folder: Folder,
    whose: Whose,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Whose {
    /// The agent worktree's of its name, which it was launched in. Git didn't
    /// list it, or it was removed.
    Worktree(Hosting),
    /// A quick agent, with its name as the host takes it.
    Quick(Result<HostName, NameError>),
    /// This app never launched it.
    Foreign,
}

impl Unclaimed {
    pub(crate) fn new(session: SessionInfo, folder: Folder, whose: Whose) -> Self {
        Self {
            session,
            folder,
            whose,
        }
    }

    pub(crate) fn startable(&self) -> Result<Startable, Unstartable> {
        let at = match &self.whose {
            Whose::Worktree(worktree) => self.folder.there().and_then(|_| worktree.startable()),
            Whose::Quick(host) => self.folder.there().and_then(|folder| {
                let host = host.clone().map_err(Stuck::Unhosted)?;
                Ok(Startable::quick(host, folder.path().to_path_buf()))
            }),
            Whose::Foreign => return Err(Unstartable::NotOurs),
        };
        at.map_err(Unstartable::Stuck)
    }

    /// The agent worktree it belongs to, while that is there.
    fn worktree(&self) -> Option<&AgentWorktree> {
        match (&self.whose, &self.folder) {
            (Whose::Worktree(worktree), Folder::There(_)) => Some(worktree.at()),
            (Whose::Worktree(_), Folder::Gone(_) | Folder::Unknown)
            | (Whose::Quick(_) | Whose::Foreign, _) => None,
        }
    }
}

/// An agent worktree and the session name the host takes for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedWorktree {
    at: AgentWorktree,
    host: HostName,
}

impl HostedWorktree {
    pub fn admit(limit: NameLimit, at: AgentWorktree) -> Result<Self, NameError> {
        let host = limit.admit(at.name().session())?;
        Ok(Self { at, host })
    }

    pub fn at(&self) -> &AgentWorktree {
        &self.at
    }

    pub fn host(&self) -> &HostName {
        &self.host
    }
}

/// A repo's main checkout and the session name the host takes for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedRepo {
    root: RepoRoot,
    host: HostName,
}

impl HostedRepo {
    pub fn admit(limit: NameLimit, root: RepoRoot) -> Result<Self, NameError> {
        let host = limit.admit(root.name().parse()?)?;
        Ok(Self { root, host })
    }

    pub fn root(&self) -> &RepoRoot {
        &self.root
    }

    pub fn host(&self) -> &HostName {
        &self.host
    }
}

/// An agent worktree, hosted unless its name is over the host's limit. One
/// that isn't can be removed but not started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hosting {
    Hosted(HostedWorktree),
    Unhosted { at: AgentWorktree, why: NameError },
}

impl Hosting {
    pub fn admit(limit: NameLimit, at: AgentWorktree) -> Self {
        match HostedWorktree::admit(limit, at.clone()) {
            Ok(hosted) => Self::Hosted(hosted),
            Err(why) => Self::Unhosted { at, why },
        }
    }

    pub fn at(&self) -> &AgentWorktree {
        match self {
            Self::Hosted(hosted) => hosted.at(),
            Self::Unhosted { at, .. } => at,
        }
    }

    fn startable(&self) -> Result<Startable, Stuck> {
        match self {
            Self::Hosted(hosted) => Ok(Startable::worktree(hosted.clone())),
            Self::Unhosted { why, .. } => Err(Stuck::Unhosted(why.clone())),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Start {
    Main(HostedRepo),
    Agent(HostedWorktree),
    Quick { host: HostName, folder: PathBuf },
}

/// Somewhere a new session can be started: an idle main checkout or agent
/// worktree, with the session name that place implies, or a quick agent's
/// folder, with the name it was given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Startable(Start);

/// Why an entry has nowhere to start a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unstartable {
    /// A session agent didn't start, in a checkout it doesn't own.
    NotOurs,
    Stuck(Stuck),
}

/// Why an agent of ours can't be started.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Stuck {
    /// The session host can't take its name.
    #[error(transparent)]
    Unhosted(NameError),
    #[error("its folder {} is gone. Put it back, or start another elsewhere", .0.display())]
    FolderGone(PathBuf),
    #[error("the folder it was started in isn't known. Start another where you want it")]
    FolderUnknown,
}

/// An entry's session, or that it has none, with how one starts or why it
/// can't.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryState {
    Live,
    Exited(Result<Revival, Stuck>),
    Idle(Result<Startable, Stuck>),
}

/// How an exited session comes back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Revival {
    /// One of our agents: start it again through `agent exec`, which
    /// resumes the conversation with today's launch (hooks included),
    /// whatever command the session host cached for it.
    Restart(Startable),
    /// A session we never launched: the session host replays its cached
    /// command.
    Resurrect,
}

impl Startable {
    pub fn worktree(worktree: HostedWorktree) -> Self {
        Self(Start::Agent(worktree))
    }

    /// A repo's main checkout, in a session named after the repo.
    pub fn main(repo: HostedRepo) -> Self {
        Self(Start::Main(repo))
    }

    pub(crate) fn quick(host: HostName, folder: PathBuf) -> Self {
        Self(Start::Quick { host, folder })
    }

    /// Looks for its folder, which can go at any time after this was made.
    pub(crate) fn on_disk(&self) -> Result<OnDisk<'_>, Stuck> {
        if self.cwd().is_dir() {
            Ok(OnDisk(self))
        } else {
            Err(Stuck::FolderGone(self.cwd().to_path_buf()))
        }
    }

    pub fn host_name(&self) -> &HostName {
        match &self.0 {
            Start::Quick { host, .. } => host,
            Start::Main(repo) => repo.host(),
            Start::Agent(worktree) => worktree.host(),
        }
    }

    pub fn name(&self) -> SessionName {
        self.host_name().session().clone()
    }

    pub fn cwd(&self) -> &Path {
        match &self.0 {
            Start::Main(repo) => repo.root().path(),
            Start::Agent(worktree) => worktree.at().path(),
            Start::Quick { folder, .. } => folder,
        }
    }
}

/// Somewhere whose folder was just seen to be there, which starting a session
/// takes, and so does stopping one to start it again.
#[derive(Debug, Clone, Copy)]
pub(crate) struct OnDisk<'a>(&'a Startable);

impl<'a> OnDisk<'a> {
    pub(crate) fn at(self) -> &'a Startable {
        self.0
    }
}

/// What removing an entry would act on, decided from the entry itself so a
/// same-named agent in another repo can't be hit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Removable {
    Worktree(AgentWorktree),
    /// A session with no agent worktree (a main checkout, an adopted or
    /// orphan session): only the session goes.
    Session(ListedSession),
}

/// A session as it was listed, so another that has its name by the time it is
/// acted on isn't taken for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedSession {
    pub name: SessionName,
    /// Where it was launched, `None` when the host doesn't know.
    pub cwd: Option<PathBuf>,
    pub identity: Identity,
}

impl From<&SessionInfo> for ListedSession {
    fn from(session: &SessionInfo) -> Self {
        Self {
            name: session.name.clone(),
            cwd: session.cwd().map(Path::to_path_buf),
            identity: session.identity.clone(),
        }
    }
}

/// A jump key, 1 through 9.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Slot(u8);

impl Slot {
    pub fn new(n: u8) -> Option<Self> {
        (1..=9).contains(&n).then_some(Self(n))
    }

    pub fn get(self) -> u8 {
        self.0
    }
}

/// Position in the user's pin list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Pin(usize);

impl Pin {
    /// The first nine pins get jump slots.
    pub fn slot(self) -> Option<Slot> {
        u8::try_from(self.0 + 1).ok().and_then(Slot::new)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    name: SessionName,
    kind: EntryKind,
    pin: Option<Pin>,
}

/// A session seen running that isn't the caller's own: the only thing a
/// kill accepts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Running(Box<ListedSession>);

impl Running {
    pub fn name(&self) -> &SessionName {
        &self.0.name
    }

    /// What a host compares with the session it finds.
    pub fn listed(&self) -> &ListedSession {
        &self.0
    }

    /// For tests of a host outside this crate, which can't see a session
    /// the way discovery does.
    #[cfg(any(test, feature = "testing"))]
    pub fn for_testing(session: ListedSession) -> Self {
        Self(Box::new(session))
    }
}

/// What it takes to have a session seen on the host stopped.
#[derive(Debug)]
pub(crate) enum ToStop {
    /// The caller runs in it, or in what its harness left running once it
    /// exited, so stopping either would end the caller.
    Caller(SessionName),
    Kill(Running),
    /// It isn't running, or isn't to be stopped.
    Nothing,
}

impl ToStop {
    pub(crate) fn of(session: &SessionInfo, own: Option<&SessionName>) -> Self {
        match session.status.presence() {
            _ if own == Some(&session.name) => Self::Caller(session.name.clone()),
            Presence::Live => Self::Kill(Running(Box::new(session.into()))),
            Presence::Exited => Self::Nothing,
        }
    }
}

impl Entry {
    /// Its session, if it's running and isn't `own`.
    pub fn running(&self, own: Option<&SessionName>) -> Option<Running> {
        match ToStop::of(self.session()?, own) {
            ToStop::Kill(running) => Some(running),
            ToStop::Caller(_) | ToStop::Nothing => None,
        }
    }

    pub(crate) fn new(name: SessionName, kind: EntryKind) -> Self {
        Self {
            name,
            kind,
            pin: None,
        }
    }

    pub(crate) fn pin_at(&mut self, position: usize) {
        self.pin = Some(Pin(position));
    }

    pub fn name(&self) -> &SessionName {
        &self.name
    }

    pub fn kind(&self) -> &EntryKind {
        &self.kind
    }

    pub fn pin(&self) -> Option<Pin> {
        self.pin
    }

    pub fn presence(&self) -> Option<Presence> {
        self.session().map(|session| session.status.presence())
    }

    /// The session it is shown with.
    pub fn session(&self) -> Option<&SessionInfo> {
        match &self.kind {
            EntryKind::Main { session, .. } | EntryKind::Agent { session, .. } => session.as_ref(),
            EntryKind::Adopted { session, .. } | EntryKind::Orphan { session } => {
                Some(&session.session)
            }
        }
    }

    pub(crate) fn unclaimed(&self) -> Option<&Unclaimed> {
        match &self.kind {
            EntryKind::Adopted { session, .. } | EntryKind::Orphan { session } => Some(session),
            EntryKind::Main { .. } | EntryKind::Agent { .. } => None,
        }
    }

    pub fn head(&self) -> Option<&Head> {
        match &self.kind {
            EntryKind::Main { head, .. }
            | EntryKind::Agent { head, .. }
            | EntryKind::Adopted { head, .. } => Some(head),
            EntryKind::Orphan { .. } => None,
        }
    }

    /// The checkout it is shown in, for git and the editor, or the launch
    /// folder of one in no repo.
    pub fn path(&self) -> Option<&Path> {
        match &self.kind {
            EntryKind::Main { repo, .. } => Some(repo.root().path()),
            EntryKind::Agent { worktree, .. } => Some(worktree.at().path()),
            EntryKind::Adopted { checkout, .. } => Some(checkout.path()),
            EntryKind::Orphan { session } => session.folder.path(),
        }
    }

    pub fn folder(&self) -> Folder {
        let there = |path: &Path| Folder::There(AgentFolder::new(path.to_path_buf()));
        match &self.kind {
            EntryKind::Main { repo, .. } => there(repo.root().path()),
            EntryKind::Agent { worktree, .. } => there(worktree.at().path()),
            EntryKind::Adopted { session, .. } | EntryKind::Orphan { session } => {
                session.folder.clone()
            }
        }
    }

    pub fn is_main(&self) -> bool {
        matches!(self.kind, EntryKind::Main { .. })
    }

    /// The agent worktree this entry owns (and removing it would delete).
    pub fn worktree(&self) -> Option<&AgentWorktree> {
        match &self.kind {
            EntryKind::Agent { worktree, .. } => Some(worktree.at()),
            EntryKind::Adopted { session, .. } | EntryKind::Orphan { session } => {
                session.worktree()
            }
            EntryKind::Main { .. } => None,
        }
    }

    /// Where a session of this entry can start, whether or not it has one,
    /// or why there is nowhere.
    pub fn startable(&self) -> Result<Startable, Unstartable> {
        match &self.kind {
            EntryKind::Main { repo, .. } => Ok(Startable::main(repo.clone())),
            EntryKind::Agent { worktree, .. } => worktree.startable().map_err(Unstartable::Stuck),
            EntryKind::Adopted { session, .. } | EntryKind::Orphan { session } => {
                session.startable()
            }
        }
    }

    pub fn removable(&self) -> Option<Removable> {
        match self.worktree() {
            Some(worktree) => Some(Removable::Worktree(worktree.clone())),
            None => self.session().map(|s| Removable::Session(s.into())),
        }
    }

    pub fn state(&self) -> EntryState {
        let exited = match (self.presence(), self.startable()) {
            (Some(Presence::Live), _) => return EntryState::Live,
            (None, Ok(at)) => return EntryState::Idle(Ok(at)),
            (None, Err(Unstartable::Stuck(why))) => return EntryState::Idle(Err(why)),
            (Some(Presence::Exited), Ok(at)) => Ok(Revival::Restart(at)),
            (Some(Presence::Exited), Err(Unstartable::Stuck(why))) => Err(why),
            (_, Err(Unstartable::NotOurs)) => Ok(Revival::Resurrect),
        };
        EntryState::Exited(exited)
    }

    /// The main checkout reads best as its branch. Everything else by name.
    pub fn label(&self) -> &str {
        match &self.kind {
            EntryKind::Main {
                head: Head::Branch(branch),
                ..
            } => branch.as_str(),
            _ => self.name.as_str(),
        }
    }

    /// Pinned first (in pin order), then the main checkout, then live,
    /// exited and idle entries, then by name.
    fn sort_key(&self) -> (bool, Option<Pin>, bool, u8, String) {
        let state = match self.presence() {
            Some(Presence::Live) => 0,
            Some(Presence::Exited) => 1,
            None => 2,
        };
        (
            self.pin.is_none(),
            self.pin,
            !self.is_main(),
            state,
            self.name.as_str().to_lowercase(),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RepoKey {
    Root(RepoRoot),
    /// A session that doesn't belong to any repo we know of.
    Orphan(SessionName),
}

impl RepoKey {
    pub fn name(&self) -> Cow<'_, str> {
        match self {
            Self::Root(root) => root.name(),
            Self::Orphan(name) => Cow::Borrowed(name.as_str()),
        }
    }

    pub fn root(&self) -> Option<&RepoRoot> {
        match self {
            Self::Root(root) => Some(root),
            Self::Orphan(_) => None,
        }
    }

    fn rank(&self) -> (String, u8, &Path, &str) {
        match self {
            Self::Root(root) => (root.name().to_lowercase(), 0, root.path(), ""),
            Self::Orphan(name) => (
                name.as_str().to_lowercase(),
                1,
                Path::new(""),
                name.as_str(),
            ),
        }
    }
}

impl Ord for RepoKey {
    fn cmp(&self, other: &Self) -> Ordering {
        self.rank().cmp(&other.rank())
    }
}

impl PartialOrd for RepoKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    pub live: usize,
    pub exited: usize,
    pub idle: usize,
}

/// A repo and its entries. Never empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    key: RepoKey,
    entries: Vec<Entry>,
}

impl Repo {
    pub(crate) fn new(key: RepoKey, mut entries: Vec<Entry>) -> Option<Self> {
        if entries.is_empty() {
            return None;
        }
        entries.sort_by_cached_key(Entry::sort_key);
        Some(Self { key, entries })
    }

    pub fn key(&self) -> &RepoKey {
        &self.key
    }

    pub fn name(&self) -> Cow<'_, str> {
        self.key.name()
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn first(&self) -> &Entry {
        &self.entries[0]
    }

    pub fn entry(&self, name: &SessionName) -> Option<&Entry> {
        self.entries.iter().find(|e| &e.name == name)
    }

    pub fn counts(&self) -> Counts {
        self.entries.iter().fold(Counts::default(), |mut c, e| {
            match e.presence() {
                Some(Presence::Live) => c.live += 1,
                Some(Presence::Exited) => c.exited += 1,
                None => c.idle += 1,
            }
            c
        })
    }
}

/// Every repo and entry, sorted. Repo keys and session names are unique.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    repos: Vec<Repo>,
}

impl Snapshot {
    pub(crate) fn new(mut repos: Vec<Repo>) -> Self {
        repos.sort_by(|a, b| a.key.cmp(&b.key));
        Self { repos }
    }

    pub fn repos(&self) -> &[Repo] {
        &self.repos
    }

    pub fn is_empty(&self) -> bool {
        self.repos.is_empty()
    }

    pub fn repo(&self, key: &RepoKey) -> Option<&Repo> {
        self.repos.iter().find(|r| &r.key == key)
    }

    pub fn entries(&self) -> impl Iterator<Item = (&Repo, &Entry)> {
        self.repos
            .iter()
            .flat_map(|r| r.entries.iter().map(move |e| (r, e)))
    }

    pub fn entry(&self, name: &SessionName) -> Option<(&Repo, &Entry)> {
        self.entries().find(|(_, e)| &e.name == name)
    }

    /// Pinned entries in pin order.
    pub fn pinned(&self) -> Vec<(&Repo, &Entry)> {
        let mut pinned: Vec<_> = self.entries().filter(|(_, e)| e.pin.is_some()).collect();
        pinned.sort_by_key(|(_, e)| e.pin);
        pinned
    }

    pub fn slot(&self, slot: Slot) -> Option<(&Repo, &Entry)> {
        self.entries()
            .find(|(_, e)| e.pin.and_then(Pin::slot) == Some(slot))
    }

    /// The deepest entry whose checkout contains `dir`, a checkout's own before
    /// another in it. A session in no repo is passed over when `dir` is in one
    /// and isn't that session's own folder.
    pub fn containing(&self, dir: &StartDir) -> Option<(&Repo, &Entry)> {
        let depth = |entry: &Entry| {
            let own = match entry.kind() {
                EntryKind::Main { .. } | EntryKind::Agent { .. } => true,
                EntryKind::Orphan { .. }
                    if dir.repo.is_some() && entry.path() != Some(dir.path.as_path()) =>
                {
                    return None;
                }
                EntryKind::Adopted { .. } | EntryKind::Orphan { .. } => false,
            };
            let path = entry.path().filter(|path| dir.path.starts_with(path))?;
            Some((path.components().count(), own))
        };
        self.entries()
            .filter_map(|(repo, entry)| Some((depth(entry)?, (repo, entry))))
            .max_by_key(|(depth, _)| *depth)
            .map(|(_, found)| found)
    }
}

/// The directory a frontend was started in, and the repo git finds it in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartDir {
    pub path: PathBuf,
    pub repo: Option<RepoRoot>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_are_one_through_nine() {
        assert!(Slot::new(0).is_none());
        assert!(Slot::new(10).is_none());
        assert_eq!(Pin(0).slot(), Slot::new(1));
        assert_eq!(Pin(8).slot(), Slot::new(9));
        assert!(Pin(9).slot().is_none());
    }

    #[test]
    fn orphan_keys_differing_only_in_case_are_ordered_not_equal() {
        let a = RepoKey::Orphan("Api".parse().expect("parses"));
        let b = RepoKey::Orphan("api".parse().expect("parses"));
        assert_ne!(a.cmp(&b), Ordering::Equal);
    }
}
