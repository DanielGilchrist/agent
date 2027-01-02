use std::cmp::Ordering;
use std::collections::hash_map::{self, HashMap};
use std::collections::{BTreeSet, HashSet, VecDeque};
use std::fmt;
use std::fs::DirEntry;
use std::io;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use crate::branches::RepoWorktrees;
use crate::conversation;
use crate::model::{
    Checkout, Entry, EntryKind, Head, HostedRepo, Hosting, OneOff, Repo, RepoKey, Snapshot,
    Worktree,
};
use crate::names::{GivenTitle, HarnessId, NameError, NameLimit, SessionName, Title};
use crate::ops::Services;
use crate::paths::{
    AgentWorktree, Layout, OwnFolder, RepoRoot, Unlink, WorktreeState, is_hidden, normalise,
    resolved,
};
use crate::ports::{HostError, SessionHost, Store, Worktrees};
use crate::process::{CommandError, parallel_map};
use crate::record::AgentRecord;
use crate::sessions::SessionInfo;
use crate::tenancy::{self, Occupant, SessionListing, Site, Stray, Tenancy};

/// Something discovery skipped, without failing as a whole.
#[derive(Debug)]
pub enum Warning {
    Scan {
        root: PathBuf,
        error: io::Error,
    },
    Repo {
        path: PathBuf,
        error: CommandError,
    },
    /// A repo whose directory name isn't a usable session name.
    Unnamed {
        root: RepoRoot,
        error: NameError,
    },
    /// The checkout at `hidden` isn't shown because `name` belongs to
    /// `holder`: another checkout, or the directory the session with that
    /// name was launched in.
    NameClash {
        name: SessionName,
        hidden: PathBuf,
        holder: PathBuf,
    },
    /// A listed repo that isn't a git repo any more.
    NotARepo {
        path: PathBuf,
    },
    /// An agent worktree whose repo is gone, as when it moved.
    Orphaned {
        path: PathBuf,
    },
    /// A `[repos] dirs` entry, or a folder in one, that couldn't be read.
    Catalogue {
        dir: PathBuf,
        error: io::Error,
    },
    /// A `[repos] dirs` entry with more folders than are read.
    SearchCut {
        dir: PathBuf,
        read: usize,
    },
    /// A `[repos] dirs` entry that hasn't been searched in time.
    Slow {
        dir: PathBuf,
    },
}

impl Warning {
    /// Whether a repo that is `wanted` may be missing from what was found. A
    /// `listed` one says which it is by its path, even when that is gone, as
    /// on a volume that isn't mounted.
    pub(crate) fn may_hide(&self, listed: &[RepoRoot], wanted: impl Fn(&RepoRoot) -> bool) -> bool {
        match self {
            Self::Scan { .. } => true,
            Self::Repo { path, .. } | Self::NotARepo { path } => listed
                .iter()
                .find(|root| root.path() == path)
                .is_none_or(wanted),
            Self::Unnamed { .. }
            | Self::NameClash { .. }
            | Self::Orphaned { .. }
            | Self::Catalogue { .. }
            | Self::SearchCut { .. }
            | Self::Slow { .. } => false,
        }
    }

    /// Whether the warning means entries may be missing from the snapshot, or
    /// a repo a pin names from the catalogue. One in a folder that wasn't
    /// searched is as unknown as one in a source that couldn't be read.
    fn hides_agents(&self) -> bool {
        match self {
            Self::Scan { .. }
            | Self::Repo { .. }
            | Self::Unnamed { .. }
            | Self::NameClash { .. }
            | Self::NotARepo { .. }
            | Self::Orphaned { .. }
            | Self::SearchCut { .. }
            | Self::Slow { .. } => true,
            Self::Catalogue { error, .. } => error.kind() != io::ErrorKind::NotFound,
        }
    }
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Scan { root, error } => write!(f, "scanning {}: {error}", root.display()),
            Self::Repo { path, error } => write!(f, "{}: {error}", path.display()),
            Self::Unnamed { root, error } => {
                write!(f, "{} has no session: {error}", root.path().display())
            }
            Self::NameClash {
                name,
                hidden,
                holder,
            } => {
                write!(
                    f,
                    "{} is hidden: {name} is taken by {}",
                    hidden.display(),
                    holder.display()
                )
            }
            Self::NotARepo { path } => {
                write!(
                    f,
                    "{} isn't a git repo ({me} forget drops it)",
                    path.display(),
                    me = crate::command::name()
                )
            }
            Self::Orphaned { path } => {
                write!(f, "{} isn't in a git repo any more", path.display())
            }
            Self::Catalogue { dir, error } => {
                write!(f, "repos.dirs {}: {error}", dir.display())
            }
            Self::SearchCut { dir, read } => {
                write!(
                    f,
                    "repos.dirs {}: only {read} folders were searched",
                    dir.display()
                )
            }
            Self::Slow { dir } => {
                write!(f, "repos.dirs {}: still being searched", dir.display())
            }
        }
    }
}

/// The folder of an agent with no repo, and what else is known of it.
#[derive(Debug, Clone)]
pub struct SeenFolder {
    pub folder: OwnFolder,
    pub about: OneOff,
}

impl SeenFolder {
    fn look(store: &dyn Store, layout: &Layout, folder: OwnFolder) -> Self {
        let name = folder.name().session();
        let record = tenancy::shown_record(store, layout, &Site::NoRepo(folder.clone()));
        let metadata = std::fs::metadata(folder.path());
        let about = OneOff {
            made: metadata.and_then(|folder| folder.created()).ok(),
            typed: record
                .as_ref()
                .and_then(AgentRecord::task)
                .and_then(Title::of),
            given: record
                .as_ref()
                .and_then(|record| conversation::title(store, &name, record)),
        };
        Self { folder, about }
    }
}

/// What the record kept under a site's name says about its harness and home.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeenRecord {
    Own(HarnessId),
    Unplaced(HarnessId),
}

impl SeenRecord {
    pub fn harness(&self) -> &HarnessId {
        match self {
            Self::Own(id) | Self::Unplaced(id) => id,
        }
    }

    fn is_own(&self) -> bool {
        matches!(self, Self::Own(_))
    }
}

/// Everything discovery saw, before it's joined into a [`Snapshot`].
#[derive(Debug)]
#[cfg_attr(any(test, feature = "testing"), derive(Default))]
pub struct Observation {
    pub sessions: SessionListing,
    pub repos: Vec<(RepoRoot, RepoWorktrees)>,
    pub folders: Vec<SeenFolder>,
    /// What the conversations of main checkouts are called.
    pub titles: HashMap<SessionName, GivenTitle>,
    /// Records belonging to each checkout or folder path.
    pub recorded: HashMap<PathBuf, SeenRecord>,
    pub warnings: Vec<Warning>,
}

impl Observation {
    /// Every main checkout and agent worktree, repo by repo.
    fn in_repos(
        &self,
        layout: &Layout,
        limit: NameLimit,
        warnings: &mut Vec<Warning>,
    ) -> Vec<Found<'_>> {
        self.repos
            .iter()
            .flat_map(|(root, worktrees)| in_repo(layout, limit, root, worktrees, warnings))
            .collect()
    }
}

/// The path of the first checkout that wants `name`. Asks git about every
/// repo, and reads no agent's record.
pub(crate) fn checkout_named(
    svc: Services<'_>,
    listed: &[RepoRoot],
    name: &SessionName,
) -> Result<Option<PathBuf>, HostError> {
    let seen = observe_repos(svc.vcs, svc.host, svc.layout, listed)?;
    let limit = svc.host.name_limit();
    let found = seen
        .repos
        .iter()
        .flat_map(|(root, worktrees)| in_repo(svc.layout, limit, root, worktrees, &mut Vec::new()))
        .map(|found| found.site())
        .find(|site| site.name() == *name);
    Ok(found.map(|site| site.path().to_path_buf()))
}

/// Where a candidate path came from, which decides what not being in a
/// repo means for it. Listed sorts first, so a path that's both keeps its
/// warning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Candidate {
    /// A listed repo: not in a repo any more is worth a warning.
    Listed,
    /// An agent worktree on disk: not in a repo means its repo is gone.
    Worktree,
    /// A session's cwd: not in a repo is normal.
    Seen,
}

