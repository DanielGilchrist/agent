use std::borrow::Cow;
use std::cmp::{Ordering, Reverse};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::names::{
    BranchName, GivenTitle, HarnessId, HostName, NameError, NameLimit, SessionName, Title,
};
use crate::paths::{AgentDir, AgentWorktree, OwnFolder, RepoRoot};
use crate::sessions::{Identity, SessionInfo};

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
        /// Of the conversation it is in, once its harness gives one.
        given: Option<GivenTitle>,
        session: Option<SessionInfo>,
    },
    /// An agent worktree, named after its directory.
    Agent {
        worktree: Hosting<AgentWorktree>,
        head: Head,
        session: Option<SessionInfo>,
    },
    /// A session with its own name whose terminal is inside a known checkout.
    Adopted {
        checkout: Checkout,
        head: Head,
        session: SessionInfo,
    },
    /// A session inside no repo we know of.
    Orphan { session: SessionInfo },
    /// An agent with no repo, named after the folder it works in.
    NoRepo {
        folder: Hosting<OwnFolder>,
        about: OneOff,
        session: Option<SessionInfo>,
    },
}

/// What is known of an agent with no repo beyond where it works.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OneOff {
    /// When its folder was made. Not every filesystem keeps that.
    pub made: Option<SystemTime>,
    /// `None` when its record is lost or has no task.
    pub typed: Option<Title>,
    /// Of the conversation it is in, once its harness gives one.
    pub given: Option<GivenTitle>,
}

impl OneOff {
    fn title(&self) -> Option<&Title> {
        let given = self.given.as_ref().map(GivenTitle::title);
        given.or(self.typed.as_ref())
    }

    /// What was typed, when it goes by another title.
    pub fn typed_beside(&self) -> Option<&Title> {
        self.given.as_ref().and(self.typed.as_ref())
    }
}

/// An agent's directory and the session name the host takes for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hosted<D> {
    at: D,
    host: HostName,
}

pub type HostedWorktree = Hosted<AgentWorktree>;
pub type HostedFolder = Hosted<OwnFolder>;

impl<D: AgentDir> Hosted<D> {
    pub fn admit(limit: NameLimit, at: D) -> Result<Self, NameError> {
        let host = limit.admit(at.agent().session())?;
        Ok(Self { at, host })
    }

    pub fn at(&self) -> &D {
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

/// An agent's directory, hosted unless its name is over the host's limit. One
/// that isn't can't be started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hosting<D> {
    Hosted(Hosted<D>),
    Unhosted { at: D, why: NameError },
}

impl<D: AgentDir + Clone> Hosting<D> {
    pub fn admit(limit: NameLimit, at: D) -> Self {
        match Hosted::admit(limit, at.clone()) {
            Ok(hosted) => Self::Hosted(hosted),
            Err(why) => Self::Unhosted { at, why },
        }
    }

    pub fn at(&self) -> &D {
        match self {
            Self::Hosted(hosted) => hosted.at(),
            Self::Unhosted { at, .. } => at,
        }
    }

    pub(crate) fn startable(&self) -> Result<Startable, NameError>
    where
        Startable: From<Hosted<D>>,
    {
        match self {
            Self::Hosted(hosted) => Ok(hosted.clone().into()),
            Self::Unhosted { why, .. } => Err(why.clone()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Start {
    Main(HostedRepo),
    Agent(HostedWorktree),
    NoRepo(HostedFolder),
}

/// Somewhere a new session can be started: an idle main checkout, agent
/// worktree or folder, with the session name that place implies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Startable(Start);

/// Why an entry has nowhere to start a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unstartable {
    /// A session agent didn't start, in a checkout it doesn't own.
    NotOurs,
    /// The session host can't take the agent's name.
    Unhosted(NameError),
}

/// An entry's session, or where one can start when there's none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryState {
    Live,
    /// Dead but resurrectable.
    Exited(Revival),
    Idle(Startable),
    /// An agent whose name the session host can't take.
    Unhostable(NameError),
}

/// How an exited session comes back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Revival {
    /// One of our checkouts: start it again through `agent exec`, which
    /// resumes the conversation with today's launch (hooks included),
    /// whatever command the session host cached for it.
    Restart(Startable),
    /// A session we don't own the checkout of: the session host replays its
    /// cached command.
    Resurrect,
}

impl From<HostedWorktree> for Startable {
    fn from(worktree: HostedWorktree) -> Self {
        Self(Start::Agent(worktree))
    }
}

impl From<HostedFolder> for Startable {
    fn from(folder: HostedFolder) -> Self {
        Self(Start::NoRepo(folder))
    }
}

impl Startable {
    /// A repo's main checkout, in a session named after the repo.
    pub fn main(repo: HostedRepo) -> Self {
        Self(Start::Main(repo))
    }