/// `listed` are repos the user keeps in the list whether or not anything
/// runs in them. One that isn't a repo any more is a warning, not an error.
pub fn observe(
    vcs: &dyn Worktrees,
    host: &dyn SessionHost,
    store: &dyn Store,
    layout: &Layout,
    listed: &[RepoRoot],
) -> Result<Observation, HostError> {
    let ObservedRepos {
        sessions,
        repos,
        mut warnings,
    } = observe_repos(vcs, host, layout, listed)?;
    let folders = own_folders(layout).unwrap_or_else(|warning| {
        warnings.push(warning);
        Vec::new()
    });
    let limit = host.name_limit();
    let titles = repos
        .iter()
        .filter_map(|(root, _)| HostedRepo::admit(limit, root.clone()).ok())
        .filter_map(|repo| {
            let site = Site::Main(repo);
            let record = tenancy::shown_record(store, layout, &site)?;
            let name = site.name();
            let title = conversation::title(store, &name, &record)?;
            Some((name, title))
        })
        .collect();
    let mut seen = Observation {
        sessions,
        titles,
        repos,
        folders: folders
            .into_iter()
            .map(|folder| SeenFolder::look(store, layout, folder))
            .collect(),
        recorded: HashMap::new(),
        warnings,
    };
    let in_repos = seen.in_repos(layout, limit, &mut Vec::new());
    let folders = seen.folders.iter().map(|seen| seen.folder.clone());
    let sites = in_repos.iter().map(Found::site);
    let sites: Vec<Site> = sites.chain(folders.map(Site::NoRepo)).collect();
    seen.recorded = sites
        .into_iter()
        .filter_map(|site| {
            let seen = tenancy::seen_record(store, layout, &site)?;
            Some((site.path().to_path_buf(), seen))
        })
        .collect();
    Ok(seen)
}

struct ObservedRepos {
    sessions: SessionListing,
    repos: Vec<(RepoRoot, RepoWorktrees)>,
    warnings: Vec<Warning>,
}

fn observe_repos(
    vcs: &dyn Worktrees,
    host: &dyn SessionHost,
    layout: &Layout,
    listed: &[RepoRoot],
) -> Result<ObservedRepos, HostError> {
    let sessions = SessionListing::look(host, layout)?;
    let (roots, mut warnings) = roots(vcs, &sessions, layout, listed);
    let mut repos = Vec::new();
    for (root, result) in roots.iter().zip(parallel_map(&roots, |r| vcs.worktrees(r))) {
        match result {
            Ok(worktrees) => repos.push((root.clone(), worktrees)),
            Err(error) => warnings.push(Warning::Repo {
                path: root.path().to_path_buf(),
                error,
            }),
        }
    }
    Ok(ObservedRepos {
        sessions,
        repos,
        warnings,
    })
}

pub(crate) fn own_folders(layout: &Layout) -> Result<Vec<OwnFolder>, Warning> {
    layout.own_folders().map_err(|error| Warning::Scan {
        root: layout.own_folders_dir(),
        error,
    })
}

/// The repo `dir` is in. What an agent with no repo made in its folder is
/// none, even when `dir` only links to it.
pub(crate) fn repo_of(
    vcs: &dyn Worktrees,
    layout: &Layout,
    dir: &Path,
) -> Result<Option<RepoRoot>, CommandError> {
    let Some(dir) = layout.searchable(dir) else {
        return Ok(None);
    };
    let repo = vcs.repo_of(dir)?;
    Ok(repo.filter(|root| !layout.among_own_folders(root.path())))
}

/// The repo of every session, agent worktree and `listed` repo.
pub(crate) fn roots(
    vcs: &dyn Worktrees,
    sessions: &SessionListing,
    layout: &Layout,
    listed: &[RepoRoot],
) -> (Vec<RepoRoot>, Vec<Warning>) {
    let mut warnings = Vec::new();
    let mut candidates: Vec<(PathBuf, Candidate)> = sessions
        .dirs()
        .map(|dir| (dir.to_path_buf(), Candidate::Seen))
        .collect();
    match layout.scan() {
        Ok(worktrees) => candidates.extend(
            worktrees
                .iter()
                .map(|wt| (wt.path().to_path_buf(), Candidate::Worktree)),
        ),
        Err(error) => warnings.push(Warning::Scan {
            root: layout.root().to_path_buf(),
            error,
        }),
    }
    candidates.extend(
        listed
            .iter()
            .map(|root| (root.path().to_path_buf(), Candidate::Listed)),
    );
    candidates.sort();
    candidates.dedup_by(|a, b| a.0 == b.0);

    let paths: Vec<PathBuf> = candidates.iter().map(|(p, _)| p.clone()).collect();
    let mut roots = BTreeSet::new();
    for ((path, candidate), result) in candidates
        .iter()
        .zip(parallel_map(&paths, |p| repo_of(vcs, layout, p)))
    {
        match (result, candidate) {
            (Ok(Some(root)), _) => {
                roots.insert(root);
            }
            (Ok(None), Candidate::Worktree) => {
                let leftover = matches!(
                    layout.worktree_at(path).map(|wt| wt.state()),
                    Some(WorktreeState::Unlinked(Unlink::RepoReachable))
                );
                if !leftover {
                    warnings.push(Warning::Orphaned { path: path.clone() });
                }
            }
            (Ok(None), Candidate::Seen) => {}
            (Ok(None), Candidate::Listed) => {
                warnings.push(Warning::NotARepo { path: path.clone() });
            }
            (Err(error), _) => warnings.push(Warning::Repo {
                path: path.clone(),
                error,
            }),
        }
    }

    (roots.into_iter().collect(), warnings)
}

/// How far below a source its repos can be.
const LEVELS: usize = 4;

/// The most folders read for one source. The search runs on every refresh,
/// so a source as wide as a home directory has to end somewhere.
const MOST_READ: usize = 2_000;

/// The repos the pickers offer beyond the snapshot: each of `dirs` is a repo
/// itself (it has a `.git` directory) or is searched up to [`LEVELS`] down, so
/// `~/repos` lists every clone in it. Nothing runs git: a `.git` directory is enough to offer it, and the repo is checked
/// when it's picked. Paths are canonical, as git reports main checkouts,
/// so a found repo matches its listing. Linked worktrees (a `.git` file)
/// are left out, since they'd list under another name, and so is all a source
/// holds of the agent worktrees root.
#[derive(Debug, Default)]
pub struct Catalogue {
    pub searched: Vec<Searched>,
    pub warnings: Vec<Warning>,
}

impl Catalogue {
    pub fn repos(&self) -> Vec<&RepoRoot> {
        by_name(&self.searched)
    }
}

/// What an entry of `[repos] dirs` was found to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Searched {
    Repo(RepoRoot),
    Folder(SearchedFolder),
}

impl Searched {
    pub fn repos(&self) -> &[RepoRoot] {
        match self {
            Self::Repo(repo) => std::slice::from_ref(repo),
            Self::Folder(folder) => &folder.repos,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchedFolder {
    dir: PathBuf,
    real: PathBuf,
    repos: Vec<RepoRoot>,
}

impl SearchedFolder {
    /// `real` is `dir` with its links followed.
    pub fn new(dir: PathBuf, real: PathBuf, repos: impl IntoIterator<Item = RepoRoot>) -> Self {
        let mut folder = Self {
            dir,
            real,
            repos: Vec::new(),
        };
        folder.add(repos);
        folder
    }

    pub fn add(&mut self, repos: impl IntoIterator<Item = RepoRoot>) {
        self.repos.extend(repos);
        self.repos.sort_by(name_order);
        self.repos.dedup();
    }

    /// As the config has it, with its links not followed.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Where the paths of its repos start, but for those behind a link in it.
    pub fn real(&self) -> &Path {
        &self.real
    }

    /// By name, each once.
    pub fn repos(&self) -> &[RepoRoot] {
        &self.repos
    }
}

pub fn catalogue(dirs: &[PathBuf], layout: &Layout) -> Catalogue {
    let mut found = Catalogue::default();
    for dir in dirs {
        let search = Search::of(dir, layout, MOST_READ);
        found.searched.extend(search.searched);
        found.warnings.extend(search.warnings);
    }
    found
}

/// Every repo that was found, each once also when several entries gave it.
pub fn by_name(searched: &[Searched]) -> Vec<&RepoRoot> {
    let mut repos: Vec<_> = searched.iter().flat_map(Searched::repos).collect();
    repos.sort_by(|a, b| name_order(a, b));
    repos.dedup();
    repos
}

fn name_order(a: &RepoRoot, b: &RepoRoot) -> Ordering {
    a.name().cmp(&b.name()).then_with(|| a.cmp(b))
}

/// What looking through one source found.
#[derive(Default)]
struct Search {
    /// None for a source that can't be reached.
    searched: Option<Searched>,
    /// The real paths of the source and the folders reached from it.
    reached: HashSet<PathBuf>,
    warnings: Vec<Warning>,
}

impl Search {
    /// The nearest folders are read first, so what `most_read` leaves out is
    /// the deepest. None is read twice.
    fn of(dir: &Path, layout: &Layout, most_read: usize) -> Self {
        let unreadable = |dir: &Path, error| Warning::Catalogue {
            dir: dir.to_path_buf(),
            error,
        };
        let source = match dir.canonicalize() {
            Ok(real) => real,
            Err(error) => {
                return Self {
                    warnings: vec![unreadable(dir, error)],
                    ..Self::default()
                };
            }
        };
        let mut repos = Vec::new();
        let mut reached = HashSet::from([source.clone()]);
        let mut waiting = VecDeque::from([(source.clone(), 0)]);
        let mut read = 0;
        let mut cut = None;
        // One is enough to say that some of the source wasn't searched. A home
        // directory can have dozens.
        let mut unread = None;
        while let Some((at, depth)) = waiting.pop_front() {
            if layout.among_own_folders(&at) || depth > 0 && at.starts_with(layout.root()) {
                continue;
            }
            let git = at.join(".git");
            if git.is_dir() {
                let repo = RepoRoot::new(at).ok();
                if depth == 0 {
                    return Self {
                        searched: repo.map(Searched::Repo),
                        reached,
                        warnings: Vec::new(),
                    };
                }
                repos.extend(repo);
                continue;
            }
            if depth == LEVELS || depth > 0 && git.symlink_metadata().is_ok() {
                continue;
            }
            if read == most_read {
                cut = Some(Warning::SearchCut {
                    dir: dir.to_path_buf(),
                    read,
                });
                continue;
            }
            read += 1;
            let mut failed = |error: io::Error| {
                if error.kind() != io::ErrorKind::NotFound {
                    let named = if at == source { dir } else { &at };
                    unread.get_or_insert_with(|| unreadable(named, error));
                }
            };
            let mut inside = Vec::new();
            match std::fs::read_dir(&at) {
                Ok(entries) => {
                    for entry in entries {
                        match entry {
                            Ok(entry) => inside.extend(folder_to_search(&entry, &source, depth)),
                            Err(error) => failed(error),
                        }
                    }
                }
                Err(error) => failed(error),
            }
            inside.sort();
            for folder in inside {
                if reached.insert(folder.clone()) {
                    waiting.push_back((folder, depth + 1));
                }
            }
        }
        let folder = SearchedFolder::new(dir.to_path_buf(), source, repos);
        Self {
            searched: Some(Searched::Folder(folder)),
            reached,
            warnings: unread.into_iter().chain(cut).collect(),
        }
    }
}

/// The real path of a folder found in one `depth` below `source`. A link
/// counts only directly in the source and when it doesn't lead back to what
/// holds it, as one in `/Volumes` does to `/`. A hidden folder counts only
/// there and when it is a repo.
fn folder_to_search(entry: &DirEntry, source: &Path, depth: usize) -> Option<PathBuf> {
    if is_hidden(&entry.file_name()) && (depth > 0 || !entry.path().join(".git").is_dir()) {
        return None;
    }
    let kind = entry.file_type().ok()?;
    if kind.is_dir() {
        Some(entry.path())
    } else if kind.is_symlink() && depth == 0 {
        let real = entry.path().canonicalize().ok()?;
        (real.is_dir() && !source.starts_with(&real)).then_some(real)
    } else {
        None
    }
}

/// What a path is as an entry of `[repos] dirs`.
#[derive(Debug)]
pub enum SourceKind {
    Repo(RepoRoot),
    Folder(RepoFolder),
    /// No repo was found, and this kept some of it from being searched.
    Unsearched(Warning),
    /// The home directory or one above it, which isn't searched: on macOS that
    /// asks the user for access to folders they didn't type.
    TooWide,
    /// No folder, one with no repo in it, or one where agents work.
    Neither,
}

impl SourceKind {
    /// Reads the disk as [`catalogue`] does, so it can be slow. `path` is
    /// absolute, and one that isn't is `Neither`.
    pub fn of(path: &Path, home: Option<&Path>, layout: &Layout) -> Self {
        if !path.is_absolute() {
            return Self::Neither;
        }
        let path = normalise(path);
        let real = match path.canonicalize() {
            Ok(real) => real,
            Err(error) => {
                return match error.kind() {
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => Self::Neither,
                    _ => Self::Unsearched(Warning::Catalogue { dir: path, error }),
                };
            }
        };
        if !real.is_dir() || layout.among_own_folders(&real) {
            return Self::Neither;
        }
        if real.join(".git").is_dir() {
            return RepoRoot::new(real).map_or(Self::Neither, Self::Repo);
        }
        if too_wide(&real, home) {
            return Self::TooWide;
        }
        let search = Search::of(&path, layout, MOST_READ);
        let warnings = search.warnings;
        let mut repos = search.searched.iter().flat_map(Searched::repos).cloned();
        match repos.next() {
            Some(first) => Self::Folder(RepoFolder {
                path,
                real,
                first,
                rest: repos.collect(),
                warnings,
            }),
            None => warnings
                .into_iter()
                .next()
                .map_or(Self::Neither, Self::Unsearched),
        }
    }
}

/// Whether `dir` is `home` or holds it, with links followed.
pub fn too_wide(dir: &Path, home: Option<&Path>) -> bool {
    let dir = resolved(dir);
    dir.parent().is_none() || home.is_some_and(|home| resolved(home).starts_with(dir))
}

/// A folder repos were found in, the only thing
/// [`add_source`](crate::config::add_source) saves. Only [`SourceKind::of`]
/// makes one.
#[derive(Debug)]
pub struct RepoFolder {
    path: PathBuf,
    real: PathBuf,
    first: RepoRoot,
    rest: Vec<RepoRoot>,
    warnings: Vec<Warning>,
}

impl RepoFolder {
    /// As it was typed, with its links not followed.
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn repos(&self) -> impl Iterator<Item = &RepoRoot> {
        std::iter::once(&self.first).chain(&self.rest)
    }

    pub fn count(&self) -> NonZeroUsize {
        NonZeroUsize::MIN.saturating_add(self.rest.len())
    }

    /// As it is found once it is an entry of the config.
    pub fn searched(&self) -> SearchedFolder {
        SearchedFolder::new(self.path.clone(), self.real.clone(), self.repos().cloned())
    }

    /// What kept some of it from being searched, so it may hold more repos.
    pub fn warnings(&self) -> &[Warning] {
        &self.warnings
    }

    /// Whether searching the `[repos] dirs` entry `dir` reaches this folder
    /// and finds every repo in it. An entry that finds the repos without the
    /// folder wouldn't find the next one made there.
    pub(crate) fn is_covered_by(&self, dir: &Path, layout: &Layout) -> bool {
        let search = Search::of(dir, layout, MOST_READ);
        let found = search.searched.as_ref().map_or(&[][..], Searched::repos);
        search.reached.contains(&resolved(&self.path))
            && self.repos().all(|repo| found.contains(repo))
    }
}

/// Joins sessions to checkouts. An entry's identity is its session name: the
/// main checkout is named after the repo and agent worktrees after their
/// directory. A checkout whose name is wanted elsewhere gets it when the
/// session was launched there, or doesn't say and the record is the
/// checkout's, then in the order the repos came. One that is
/// [`Tenancy::Theirs`] never does, and is hidden with a warning. Any session
/// left joins the innermost checkout holding its cwd, or becomes a
/// single-entry orphan repo. The folder of an agent with no repo makes its
/// entry, with or without a session, after every checkout.
pub fn assemble(
    obs: &Observation,
    layout: &Layout,
    pins: &[SessionName],
    limit: NameLimit,
) -> (Snapshot, Vec<Warning>) {
    let mut warnings = Vec::new();
    let found = obs.in_repos(layout, limit, &mut warnings);
    let folders = obs.folders.iter().cloned().map(Found::NoRepo);
    let mut claims = Claims {
        limit,
        titles: &obs.titles,
        holders: HashMap::new(),
        grouped: HashMap::new(),
        warnings,
    };

    let mut unproven = Vec::new();
    for found in found.into_iter().chain(folders) {
        let site = found.site();
        let occupant: Occupant = match obs.sessions.tenancy(&site) {
            Tenancy::Ours(session) => {
                let seen = obs.recorded.get(site.path());
                claims.claim(found, &session.into(), seen);
                continue;
            }
            Tenancy::Theirs { at } => {
                claims.hide(&site, at);
                continue;
            }
            Tenancy::Unplaced(session) => session.into(),
            Tenancy::Vacant(vacancy) => vacancy.into(),
        };
        if obs
            .recorded
            .get(site.path())
            .is_some_and(SeenRecord::is_own)
        {
            claims.claim(found, &occupant, obs.recorded.get(site.path()));
        } else {
            unproven.push((found, occupant));
        }
    }
    for (found, occupant) in unproven {
        let seen = obs.recorded.get(found.site().path());
        claims.claim(found, &occupant, seen);
    }

    let checkouts: Vec<(&RepoRoot, &Worktree, Checkout)> = obs
        .repos
        .iter()
        .flat_map(|(root, worktrees)| checkouts(layout, root, worktrees))
        .collect();
    let strays: Vec<Stray<'_>> = obs
        .sessions
        .strays(|name| claims.holders.contains_key(name))
        .collect();
    for stray in strays {
        let (key, kind) = placement(&stray, layout, &checkouts);
        claims.add(key, Entry::new(stray.name().clone(), kind));
    }

    let mut grouped: Vec<(RepoKey, Vec<Entry>)> = claims.grouped.into_iter().collect();
    pin_present(&mut grouped, pins);
    let repos = grouped
        .into_iter()
        .filter_map(|(key, entries)| Repo::new(key, entries))
        .collect();
    (Snapshot::new(repos), claims.warnings)
}

/// A snapshot with the pins that provably point at nothing.
pub struct Assembled {
    pub snapshot: Snapshot,
    pub warnings: Vec<Warning>,
    pub vanished: VanishedPins,
}

/// Pins whose agent no longer exists, found in the snapshot they came with
/// from a discovery that skipped nothing. Only [`assemble_checked`] makes one.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct VanishedPins(Vec<SessionName>);

impl VanishedPins {
    pub fn names(&self) -> &[SessionName] {
        &self.0
    }
}

/// [`assemble`], plus the pins to drop. A pin is dropped only when no entry,
/// no session and no repo (observed or in the catalogue) has its name, and
/// only when nothing can be missing: no warning of the discovery or the
/// catalogue hides agents, and some agent worktree or own folder is on disk.
/// None at all is what a different or missing worktrees root looks like.
pub fn assemble_checked(
    obs: &Observation,
    layout: &Layout,
    pins: &[SessionName],
    catalogue: &Catalogue,
    limit: NameLimit,
) -> Assembled {
    let (snapshot, warnings) = assemble(obs, layout, pins, limit);
    let hidden = obs
        .warnings
        .iter()
        .chain(&warnings)
        .any(Warning::hides_agents)
        || catalogue.warnings.iter().any(Warning::hides_agents);
    let repo_names: HashSet<SessionName> = obs
        .repos
        .iter()
        .map(|(root, _)| root)
        .chain(catalogue.repos())
        .filter_map(|root| HostedRepo::admit(limit, root.clone()).ok())
        .map(|repo| repo.host().session().clone())
        .collect();
    let stale: Vec<SessionName> = pins
        .iter()
        .filter(|pin| snapshot.entry(pin).is_none() && !repo_names.contains(*pin))
        .cloned()
        .collect();
    let saw_worktrees = obs
        .repos
        .iter()
        .flat_map(|(_, worktrees)| &worktrees.linked)
        .any(|wt| layout.worktree_at(&wt.path).is_some());
    let saw_agents = saw_worktrees || !obs.folders.is_empty();
    let vanished = if hidden || !saw_agents {
        VanishedPins::default()
    } else {
        VanishedPins(stale)
    };
    Assembled {
        snapshot,
        warnings,
        vanished,
    }
}

enum Found<'a> {
    Main {
        repo: HostedRepo,
        head: &'a Head,
    },
    Agent {
        root: &'a RepoRoot,
        worktree: AgentWorktree,
        head: &'a Head,
    },
    NoRepo(SeenFolder),
}

impl Found<'_> {
    fn site(&self) -> Site {
        match self {
            Self::Main { repo, .. } => Site::Main(repo.clone()),
            Self::Agent { worktree, .. } => Site::Agent(worktree.clone()),
            Self::NoRepo(seen) => Site::NoRepo(seen.folder.clone()),
        }
    }

    fn shown(
        self,
        limit: NameLimit,
        titles: &HashMap<SessionName, GivenTitle>,
        session: Option<SessionInfo>,
    ) -> (RepoKey, EntryKind) {
        match self {
            Self::Main { repo, head } => (
                RepoKey::Root(repo.root().clone()),
                EntryKind::Main {
                    given: titles.get(repo.host().session()).cloned(),
                    repo,
                    head: head.clone(),
                    session,
                },
            ),
            Self::Agent {
                root,
                worktree,
                head,
            } => (
                RepoKey::Root(root.clone()),
                EntryKind::Agent {
                    worktree: Hosting::admit(limit, worktree),
                    head: head.clone(),
                    session,
                },
            ),
            Self::NoRepo(SeenFolder { folder, about }) => (
                RepoKey::NoRepo,
                EntryKind::NoRepo {
                    folder: Hosting::admit(limit, folder),
                    about,
                    session,
                },
            ),
        }
    }
}

/// One repo's main checkout, then its agent worktrees.
fn in_repo<'a>(
    layout: &Layout,
    limit: NameLimit,
    root: &'a RepoRoot,
    worktrees: &'a RepoWorktrees,
    warnings: &mut Vec<Warning>,
) -> Vec<Found<'a>> {
    let main = match HostedRepo::admit(limit, root.clone()) {
        Ok(repo) => Some(Found::Main {
            repo,
            head: &worktrees.main.head,
        }),
        Err(error) => {
            warnings.push(Warning::Unnamed {
                root: root.clone(),
                error,
            });
            None
        }
    };
    let agents = worktrees.linked.iter().filter_map(|wt| {
        Some(Found::Agent {
            root,
            worktree: layout.worktree_at(&wt.path)?,
            head: &wt.head,
        })
    });
    main.into_iter().chain(agents).collect()
}