    pub fn host_name(&self) -> &HostName {
        match &self.0 {
            Start::NoRepo(folder) => folder.host(),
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
            Start::NoRepo(folder) => folder.at().path(),
        }
    }

    pub fn has_repo(&self) -> bool {
        !matches!(self.0, Start::NoRepo(_))
    }

    pub(crate) fn site(&self) -> crate::tenancy::Site {
        match &self.0 {
            Start::Main(repo) => crate::tenancy::Site::Main(repo.clone()),
            Start::Agent(worktree) => crate::tenancy::Site::Agent(worktree.at().clone()),
            Start::NoRepo(folder) => crate::tenancy::Site::NoRepo(folder.at().clone()),
        }
    }
}

/// What removing an entry would act on, decided from the entry itself so a
/// same-named agent in another repo can't be hit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Removable {
    Worktree(AgentWorktree),
    Folder(OwnFolder),
    /// A session with no agent worktree (a main checkout, an adopted or
    /// orphan session): only the session goes.
    Session(ListedSession),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unremovable {
    /// A main checkout with no session.
    NothingThere,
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

/// What the user knows an entry by. Commands take its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Called<'a> {
    Name(&'a SessionName),
    /// What was typed to start it, or what its harness calls it. It can be far
    /// longer than a name.
    Title(&'a Title),
}

impl<'a> Called<'a> {
    pub fn as_str(self) -> &'a str {
        match self {
            Self::Name(name) => name.as_str(),
            Self::Title(title) => title.as_str(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    name: SessionName,
    kind: EntryKind,
    pin: Option<Pin>,
    harness: Option<HarnessId>,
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
    Caller,
    Kill(Running),
    /// It isn't running, or isn't to be stopped.
    Nothing,
}

impl ToStop {
    pub(crate) fn of(session: &SessionInfo, own: Option<&SessionName>) -> Self {
        match session.status.presence() {
            _ if own == Some(&session.name) => Self::Caller,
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
            ToStop::Caller | ToStop::Nothing => None,
        }
    }

    pub(crate) fn new(name: SessionName, kind: EntryKind) -> Self {
        Self {
            name,
            kind,
            pin: None,
            harness: None,
        }
    }

    pub fn harness(&self) -> Option<&HarnessId> {
        self.harness.as_ref()
    }

    pub(crate) fn set_harness(&mut self, harness: HarnessId) {
        self.harness = Some(harness);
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
            EntryKind::Main { session, .. }
            | EntryKind::Agent { session, .. }
            | EntryKind::NoRepo { session, .. } => session.as_ref(),
            EntryKind::Adopted { session, .. } | EntryKind::Orphan { session } => Some(session),
        }
    }

    pub fn head(&self) -> Option<&Head> {
        match &self.kind {
            EntryKind::Main { head, .. }
            | EntryKind::Agent { head, .. }
            | EntryKind::Adopted { head, .. } => Some(head),
            EntryKind::Orphan { .. } | EntryKind::NoRepo { .. } => None,
        }
    }

    pub fn checkout(&self) -> Option<Checkout> {
        match &self.kind {
            EntryKind::Main { repo, .. } => Some(Checkout::Main(repo.root().clone())),
            EntryKind::Agent { worktree, .. } => Some(Checkout::Agent(worktree.at().clone())),
            EntryKind::Adopted { checkout, .. } => Some(checkout.clone()),
            EntryKind::Orphan { .. } | EntryKind::NoRepo { .. } => None,
        }
    }

    pub fn path(&self) -> Option<&Path> {
        match &self.kind {
            EntryKind::Main { repo, .. } => Some(repo.root().path()),
            EntryKind::Agent { worktree, .. } => Some(worktree.at().path()),
            EntryKind::Adopted { checkout, .. } => Some(checkout.path()),
            EntryKind::Orphan { session } => session.cwd(),
            EntryKind::NoRepo { folder, .. } => Some(folder.at().path()),
        }
    }

    pub fn is_main(&self) -> bool {
        matches!(self.kind, EntryKind::Main { .. })
    }

    /// The title to show beside its name. A main checkout's only says where it
    /// is.
    pub fn title_beside(&self) -> Option<&Title> {
        match &self.kind {
            EntryKind::Main { given, .. } => given.as_ref().map(GivenTitle::title),
            EntryKind::Agent { .. }
            | EntryKind::Adopted { .. }
            | EntryKind::Orphan { .. }
            | EntryKind::NoRepo { .. } => None,
        }
    }

    /// Whether the title of its conversation is shown, as its name with no repo
    /// or beside it.
    pub fn shows_its_title(&self) -> bool {
        match &self.kind {
            EntryKind::Main { .. } | EntryKind::NoRepo { .. } => true,
            EntryKind::Agent { .. } | EntryKind::Adopted { .. } | EntryKind::Orphan { .. } => false,
        }
    }

    /// The agent worktree this entry owns (and removing it would delete).
    pub fn worktree(&self) -> Option<&AgentWorktree> {
        match &self.kind {
            EntryKind::Agent { worktree, .. } => Some(worktree.at()),
            EntryKind::Main { .. }
            | EntryKind::Adopted { .. }
            | EntryKind::Orphan { .. }
            | EntryKind::NoRepo { .. } => None,
        }
    }

    /// Where a session of this entry can start, whether or not it has one,
    /// or why there is nowhere.
    pub fn startable(&self) -> Result<Startable, Unstartable> {
        match &self.kind {
            EntryKind::Main { repo, .. } => Ok(Startable::main(repo.clone())),
            EntryKind::Agent { worktree, .. } => {
                worktree.startable().map_err(Unstartable::Unhosted)
            }
            EntryKind::NoRepo { folder, .. } => folder.startable().map_err(Unstartable::Unhosted),
            EntryKind::Adopted { .. } | EntryKind::Orphan { .. } => Err(Unstartable::NotOurs),
        }
    }

    pub fn removable(&self) -> Result<Removable, Unremovable> {
        match &self.kind {
            EntryKind::Agent { worktree, .. } => Ok(Removable::Worktree(worktree.at().clone())),
            EntryKind::Main { session, .. } => session
                .as_ref()
                .map(|session| Removable::Session(session.into()))
                .ok_or(Unremovable::NothingThere),
            EntryKind::Adopted { session, .. } | EntryKind::Orphan { session } => {
                Ok(Removable::Session(session.into()))
            }
            EntryKind::NoRepo { folder, .. } => Ok(Removable::Folder(folder.at().clone())),
        }
    }

    /// Its session, or where one can start when there's none.
    pub fn state(&self) -> EntryState {
        if self.presence() == Some(Presence::Live) {
            return EntryState::Live;
        }
        match (self.startable(), self.session()) {
            (Ok(at), Some(_)) => EntryState::Exited(Revival::Restart(at)),
            (Ok(at), None) => EntryState::Idle(at),
            (Err(Unstartable::Unhosted(why)), _) => EntryState::Unhostable(why),
            (Err(Unstartable::NotOurs), _) => EntryState::Exited(Revival::Resurrect),
        }
    }

    pub fn called(&self) -> Called<'_> {
        let title = match &self.kind {
            EntryKind::NoRepo { about, .. } => about.title(),
            EntryKind::Main { .. }
            | EntryKind::Agent { .. }
            | EntryKind::Adopted { .. }
            | EntryKind::Orphan { .. } => None,
        };
        title.map_or(Called::Name(&self.name), Called::Title)
    }

    /// The main checkout reads best as its branch.
    pub fn label(&self) -> &str {
        match self.head() {
            Some(Head::Branch(branch)) if self.is_main() => branch.as_str(),
            Some(Head::Branch(_) | Head::Detached) | None => self.called().as_str(),
        }
    }

    /// Pinned first (in pin order), then the main checkout, then live,
    /// exited and idle entries, then by name. Agents with no repo are newest
    /// first whatever their state, then those whose folder's age isn't known.
    fn sort_key(
        &self,
    ) -> (
        bool,
        Option<Pin>,
        bool,
        u8,
        Reverse<Option<SystemTime>>,
        String,
    ) {
        let (state, made) = match (&self.kind, self.presence()) {
            (EntryKind::NoRepo { about, .. }, _) => (0, about.made),
            (_, Some(Presence::Live)) => (0, None),
            (_, Some(Presence::Exited)) => (1, None),
            (_, None) => (2, None),
        };
        (
            self.pin.is_none(),
            self.pin,
            !self.is_main(),
            state,
            Reverse(made),
            self.name.as_str().to_lowercase(),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RepoKey {
    Root(RepoRoot),
    /// A session that doesn't belong to any repo we know of.
    Orphan(SessionName),
    /// Every agent with no repo.
    NoRepo,
}

/// What a TUI can close to its heading. A session in no repo we know of is
/// always a row of its own, so it is never one.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Group {
    Repo(RepoRoot),
    OneOffs,
}

impl RepoKey {
    pub fn group(&self) -> Option<Group> {
        match self {
            Self::Root(root) => Some(Group::Repo(root.clone())),
            Self::NoRepo => Some(Group::OneOffs),
            Self::Orphan(_) => None,
        }
    }

    /// `None` for the agents with no repo.
    pub fn name(&self) -> Option<Cow<'_, str>> {
        match self {
            Self::Root(root) => Some(root.name()),
            Self::Orphan(name) => Some(Cow::Borrowed(name.as_str())),
            Self::NoRepo => None,
        }
    }

    pub fn root(&self) -> Option<&RepoRoot> {
        match self {
            Self::Root(root) => Some(root),
            Self::Orphan(_) | Self::NoRepo => None,
        }
    }

    fn rank(&self) -> (u8, String, u8, &Path, &str) {
        match self {
            Self::Root(root) => (0, root.name().to_lowercase(), 0, root.path(), ""),
            Self::NoRepo => (1, String::new(), 0, Path::new(""), ""),
            Self::Orphan(name) => (
                0,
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

/// A repo, or another group of entries, and those in it. Never empty.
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

    pub fn name(&self) -> Option<Cow<'_, str>> {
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
    usual_parent: Option<PathBuf>,
}

impl Snapshot {
    pub(crate) fn new(mut repos: Vec<Repo>) -> Self {
        repos.sort_by(|a, b| a.key.cmp(&b.key));
        Self {
            repos,
            usual_parent: None,
        }
    }

    /// Carries where [`crate::ops::usual_parent`] puts a repo given by name
    /// alone, which takes the disk to work out.
    #[must_use]
    pub fn with_usual_parent(mut self, usual_parent: Option<PathBuf>) -> Self {
        self.usual_parent = usual_parent;
        self
    }

    pub fn usual_parent(&self) -> Option<&Path> {
        self.usual_parent.as_deref()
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

    /// The entry of an agent called `name`, ignoring case, as a new one's name
    /// is compared.
    pub fn namesake(&self, name: &str) -> Option<&Entry> {
        let mut entries = self.entries().map(|(_, entry)| entry);
        entries.find(|entry| crate::names::same_ignoring_case(entry.name.as_str(), name))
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

    /// The deepest entry whose checkout contains `path`.
    pub fn containing(&self, path: &Path) -> Option<(&Repo, &Entry)> {
        self.entries()
            .filter(|(_, e)| e.path().is_some_and(|p| path.starts_with(p)))
            .max_by_key(|(_, e)| e.path().map_or(0, |p| p.as_os_str().len()))
    }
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

    #[test]
    fn agents_with_no_repo_come_after_every_repo_and_orphan() {
        let zoo = RepoKey::Root(RepoRoot::new("/src/zoo".into()).expect("absolute"));
        let zzz = RepoKey::Orphan("zzz".parse().expect("parses"));
        assert!(RepoKey::NoRepo > zoo && RepoKey::NoRepo > zzz);
    }
}