/// Every checkout of a repo, whether or not it can have its own session.
fn checkouts<'a>(
    layout: &Layout,
    root: &'a RepoRoot,
    worktrees: &'a RepoWorktrees,
) -> Vec<(&'a RepoRoot, &'a Worktree, Checkout)> {
    let linked = worktrees.linked.iter().map(|wt| {
        let checkout = match layout.worktree_at(&wt.path) {
            Some(agent) => Checkout::Agent(agent),
            None => Checkout::External(wt.path.clone()),
        };
        (root, wt, checkout)
    });
    std::iter::once((root, &worktrees.main, Checkout::Main(root.clone())))
        .chain(linked)
        .collect()
}

/// Where a session that no checkout claimed is shown. One launched among the
/// folders of agents with no repo is in none, even when a repo holds them all.
fn placement(
    stray: &Stray<'_>,
    layout: &Layout,
    checkouts: &[(&RepoRoot, &Worktree, Checkout)],
) -> (RepoKey, EntryKind) {
    let own_folders = layout.own_folders_dir();
    let innermost = checkouts
        .iter()
        .filter(|(_, wt, _)| stray.is_within(&wt.path) && !stray.is_within(&own_folders))
        .max_by_key(|(_, wt, _)| wt.path.as_os_str().len());
    match innermost {
        Some((root, wt, checkout)) => (
            RepoKey::Root((*root).clone()),
            stray.adopted(checkout.clone(), wt.head.clone()),
        ),
        None => (RepoKey::Orphan(stray.name().clone()), stray.orphan()),
    }
}

/// The session names taken so far and by which path, the entries that took
/// them, and the clashes that hid a checkout.
struct Claims<'a> {
    limit: NameLimit,
    titles: &'a HashMap<SessionName, GivenTitle>,
    holders: HashMap<SessionName, PathBuf>,
    grouped: HashMap<RepoKey, Vec<Entry>>,
    warnings: Vec<Warning>,
}

impl Claims<'_> {
    /// Shows the site under its name, or hides it if the name is taken.
    fn claim(&mut self, found: Found<'_>, occupant: &Occupant, record: Option<&SeenRecord>) {
        let site = found.site();
        let name = site.name();
        match self.holders.entry(name.clone()) {
            hash_map::Entry::Occupied(taken) => {
                let holder = taken.get().clone();
                self.hide(&site, holder);
            }
            hash_map::Entry::Vacant(free) => {
                free.insert(site.path().to_path_buf());
                let (key, kind) = found.shown(self.limit, self.titles, occupant.session());
                let mut entry = Entry::new(name, kind);
                if let Some(record) = record {
                    entry.set_harness(record.harness().clone());
                }
                self.add(key, entry);
            }
        }
    }

    fn hide(&mut self, site: &Site, holder: PathBuf) {
        self.warnings.push(Warning::NameClash {
            name: site.name(),
            hidden: site.path().to_path_buf(),
            holder,
        });
    }

    fn add(&mut self, key: RepoKey, entry: Entry) {
        self.grouped.entry(key).or_default().push(entry);
    }
}

/// Pins for agents that no longer exist are kept but don't take a slot.
fn pin_present(grouped: &mut [(RepoKey, Vec<Entry>)], pins: &[SessionName]) {
    let present: HashSet<SessionName> = grouped
        .iter()
        .flat_map(|(_, es)| es.iter().map(|e| e.name().clone()))
        .collect();
    let live_pins: Vec<&SessionName> = pins.iter().filter(|p| present.contains(*p)).collect();
    for (_, entries) in grouped {
        for entry in entries {
            if let Some(position) = live_pins.iter().position(|p| *p == entry.name()) {
                entry.pin_at(position);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{EntryState, Presence};
    use crate::sessions::{Identity, SessionStatus};
    use crate::tenancy::Now;
    use crate::testing::NAME_LIMIT;
    use std::time::{Duration, SystemTime};

    fn layout() -> Layout {
        Layout::new("/w".into()).expect("absolute")
    }

    fn root(path: &str) -> RepoRoot {
        RepoRoot::new(path.into()).expect("absolute")
    }

    fn name(s: &str) -> SessionName {
        s.parse().expect("parses")
    }

    fn wt(path: &str, branch: Option<&str>) -> Worktree {
        Worktree {
            path: path.into(),
            head: branch.map_or(Head::Detached, |b| Head::Branch(b.parse().expect("parses"))),
        }
    }

    fn repo(main: &str, linked: &[&str]) -> (RepoRoot, RepoWorktrees) {
        (
            root(main),
            RepoWorktrees {
                main: wt(main, Some("main")),
                linked: linked.iter().map(|p| wt(p, None)).collect(),
            },
        )
    }

    const PRESENCES: [Presence; 2] = [Presence::Live, Presence::Exited];

    type Seen = (SessionInfo, Now);

    fn listing(sessions: &[Seen]) -> SessionListing {
        SessionListing::made_up(sessions.iter().cloned())
    }

    fn session(n: &str, presence: Presence, cwd: Option<&str>, now: Now) -> Seen {
        let cwd = cwd.map(PathBuf::from);
        let info = SessionInfo {
            name: name(n),
            status: match presence {
                Presence::Live => SessionStatus::Live { cwd },
                Presence::Exited => SessionStatus::Exited { cwd },
            },
            identity: Identity::Unidentified,
        };
        (info, now)
    }

    fn standing(n: &str, presence: Presence, cwd: &str) -> Seen {
        session(n, presence, Some(cwd), Now::Standing)
    }

    fn moved(n: &str, presence: Presence, cwd: &str) -> Seen {
        session(n, presence, Some(cwd), Now::Gone)
    }

    fn removed(n: &str, presence: Presence, cwd: &str) -> Seen {
        session(n, presence, Some(cwd), Now::RemovedAgent)
    }

    fn unknown(n: &str, presence: Presence) -> Seen {
        session(n, presence, None, Now::Standing)
    }

    fn live(n: &str, cwd: &str) -> Seen {
        standing(n, Presence::Live, cwd)
    }

    fn exited(n: &str) -> Seen {
        unknown(n, Presence::Exited)
    }

    type Repos = Vec<(RepoRoot, RepoWorktrees)>;

    fn both_orders(repos: Repos) -> [Repos; 2] {
        let mut reversed = repos.clone();
        reversed.reverse();
        [repos, reversed]
    }

    /// What the snapshot shows, as `(kind, path, presence)` by path,
    /// and the clashes, as `(hidden, holder)`. Fails if a session is missing.
    fn shown(sessions: &[Seen], repos: Repos) -> (Vec<Shown>, Vec<(String, String)>) {
        let obs = Observation {
            sessions: listing(sessions),
            repos,
            ..Observation::default()
        };
        let (snap, warnings) = assemble(&obs, &layout(), &[], NAME_LIMIT);
        for (session, _) in sessions {
            let (_, entry) = snap.entry(&session.name).expect("no session is missing");
            assert_eq!(entry.presence(), Some(session.status.presence()));
        }
        let mut entries: Vec<Shown> = snap
            .entries()
            .map(|(_, entry)| {
                let kind = match entry.kind() {
                    EntryKind::Main { .. } => "main",
                    EntryKind::Agent { .. } => "agent",
                    EntryKind::Adopted { .. } => "adopted",
                    EntryKind::Orphan { .. } => "orphan",
                    EntryKind::NoRepo { .. } => "no repo",
                };
                let path = entry.path().map(|p| p.display().to_string());
                (kind, path.unwrap_or_default(), entry.presence())
            })
            .collect();
        entries.sort_by(|a, b| a.1.cmp(&b.1));
        let clashes = warnings
            .iter()
            .map(|warning| match warning {
                Warning::NameClash { hidden, holder, .. } => {
                    (hidden.display().to_string(), holder.display().to_string())
                }
                other => panic!("unexpected {other}"),
            })
            .collect();
        (entries, clashes)
    }

    type Shown = (&'static str, String, Option<Presence>);

    fn at(kind: &'static str, path: &str, presence: Option<Presence>) -> Shown {
        (kind, path.into(), presence)
    }

    fn clash(hidden: &str, holder: &str) -> (String, String) {
        (hidden.into(), holder.into())
    }

    #[test]
    fn of_two_repos_with_one_name_the_one_its_session_was_launched_in_is_shown() {
        for presence in PRESENCES {
            for (own, other) in [("/a/api", "/b/api"), ("/b/api", "/a/api")] {
                for repos in both_orders(vec![repo("/a/api", &[]), repo("/b/api", &[])]) {
                    let (entries, clashes) = shown(&[standing("api", presence, own)], repos);
                    assert_eq!(entries, [at("main", own, Some(presence))]);
                    assert_eq!(clashes, [clash(other, own)]);
                }
            }
        }
    }

    #[test]
    fn a_main_checkout_and_an_agent_with_one_name_show_the_one_its_session_was_launched_in() {
        for presence in PRESENCES {
            for (kind, own, other) in [
                ("main", "/src/api", "/w/web/api"),
                ("agent", "/w/web/api", "/src/api"),
            ] {
                for repos in both_orders(vec![
                    repo("/src/api", &[]),
                    repo("/src/web", &["/w/web/api"]),
                ]) {
                    let (entries, clashes) = shown(&[standing("api", presence, own)], repos);
                    let expected = [at("main", "/src/web", None), at(kind, own, Some(presence))];
                    for entry in &expected {
                        assert!(entries.contains(entry), "{own}: {entries:?}");
                    }
                    assert_eq!(entries.len(), expected.len(), "{own}: {entries:?}");
                    assert_eq!(clashes, [clash(other, own)]);
                }
            }
        }
    }

    #[test]
    fn a_repo_inside_another_keeps_its_own_session() {
        for repos in both_orders(vec![repo("/src/mono", &[]), repo("/src/mono/api", &[])]) {
            let (entries, clashes) = shown(&[live("api", "/src/mono/api")], repos);
            assert_eq!(
                entries,
                [
                    at("main", "/src/mono", None),
                    at("main", "/src/mono/api", Some(Presence::Live)),
                ]
            );
            assert_eq!(clashes, []);
        }
    }

    #[test]
    fn a_session_with_its_own_name_is_adopted_by_the_innermost_repo() {
        for repos in both_orders(vec![repo("/src/mono", &[]), repo("/src/mono/api", &[])]) {
            let (entries, _) = shown(&[live("scratch", "/src/mono/api/sub")], repos);
            assert!(
                entries.contains(&at("adopted", "/src/mono/api", Some(Presence::Live))),
                "{entries:?}"
            );
        }
    }

    #[test]
    fn a_moved_repo_keeps_its_session() {
        for presence in PRESENCES {
            let (entries, clashes) = shown(
                &[moved("api", presence, "/old/api")],
                vec![repo("/src/api", &[])],
            );
            assert_eq!(entries, [at("main", "/src/api", Some(presence))]);
            assert_eq!(clashes, []);
        }
    }

    #[test]
    fn a_session_from_a_removed_agent_worktree_is_no_other_checkouts() {
        for presence in PRESENCES {
            let (entries, clashes) = shown(
                &[removed("api", presence, "/w/web/api")],
                vec![repo("/src/api", &[])],
            );
            assert_eq!(entries, [at("orphan", "/w/web/api", Some(presence))]);
            assert_eq!(clashes, [clash("/src/api", "/w/web/api")]);
        }
    }

    #[test]
    fn a_session_whose_own_folder_is_gone_isnt_adopted_by_a_repo_holding_the_worktrees_root() {
        let layout = Layout::new("/home/d/w".into()).expect("absolute");
        for (cwd, orphan) in [("/home/d/w/.no-repo/stats", true), ("/home/d/w/x", false)] {
            let obs = Observation {
                sessions: listing(&[removed("stats", Presence::Live, cwd)]),
                repos: vec![repo("/home/d", &[])],
                ..Observation::default()
            };
            let (snap, _) = assemble(&obs, &layout, &[], NAME_LIMIT);
            let (_, entry) = snap.entry(&name("stats")).expect("listed");
            assert_eq!(matches!(entry.kind(), EntryKind::Orphan { .. }), orphan);
        }
    }

    #[test]
    fn a_checkout_whose_own_path_is_gone_still_has_its_session_before_any_other() {
        for repos in both_orders(vec![
            repo("/src/api", &[]),
            repo("/src/web", &["/w/web/api"]),
        ]) {
            let (entries, clashes) = shown(&[removed("api", Presence::Live, "/w/web/api")], repos);
            assert!(
                entries.contains(&at("agent", "/w/web/api", Some(Presence::Live))),
                "{entries:?}"
            );
            assert_eq!(clashes, [clash("/src/api", "/w/web/api")]);
        }
    }

    #[test]
    fn a_session_that_hides_a_main_checkout_is_still_listed() {
        for presence in PRESENCES {
            for (cwd, kind, path) in [
                ("/elsewhere/api", "orphan", "/elsewhere/api"),
                ("/src/api/sub", "adopted", "/src/api"),
            ] {
                let (entries, clashes) = shown(
                    &[standing("api", presence, cwd)],
                    vec![repo("/src/api", &[])],
                );
                assert_eq!(entries, [at(kind, path, Some(presence))]);
                assert_eq!(clashes, [clash("/src/api", cwd)]);
            }
        }
    }

    #[test]
    fn a_session_with_no_known_cwd_goes_to_the_first_checkout_of_its_name() {
        for presence in PRESENCES {
            for (first, second) in [("/a/api", "/b/api"), ("/b/api", "/a/api")] {
                let (entries, clashes) = shown(
                    &[unknown("api", presence)],
                    vec![repo(first, &[]), repo(second, &[])],
                );
                assert_eq!(entries, [at("main", first, Some(presence))]);
                assert_eq!(clashes, [clash(second, first)]);
            }
        }
    }

    #[test]
    fn a_clash_says_which_path_has_the_name() {
        let warning = Warning::NameClash {
            name: name("api"),
            hidden: "/src/api".into(),
            holder: "/w/web/api".into(),
        };
        assert_eq!(
            warning.to_string(),
            "/src/api is hidden: api is taken by /w/web/api"
        );
    }

    fn snapshot(obs: &Observation, pins: &[SessionName]) -> Snapshot {
        assemble(obs, &layout(), pins, NAME_LIMIT).0
    }

    #[test]
    fn worktrees_and_sessions_join_by_name() {
        let obs = Observation {
            sessions: listing(&[live("fix", "/w/api/fix"), exited("api")]),
            repos: vec![repo("/src/api", &["/w/api/fix", "/w/api/idle"])],
            ..Observation::default()
        };
        let snap = snapshot(&obs, &[]);
        let repo = &snap.repos()[0];
        let order: Vec<_> = repo
            .entries()
            .iter()
            .map(|e| e.name().to_string())
            .collect();
        assert_eq!(order, ["api", "fix", "idle"]);
        assert_eq!(repo.first().label(), "main");
        assert_eq!(
            repo.entry(&name("api")).expect("succeeds").presence(),
            Some(Presence::Exited)
        );
        assert_eq!(
            repo.entry(&name("fix")).expect("succeeds").presence(),
            Some(Presence::Live)
        );
        let idle = repo.entry(&name("idle")).expect("succeeds");
        assert_eq!(idle.presence(), None);
        let EntryState::Idle(at) = idle.state() else {
            panic!("idle should be startable")
        };
        assert_eq!(at.cwd(), std::path::Path::new("/w/api/idle"));
    }

    #[test]
    fn a_worktree_over_the_hosts_limit_is_listed_and_removable_but_not_startable() {
        let obs = Observation {
            sessions: SessionListing::default(),
            repos: vec![repo("/src/api", &["/w/api/a-worktree-name-over-the-limit"])],
            ..Observation::default()
        };
        let snap = snapshot(&obs, &[]);
        let long = snap.repos()[0]
            .entry(&name("a-worktree-name-over-the-limit"))
            .expect("listed");
        assert!(matches!(
            long.state(),
            EntryState::Unhostable(NameError::TooLong { limit: 20, .. })
        ));
        assert!(long.removable().is_ok());
    }

    #[test]
    fn the_catalogue_offers_each_dir_that_is_a_repo_or_the_repos_found_in_it() {
        let base = tempfile::tempdir().expect("a temp dir");
        let mk = |rel: &str| {
            let path = base.path().join(rel);
            std::fs::create_dir_all(&path).expect("creates");
            path
        };
        let repos = mk("repos");
        mk("repos/web/.git");
        mk("repos/api/.git");
        mk("repos/notes");
        let linked = mk("repos/linked");
        std::fs::write(linked.join(".git"), "gitdir: elsewhere").expect("writes");
        let single = mk("dots");
        mk("dots/.git");
        let via_link = base.path().join("link");
        std::os::unix::fs::symlink(&single, &via_link).expect("links");
        let missing = base.path().join("nowhere");
        let found = catalogue(&[repos.clone(), via_link, missing.clone()], &layout());
        let names: Vec<String> = found
            .repos()
            .iter()
            .map(|r| r.name().into_owned())
            .collect();
        assert_eq!(
            names,
            ["api", "dots", "web"],
            "linked worktrees are left out"
        );
        assert_eq!(
            found.repos()[1].path(),
            single.canonicalize().expect("exists"),
            "a symlinked dir is offered by its real path"
        );
        assert_eq!(found.warnings.len(), 1);
        assert!(
            matches!(&found.warnings[0], Warning::Catalogue { dir, .. } if *dir == missing),
            "{:?}",
            found.warnings
        );
    }

    #[test]
    fn a_repo_in_two_dirs_is_under_both_and_offered_once() {
        let (_base, at) = made(&["src/org/api/.git", "src/web/.git"]);
        let dirs = [at.join("src/org"), at.join("src")];
        let found = catalogue(&dirs, &layout());
        let repo = |path: &str| RepoRoot::new(at.join(path)).expect("absolute");
        let (api, web) = (repo("src/org/api"), repo("src/web"));
        let folder =
            |dir: PathBuf, repos| Searched::Folder(SearchedFolder::new(dir.clone(), dir, repos));
        let [org, src] = dirs;
        assert_eq!(
            found.searched,
            [
                folder(org, vec![api.clone()]),
                folder(src, vec![api.clone(), web.clone()])
            ]
        );
        assert_eq!(found.repos(), [&api, &web]);
    }

    #[test]
    fn an_entry_that_links_to_a_repo_is_one_and_a_linked_folder_keeps_both_its_paths() {
        let (_base, at) = made(&["src/api/.git"]);
        let link = |to: &str, name: &str| {
            let link = at.join(name);
            std::os::unix::fs::symlink(at.join(to), &link).expect("links");
            link
        };
        let (dir, repo) = (link("src", "code"), link("src/api", "dots"));
        let api = RepoRoot::new(at.join("src/api")).expect("absolute");
        let folder = SearchedFolder::new(dir.clone(), at.join("src"), [api.clone()]);
        assert_eq!(
            catalogue(&[dir.clone(), repo], &layout()).searched,
            [Searched::Folder(folder.clone()), Searched::Repo(api)]
        );
        let SourceKind::Folder(found) = SourceKind::of(&dir, None, &layout()) else {
            panic!("a folder");
        };
        assert_eq!(found.searched(), folder);
    }

    fn made(dirs: &[&str]) -> (tempfile::TempDir, PathBuf) {
        let base = tempfile::tempdir().expect("a temp dir");
        let real = base.path().canonicalize().expect("exists");
        for dir in dirs {
            std::fs::create_dir_all(real.join(dir)).expect("creates");
        }
        (base, real)
    }

    /// With `worktrees` in `at` as the agent worktrees root.
    fn layout_in(at: &Path) -> Layout {
        Layout::new(at.join("worktrees")).expect("absolute")
    }

    fn offered(source: &Path) -> Vec<PathBuf> {
        let found = catalogue(&[source.to_path_buf()], &layout_in(source));
        assert!(found.warnings.is_empty(), "{:?}", found.warnings);
        found
            .repos()
            .into_iter()
            .cloned()
            .map(PathBuf::from)
            .collect()
    }

    #[test]
    fn a_source_is_searched_four_levels_down_and_no_further() {
        let (_base, at) = made(&["src/a/b/c/four/.git", "src/a/b/c/d/five/.git"]);
        assert_eq!(offered(&at.join("src")), [at.join("src/a/b/c/four")]);
    }

    #[test]
    fn the_search_stops_at_a_repo_and_at_a_linked_worktree() {
        let (_base, at) = made(&["src/org/api/.git", "src/org/api/vendor/lib/.git"]);
        std::fs::create_dir_all(at.join("src/linked/vendor/dep/.git")).expect("creates");
        std::fs::write(at.join("src/linked/.git"), "gitdir: elsewhere").expect("writes");
        assert_eq!(offered(&at.join("src")), [at.join("src/org/api")]);
    }

    #[test]
    fn a_hidden_repo_is_offered_directly_in_a_source_and_no_hidden_folder_is_searched() {
        let (_base, at) = made(&[
            ".src/api/.git",
            ".src/.cache/dep/.git",
            ".src/.dots/.git",
            ".src/org/.dots/.git",
        ]);
        let found = [at.join(".src/.dots"), at.join(".src/api")];
        assert_eq!(offered(&at.join(".src")), found);
        assert_eq!(offered(&at), [] as [PathBuf; 0]);
    }

    #[test]
    fn a_source_that_is_a_linked_worktree_offers_the_repos_in_it() {
        let (_base, at) = made(&["linked/dep/.git"]);
        std::fs::write(at.join("linked/.git"), "gitdir: elsewhere").expect("writes");
        assert_eq!(offered(&at.join("linked")), [at.join("linked/dep")]);
    }

    #[test]
    fn a_link_is_followed_only_directly_in_a_source_and_never_loops() {
        let (_base, at) = made(&["src/org", "far/deep/api/.git", "other/web/.git"]);
        let link = |to: &str, from: &str| {
            std::os::unix::fs::symlink(at.join(to), at.join(from)).expect("links");
        };
        link("far", "src/far");
        link("other", "src/org/other");
        link("src", "src/again");
        link("src", "far/deep/back");
        assert_eq!(offered(&at.join("src")), [at.join("far/deep/api")]);
        let folders = ["src", "src/org", "far", "far/deep"];
        let warnings = Search::of(&at.join("src"), &layout_in(&at), folders.len()).warnings;
        assert!(warnings.is_empty(), "read one twice: {warnings:?}");
    }

    #[test]
    fn a_source_with_too_many_folders_says_so_once_and_keeps_the_nearest_repos() {
        let (_base, at) = made(&["a/deep/far/.git", "b/x", "c/x", "near/.git"]);
        let Search {
            searched, warnings, ..
        } = Search::of(&at, &layout_in(&at), 2);
        let found = searched.expect("it was searched");
        assert_eq!(found.repos()[0].path(), at.join("near"));
        assert_eq!(found.repos().len(), 1);
        assert!(
            matches!(warnings.as_slice(), [Warning::SearchCut { dir, read: 2 }] if *dir == at),
            "{warnings:?}"
        );
        assert!(warnings[0].hides_agents());
    }

    #[test]
    fn unreadable_folders_hide_no_other_repo_and_are_reported_once() {
        let (_base, at) = made(&["locked", "locked too", "web/.git"]);
        let set = |mode: u32| {
            for dir in ["locked", "locked too"] {
                let mode = std::os::unix::fs::PermissionsExt::from_mode(mode);
                std::fs::set_permissions(at.join(dir), mode).expect("sets");
            }
        };
        set(0o000);
        let found = catalogue(std::slice::from_ref(&at), &layout_in(&at));
        set(0o755);
        assert_eq!(found.repos().len(), 1);
        assert!(
            matches!(
                found.warnings.as_slice(),
                [Warning::Catalogue { dir, .. }] if *dir == at.join("locked")
            ),
            "{:?}",
            found.warnings
        );
        assert!(found.warnings[0].hides_agents());
    }

    #[test]
    fn a_source_holding_the_worktrees_root_offers_nothing_agents_work_in() {
        let (_base, at) = made(&[
            "api/.git",
            "worktrees/api/fix/vendor/dep/.git",
            "worktrees/api/leftover/dep/.git",
            "worktrees/clone/.git",
            "worktrees/.no-repo/essay/made/.git",
            "worktrees/.trash/old/.git",
        ]);
        std::fs::write(at.join("worktrees/api/fix/.git"), "gitdir: x").expect("writes");
        assert_eq!(offered(&at), [at.join("api")]);
    }

    #[test]
    fn a_path_is_a_repo_a_folder_of_repos_or_neither() {
        let (_base, at) = made(&["src/org/api/.git", "src/web/.git", "empty/notes"]);
        std::fs::write(at.join("file"), "").expect("writes");
        let layout = layout_in(&at);
        let kind = |dir: &str| SourceKind::of(&at.join(dir), None, &layout);
        assert!(matches!(kind("src/web"), SourceKind::Repo(repo) if repo.name() == "web"));
        let SourceKind::Folder(folder) = kind("empty/../src/") else {
            panic!("holds repos");
        };
        assert_eq!(folder.path(), at.join("src"));
        let names: Vec<_> = folder.repos().map(RepoRoot::name).collect();
        assert_eq!(names, ["api", "web"]);
        assert!(folder.warnings().is_empty());
        for dir in ["empty", "nowhere", "file", "file/below"] {
            assert!(matches!(kind(dir), SourceKind::Neither), "{dir}");
        }
        let relative = SourceKind::of(Path::new("src"), None, &layout);
        assert!(matches!(relative, SourceKind::Neither));
    }

    #[test]
    fn a_path_that_couldnt_be_searched_whole_says_so() {
        let (_base, at) = made(&["some/api/.git", "some/locked", "none/locked", "locked/src"]);
        let locked = ["some/locked", "none/locked", "locked"];
        let set = |mode: u32| {
            for dir in locked {
                let mode = std::os::unix::fs::PermissionsExt::from_mode(mode);
                std::fs::set_permissions(at.join(dir), mode).expect("sets");
            }
        };
        let kind = |dir: &str| SourceKind::of(&at.join(dir), None, &layout_in(&at));
        set(0o000);
        let some = kind("some");
        let unsearched = ["none", "locked", "locked/src"].map(kind);
        set(0o755);
        let SourceKind::Folder(folder) = some else {
            panic!("{some:?}");
        };
        assert!(
            matches!(folder.warnings(), [Warning::Catalogue { dir, .. }] if *dir == at.join("some/locked")),
            "{:?}",
            folder.warnings()
        );
        for (kind, blamed) in unsearched
            .iter()
            .zip(["none/locked", "locked", "locked/src"])
        {
            assert!(
                matches!(kind, SourceKind::Unsearched(Warning::Catalogue { dir, .. }) if *dir == at.join(blamed)),
                "{kind:?}"
            );
        }
    }

    #[test]
    fn a_folder_whose_search_was_cut_says_so() {
        let (_base, at) = made(&["api/.git"]);
        for n in 0..MOST_READ {
            std::fs::create_dir(at.join(format!("d{n}"))).expect("creates");
        }
        let SourceKind::Folder(folder) = SourceKind::of(&at, None, &layout_in(&at)) else {
            panic!("holds a repo");
        };
        assert!(matches!(folder.warnings(), [Warning::SearchCut { .. }]));
    }

    #[test]
    fn a_folder_where_agents_work_is_no_source() {
        let (_base, at) = made(&[
            "worktrees/api/leftover/dep/.git",
            "worktrees/.no-repo/essay/made/.git",
        ]);
        let layout = layout_in(&at);
        for dir in ["", "api", ".no-repo", ".no-repo/essay/made"] {
            let kind = SourceKind::of(&layout.root().join(dir), None, &layout);
            assert!(matches!(kind, SourceKind::Neither), "{dir}: {kind:?}");
        }
    }

    #[test]
    fn a_repo_under_the_worktrees_root_is_a_source_by_its_own_path() {
        let (_base, at) = made(&["worktrees/clone/.git", "worktrees/.no-repo/essay/.git"]);
        let clone = at.join("worktrees/clone");
        assert_eq!(offered(&at), [] as [PathBuf; 0]);
        for (source, found) in [
            (clone.clone(), vec![clone]),
            (at.join("worktrees/.no-repo/essay"), Vec::new()),
        ] {
            let layout = layout_in(&at);
            let listed = catalogue(std::slice::from_ref(&source), &layout);
            let listed = listed.repos().into_iter().map(RepoRoot::path);
            let listed: Vec<PathBuf> = listed.map(Path::to_path_buf).collect();
            assert_eq!(listed, found);
            let kind = SourceKind::of(&source, None, &layout);
            assert_eq!(matches!(kind, SourceKind::Repo(_)), !found.is_empty());
        }
    }

    #[test]
    fn the_home_directory_and_those_above_it_are_never_searched() {
        let (_base, at) = made(&["users/me/repos/api/.git"]);
        let home = at.join("users/me");
        std::os::unix::fs::symlink(&home, at.join("link")).expect("links");
        let kind = |dir: &Path, home: &Path| SourceKind::of(dir, Some(home), &layout_in(&at));
        for dir in [&home, &at.join("users"), &at.join("link"), Path::new("/")] {
            let kinds = [kind(dir, &home), kind(dir, &at.join("link"))];
            assert!(
                matches!(kinds, [SourceKind::TooWide, SourceKind::TooWide]),
                "{}: {kinds:?}",
                dir.display()
            );
        }
        let root = SourceKind::of(Path::new("/"), None, &layout_in(&at));
        assert!(matches!(root, SourceKind::TooWide), "with no home");
        assert!(matches!(
            kind(&home.join("repos"), &home),
            SourceKind::Folder(_)
        ));
        std::fs::create_dir(home.join(".git")).expect("creates");
        assert!(matches!(kind(&home, &home), SourceKind::Repo(_)));
    }

    #[test]
    fn a_link_back_to_what_holds_the_source_is_not_followed() {
        let (_base, at) = made(&["users/api/.git", "volumes/disk/web/.git"]);
        for (to, link) in [(&at, "whole"), (&at.join("volumes"), "itself")] {
            std::os::unix::fs::symlink(to, at.join("volumes").join(link)).expect("links");
        }
        let kind = SourceKind::of(&at.join("volumes"), None, &layout_in(&at));
        let SourceKind::Folder(folder) = kind else {
            panic!("{kind:?}");
        };
        let found: Vec<_> = folder.repos().map(RepoRoot::name).collect();
        assert_eq!(found, ["web"]);
    }

    #[test]
    fn other_sessions_are_adopted_by_the_repo_holding_their_cwd() {
        let obs = Observation {
            sessions: listing(&[live("scratch", "/src/api/sub/dir")]),
            repos: vec![repo("/src/api", &[])],
            ..Observation::default()
        };
        let snap = snapshot(&obs, &[]);
        let entry = snap.repos()[0].entry(&name("scratch")).expect("succeeds");
        assert!(matches!(
            entry.kind(),
            EntryKind::Adopted {
                checkout: Checkout::Main(_),
                ..
            }
        ));
        assert!(!matches!(entry.state(), EntryState::Idle(_)));
    }

    #[test]
    fn sessions_outside_known_repos_become_orphans() {
        let obs = Observation {
            sessions: listing(&[exited("stray")]),
            ..Observation::default()
        };
        let snap = snapshot(&obs, &[]);
        assert!(matches!(snap.repos()[0].key(), RepoKey::Orphan(n) if n.as_str() == "stray"));
    }

    #[test]
    fn name_clashes_are_reported_not_merged() {
        let obs = Observation {
            sessions: listing(&[exited("api")]),
            repos: vec![repo("/a/api", &[]), repo("/b/api", &[])],
            ..Observation::default()
        };
        let (snap, warnings) = assemble(&obs, &layout(), &[], NAME_LIMIT);
        assert_eq!(
            snap.entries()
                .filter(|(_, e)| e.name().as_str() == "api")
                .count(),
            1
        );
        assert!(matches!(warnings.as_slice(), [Warning::NameClash { .. }]));
    }

    #[test]
    fn unusable_repo_names_are_reported() {
        let obs = Observation {
            repos: vec![repo("/src/a-very-long-repository-name", &[])],
            ..Observation::default()
        };
        let (snap, warnings) = assemble(&obs, &layout(), &[], NAME_LIMIT);
        assert!(snap.is_empty());
        assert!(matches!(warnings.as_slice(), [Warning::Unnamed { .. }]));
    }

    #[test]
    fn pinned_entries_sort_first_in_pin_order() {
        let obs = Observation {
            repos: vec![repo("/src/api", &["/w/api/a", "/w/api/b"])],
            ..Observation::default()
        };
        let snap = snapshot(&obs, &[name("b"), name("a")]);
        let order: Vec<_> = snap.repos()[0]
            .entries()
            .iter()
            .map(|e| e.name().to_string())
            .collect();
        assert_eq!(order, ["b", "a", "api"]);
        assert_eq!(
            snap.slot(crate::model::Slot::new(1).expect("succeeds"))
                .expect("succeeds")
                .1
                .name()
                .as_str(),
            "b"
        );
    }

    #[test]
    fn pins_for_missing_agents_dont_take_slots() {
        let obs = Observation {
            repos: vec![repo("/src/api", &["/w/api/a"])],
            ..Observation::default()
        };
        let snap = snapshot(&obs, &[name("gone"), name("a")]);
        assert_eq!(
            snap.slot(crate::model::Slot::new(1).expect("succeeds"))
                .expect("succeeds")
                .1
                .name()
                .as_str(),
            "a"
        );
    }

    fn checked(obs: &Observation, pins: &[SessionName], catalogue: &Catalogue) -> Assembled {
        assemble_checked(obs, &layout(), pins, catalogue, NAME_LIMIT)
    }

    fn vanished(assembled: &Assembled) -> Vec<&str> {
        assembled
            .vanished
            .names()
            .iter()
            .map(SessionName::as_str)
            .collect()
    }

    fn api_with(agents: &[&str]) -> Observation {
        let paths: Vec<String> = agents.iter().map(|a| format!("/w/api/{a}")).collect();
        let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
        Observation {
            repos: vec![repo("/src/api", &paths)],
            ..Observation::default()
        }
    }

    #[test]
    fn a_pin_matching_no_entry_session_or_repo_vanishes() {
        let obs = api_with(&["a"]);
        let found = checked(&obs, &[name("gone"), name("a")], &Catalogue::default());
        assert_eq!(vanished(&found), ["gone"]);
    }

    #[test]
    fn pins_naming_a_repo_or_an_entry_never_vanish() {
        let mut obs = api_with(&["a"]);
        obs.sessions = listing(&[exited("sess")]);
        let catalogue = Catalogue {
            searched: vec![Searched::Repo(root("/src/unlisted"))],
            warnings: Vec::new(),
        };
        let pins = [name("api"), name("unlisted"), name("a"), name("sess")];
        assert_eq!(vanished(&checked(&obs, &pins, &catalogue)), [] as [&str; 0]);
    }

    #[test]
    fn only_warnings_that_hide_agents_withhold_the_pruning() {
        let pins = [name("gone")];
        let withheld = |warning: Warning| {
            let mut obs = api_with(&["a"]);
            obs.warnings.push(warning);
            vanished(&checked(&obs, &pins, &Catalogue::default())).is_empty()
        };
        assert!(withheld(Warning::Scan {
            root: "/w".into(),
            error: io::Error::other("denied"),
        }));
        assert!(withheld(Warning::Repo {
            path: "/w/api/a".into(),
            error: CommandError::Failed {
                command: "git".into(),
                status: "128".into(),
                stderr: String::new(),
            },
        }));
        assert!(withheld(Warning::Unnamed {
            root: root("/src/api"),
            error: "a b".parse::<SessionName>().expect_err("a space"),
        }));
        assert!(withheld(Warning::NotARepo { path: "/x".into() }));
        assert!(withheld(Warning::Orphaned {
            path: "/w/api/a".into()
        }));
        assert!(withheld(Warning::Catalogue {
            dir: "/c".into(),
            error: io::Error::other("denied"),
        }));
        assert!(!withheld(Warning::Catalogue {
            dir: "/c".into(),
            error: io::ErrorKind::NotFound.into(),
        }));
    }

    #[test]
    fn a_name_clash_or_unreadable_catalogue_withholds_the_pruning() {
        let obs = Observation {
            repos: vec![repo("/src/api", &["/w/api/api"])],
            ..Observation::default()
        };
        let found = checked(&obs, &[name("gone")], &Catalogue::default());
        assert!(matches!(
            found.warnings.as_slice(),
            [Warning::NameClash { .. }]
        ));
        assert_eq!(vanished(&found), [] as [&str; 0]);
        let unreadable = Catalogue {
            searched: Vec::new(),
            warnings: vec![Warning::Catalogue {
                dir: "/c".into(),
                error: io::Error::other("denied"),
            }],
        };
        let found = checked(&api_with(&["a"]), &[name("gone")], &unreadable);
        assert_eq!(vanished(&found), [] as [&str; 0]);
    }

    #[test]
    fn agents_with_no_repo_are_newest_first_whatever_their_state() {
        let made = |secs| Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs));
        let folder = |(name, made): (&str, _)| SeenFolder {
            folder: layout().own_folder(name.parse().expect("parses")),
            about: OneOff {
                made,
                ..OneOff::default()
            },
        };
        let obs = Observation {
            sessions: listing(&[
                live("old", "/w/.no-repo/old"),
                live("b", "/w/.no-repo/b"),
                standing("new", Presence::Exited, "/w/.no-repo/new"),
            ]),
            folders: [
                ("old", made(1)),
                ("b", None),
                ("newest", made(3)),
                ("a", None),
                ("pinned", made(0)),
                ("new", made(2)),
            ]
            .map(folder)
            .into(),
            ..Observation::default()
        };
        let (snapshot, _) = assemble(&obs, &layout(), &[name("pinned")], NAME_LIMIT);
        let listed: Vec<_> = snapshot.entries().map(|(_, e)| e.name().as_str()).collect();
        assert_eq!(listed, ["pinned", "newest", "new", "old", "a", "b"]);
    }

    #[test]
    fn no_agent_worktree_or_own_folder_on_disk_withholds_the_pruning() {
        let mut obs = api_with(&[]);
        let found = checked(&obs, &[name("gone")], &Catalogue::default());
        assert_eq!(vanished(&found), [] as [&str; 0]);
        obs.folders = vec![SeenFolder {
            folder: layout().own_folder("stats".parse().expect("parses")),
            about: OneOff::default(),
        }];
        let found = checked(&obs, &[name("gone"), name("stats")], &Catalogue::default());
        assert_eq!(vanished(&found), ["gone"]);
    }

    #[test]
    fn external_worktrees_without_sessions_are_omitted() {
        let obs = Observation {
            repos: vec![repo("/src/api", &["/src/api/.claude/worktrees/x"])],
            ..Observation::default()
        };
        assert_eq!(snapshot(&obs, &[]).repos()[0].entries().len(), 1);
    }
}
