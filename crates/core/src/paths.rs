use std::borrow::Cow;
use std::ffi::OsStr;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::command;
use crate::complete::{SOURCE_BUDGET, bounded};
use crate::names::AgentName;

const TRASH_DIR: &str = ".trash";
const OWN_FOLDERS_DIR: &str = ".no-repo";

#[derive(Debug, thiserror::Error)]
pub enum PathError {
    #[error("{0} is not an absolute path")]
    NotAbsolute(PathBuf),
    #[error("{0} has no final component")]
    NoName(PathBuf),
    #[error("HOME is not set")]
    NoHome,
}

/// How text that starts like a path reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Typed {
    /// `/`, `~`, `~/`, `.`, `./` or `..`, made absolute against `base`.
    Path(PathBuf),
    /// `~user/...`, which isn't supported.
    Unsupported,
    /// `~` with no home directory to stand for.
    NoHome,
}

/// `text` as a path when it starts like one, with `~` as the home
/// directory and `.` or `..` relative to `base`. Anything else is a name.
pub fn typed_path(text: &str, base: &Path, home: Option<&Path>) -> Option<Typed> {
    let text = text.trim();
    if let Some(rest) = text.strip_prefix('~') {
        if !(rest.is_empty() || rest.starts_with('/')) {
            return Some(Typed::Unsupported);
        }
        return Some(match home {
            Some(home) => Typed::Path(home.join(rest.trim_start_matches('/'))),
            None => Typed::NoHome,
        });
    }
    if text.starts_with('/') {
        return Some(Typed::Path(PathBuf::from(text)));
    }
    if text.starts_with("./") || text.starts_with("../") || text == "." || text == ".." {
        return Some(Typed::Path(base.join(text)));
    }
    None
}

/// [`typed_path`], with any other text that has a `/` as a path from `base`.
pub fn typed_path_from(text: &str, base: &Path, home: Option<&Path>) -> Option<Typed> {
    typed_path(text, base, home).or_else(|| {
        let text = text.trim();
        text.contains('/').then(|| Typed::Path(base.join(text)))
    })
}

/// `path` with `.` dropped and `..` folded into the component before it,
/// without touching the filesystem, so a path that no longer exists still
/// compares equal to how it was stored.
pub fn normalise(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(
                    out.components().next_back(),
                    Some(Component::RootDir) | None
                ) {
                    out.pop();
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// `path` with the links in the part of it that exists followed.
pub fn resolved(path: &Path) -> PathBuf {
    path.ancestors()
        .find_map(|existing| {
            let real = existing.canonicalize().ok()?;
            let rest = path.strip_prefix(existing).ok()?;
            Some(real.components().chain(rest.components()).collect())
        })
        .unwrap_or_else(|| path.to_path_buf())
}

pub fn home() -> Result<PathBuf, PathError> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or(PathError::NoHome)?;
    absolute(home)
}

/// The XDG base directory `variable` names, else `under_home`. A relative one
/// is ignored.
pub fn base_dir(variable: &str, under_home: &str) -> Result<PathBuf, PathError> {
    let named = std::env::var_os(variable).map(PathBuf::from);
    named
        .filter(|dir| dir.is_absolute())
        .map_or_else(|| Ok(home()?.join(under_home)), Ok)
}

fn absolute(path: PathBuf) -> Result<PathBuf, PathError> {
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(PathError::NotAbsolute(path))
    }
}

/// The main worktree of a git repository: the identity of a repo.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "PathBuf", into = "PathBuf")]
pub struct RepoRoot(PathBuf);

impl TryFrom<PathBuf> for RepoRoot {
    type Error = PathError;

    fn try_from(path: PathBuf) -> Result<Self, PathError> {
        Self::new(path)
    }
}

impl From<RepoRoot> for PathBuf {
    fn from(root: RepoRoot) -> Self {
        root.0
    }
}

impl RepoRoot {
    pub fn new(path: PathBuf) -> Result<Self, PathError> {
        let path = absolute(path)?;
        if path.file_name().is_none() {
            return Err(PathError::NoName(path));
        }
        Ok(Self(path))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn name(&self) -> Cow<'_, str> {
        self.0
            .file_name()
            .map_or(Cow::Borrowed(""), |n| n.to_string_lossy())
    }
}

/// A directory named after the agent it is for.
pub trait AgentDir {
    fn agent(&self) -> &AgentName;
}

impl AgentDir for AgentWorktree {
    fn agent(&self) -> &AgentName {
        &self.name
    }
}

impl AgentDir for OwnFolder {
    fn agent(&self) -> &AgentName {
        &self.name
    }
}

/// `<root>/.no-repo/<agent name>`, where an agent with no repo works. Only
/// [`Layout`] constructs these.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OwnFolder {
    path: PathBuf,
    name: AgentName,
}

impl OwnFolder {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn name(&self) -> &AgentName {
        &self.name
    }
}

/// Proof that this start made the folder, so it may delete it again.
#[derive(Debug)]
pub(crate) struct ClaimedFolder(OwnFolder);

impl ClaimedFolder {
    pub(crate) fn folder(&self) -> &OwnFolder {
        &self.0
    }

    /// Deletes it, and fails when something is in it.
    pub(crate) fn unclaim(self) -> io::Result<()> {
        std::fs::remove_dir(self.0.path)
    }
}

/// A directory git may be asked the repo of: never one in
/// [`own_folders_dir`](Layout::own_folders_dir), since what an agent with no
/// repo made in its folder is none.
#[derive(Debug, Clone, Copy)]
pub struct Searchable<'a>(&'a Path);

impl<'a> Searchable<'a> {
    pub fn path(self) -> &'a Path {
        self.0
    }
}

/// `<root>/<repo dir>/<agent name>`. Only [`Layout`] constructs these, so the
/// path always lies directly under the worktrees root.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AgentWorktree {
    path: PathBuf,
    name: AgentName,
}

impl AgentWorktree {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn name(&self) -> &AgentName {
        &self.name
    }

    pub fn searchable(&self) -> Searchable<'_> {
        Searchable(&self.path)
    }

    /// What's at the worktree's path.
    pub fn state(&self) -> WorktreeState {
        let dot_git = self.path.join(".git");
        if dot_git.is_dir() {
            // A clone placed under the worktrees root rather than a linked
            // worktree. It's a checkout all the same.
            return WorktreeState::Ready;
        }
        let Ok(link) = std::fs::read_to_string(&dot_git) else {
            return WorktreeState::Gone;
        };
        let Some(admin) = link
            .lines()
            .find_map(|line| line.strip_prefix("gitdir: "))
            .map(|dir| self.path.join(dir.trim()))
        else {
            return WorktreeState::Unlinked(Unlink::RepoUnreachable);
        };
        if !admin.is_dir() {
            let repo_reachable = admin
                .parent()
                .and_then(Path::parent)
                .is_some_and(Path::is_dir);
            return WorktreeState::Unlinked(if repo_reachable {
                Unlink::RepoReachable
            } else {
                Unlink::RepoUnreachable
            });
        }
        // `git worktree add` writes `locked` with this reason into the
        // admin dir while it checks the files out (builtin/worktree.c,
        // add_worktree), so the directory fills in behind a `.git` file
        // that's already there. The reason is translated, so this holds
        // for adds run under the C locale, which `agent`'s own are.
        let initialising = std::fs::read_to_string(admin.join("locked"))
            .is_ok_and(|reason| reason.trim() == "initializing");
        if initialising {
            WorktreeState::Initialising
        } else {
            WorktreeState::Ready
        }
    }
}

/// Why a worktree's admin dir can't be found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unlink {
    /// The repo's `.git` is there but has no entry for this worktree: it was
    /// pruned or half removed, so the directory is leftover junk.
    RepoReachable,
    /// The repo's `.git` can't be reached, as when the repo moved or its
    /// drive isn't mounted, so the agent may be live.
    RepoUnreachable,
}

/// What an agent worktree's directory holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorktreeState {
    /// A finished checkout.
    Ready,
    /// `git worktree add` is still filling it in.
    Initialising,
    /// A `.git` file whose admin dir is gone: pruned, or the repo moved
    /// without a repair.
    Unlinked(Unlink),
    /// No `.git`: a directory left behind by a removal.
    Gone,
}

/// Whether an entry of the worktrees root is one of `agent`'s own rather than
/// a repo's.
pub(crate) fn is_hidden(name: &OsStr) -> bool {
    name.to_string_lossy().starts_with('.')
}

fn refuse_link(dir: &Path) -> io::Result<()> {
    if std::fs::symlink_metadata(dir).is_ok_and(|found| found.is_symlink()) {
        return Err(io::Error::other("it is a link"));
    }
    Ok(())
}

fn default_root(installed: &str) -> String {
    if installed == command::APP {
        "worktrees".into()
    } else {
        format!("{installed}-worktrees")
    }
}

/// Where agent worktrees live on disk.
#[derive(Debug, Clone)]
pub struct Layout {
    root: PathBuf,
}

impl Layout {
    pub fn new(root: PathBuf) -> Result<Self, PathError> {
        Ok(Self {
            root: absolute(root)?,
        })
    }

    /// `$AGENT_WORKTREES`, defaulting to `~/worktrees`, or for an install
    /// under another name `$<NAME>_WORKTREES` and `~/<name>-worktrees`.
    pub fn from_env() -> Result<Self, PathError> {
        let root = match std::env::var_os(command::variable("WORKTREES")) {
            Some(root) => PathBuf::from(root),
            None => home()?.join(default_root(command::installed())),
        };
        Self::linked(root)
    }

    /// A root that may be reached through links. Git and the kernel name
    /// what is under it by its real path, so that is the one kept.
    fn linked(root: PathBuf) -> Result<Self, PathError> {
        Self::followed(root, SOURCE_BUDGET, resolved)
    }

    /// The root as `follow` finds it, or as it was given when that takes
    /// longer than `limit`: every command starts here, and a root on a hung
    /// mount must not hang them all.
    fn followed(
        root: PathBuf,
        limit: Duration,
        follow: impl FnOnce(&Path) -> PathBuf + Send + 'static,
    ) -> Result<Self, PathError> {
        let given = absolute(root)?;
        let path = given.clone();
        let root =
            bounded("resolving the worktrees root", limit, move || follow(&path)).unwrap_or(given);
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The directory for a repo's agents. A leading `.` becomes `_`, so
    /// dot-named repos (`~/.config`) aren't hidden and can't be `.trash`.
    fn repo_dir(repo: &RepoRoot) -> String {
        let name = repo.name();
        match name.strip_prefix('.') {
            Some(rest) => format!("_{rest}"),
            None => name.into_owned(),
        }
    }

    pub fn worktree(&self, repo: &RepoRoot, name: AgentName) -> AgentWorktree {
        let path = self.root.join(Self::repo_dir(repo)).join(name.as_str());
        AgentWorktree { path, name }
    }

    /// The agent worktree whose directory is exactly `path`.
    pub fn worktree_at(&self, path: &Path) -> Option<AgentWorktree> {
        self.enclosing(path).filter(|wt| wt.path == path)
    }

    /// The agent worktree containing `path`, with what's there.
    pub fn enclosing_state(&self, path: &Path) -> Option<(AgentWorktree, WorktreeState)> {
        self.enclosing(path).map(|wt| {
            let state = wt.state();
            (wt, state)
        })
    }

    /// The agent worktree containing `path` (or equal to it), by its path
    /// alone.
    pub fn enclosing(&self, path: &Path) -> Option<AgentWorktree> {
        let mut components = path.strip_prefix(&self.root).ok()?.components();
        let (Some(Component::Normal(repo)), Some(Component::Normal(name))) =
            (components.next(), components.next())
        else {
            return None;
        };
        if is_hidden(repo) {
            return None;
        }
        let name: AgentName = name.to_str()?.parse().ok()?;
        Some(AgentWorktree {
            path: self.root.join(repo).join(name.as_str()),
            name,
        })
    }

    /// Every agent worktree that's there: finished, or unlinked from a
    /// moved repo, which is still the agent's directory to list, attach
    /// and remove. One git is still creating isn't listed yet.
    pub fn scan(&self) -> io::Result<Vec<AgentWorktree>> {
        Ok(self
            .scan_states()?
            .into_iter()
            .filter(|(_, state)| matches!(state, WorktreeState::Ready | WorktreeState::Unlinked(_)))
            .map(|(wt, _)| wt)
            .collect())
    }

    /// Every directory shaped like an agent worktree, with what's there.
    pub fn scan_states(&self) -> io::Result<Vec<(AgentWorktree, WorktreeState)>> {
        let repos = match std::fs::read_dir(&self.root) {
            Ok(repos) => repos,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut found = Vec::new();
        for repo in repos {
            let repo = repo?;
            if is_hidden(&repo.file_name()) || !repo.file_type()?.is_dir() {
                continue;
            }
            for agent in std::fs::read_dir(repo.path())? {
                let path = agent?.path();
                found.extend(self.worktree_at(&path).map(|wt| {
                    let state = wt.state();
                    (wt, state)
                }));
            }
        }
        found.sort_by(|a, b| a.0.path.cmp(&b.0.path));
        Ok(found)
    }

    /// Every directory named `name` under any repo, with what's there.
    pub fn named(&self, name: &AgentName) -> io::Result<Vec<(AgentWorktree, WorktreeState)>> {
        Ok(self
            .scan_states()?
            .into_iter()
            .filter(|(wt, _)| &wt.name == name)
            .collect())
    }

    pub fn own_folders_dir(&self) -> PathBuf {
        self.root.join(OWN_FOLDERS_DIR)
    }

    pub fn own_folder(&self, name: AgentName) -> OwnFolder {
        OwnFolder {
            path: self.own_folders_dir().join(name.as_str()),
            name,
        }
    }

    /// Whether `path` is under [`own_folders_dir`](Self::own_folders_dir), by
    /// its path alone.
    pub(crate) fn among_own_folders(&self, path: &Path) -> bool {
        path.starts_with(self.own_folders_dir())
    }

    /// `None` for a path among the own folders.
    pub fn searchable<'a>(&self, path: &'a Path) -> Option<Searchable<'a>> {
        (!self.among_own_folders(path)).then_some(Searchable(path))
    }

    /// The folder containing `path` (or equal to it), by its path alone.
    pub fn enclosing_folder(&self, path: &Path) -> Option<OwnFolder> {
        let inside = path.strip_prefix(self.own_folders_dir()).ok()?;
        let Component::Normal(name) = inside.components().next()? else {
            return None;
        };
        Some(self.own_folder(name.to_str()?.parse().ok()?))
    }

    /// The own folder whose directory is exactly `path`.
    pub fn own_folder_at(&self, path: &Path) -> Option<OwnFolder> {
        self.enclosing_folder(path)
            .filter(|folder| folder.path == path)
    }

    /// Every folder of an agent with no repo that's there, by name. Fails when
    /// the directory they are in is a link, since what is past it isn't ours.
    pub fn own_folders(&self) -> io::Result<Vec<OwnFolder>> {
        let dir = self.own_folders_dir();
        refuse_link(&dir)?;
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) => {
                return match e.kind() {
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => Ok(Vec::new()),
                    _ => Err(e),
                };
            }
        };
        let mut found = Vec::new();
        for entry in entries {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                found.extend(self.enclosing_folder(&entry.path()));
            }
        }
        found.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(found)
    }

    /// Makes the folder of `name`, which only one of several starts at once can
    /// do. `None` when something is already there. The directory it goes in is
    /// made when missing.
    pub(crate) fn claim_folder(&self, name: AgentName) -> io::Result<Option<ClaimedFolder>> {
        let dir = self.own_folders_dir();
        refuse_link(&dir)?;
        std::fs::create_dir_all(&dir)?;
        let folder = self.own_folder(name);
        match std::fs::create_dir(&folder.path) {
            Ok(()) => Ok(Some(ClaimedFolder(folder))),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn trash(&self) -> PathBuf {
        self.root.join(TRASH_DIR)
    }

    /// A fresh path in the trash dir. It shares a filesystem with every
    /// worktree, so moving a worktree there is an atomic rename.
    pub fn trash_slot(&self, name: &AgentName) -> TrashSlot {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        TrashSlot(self.trash().join(format!("{name}-{nanos}")))
    }
}

/// A path inside [`Layout::trash`]. Only the layout constructs these.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashSlot(PathBuf);

impl TrashSlot {
    pub fn path(&self) -> &Path {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PATIENCE;

    fn layout() -> Layout {
        Layout::new("/w".into()).expect("absolute")
    }

    fn repo(path: &str) -> RepoRoot {
        RepoRoot::new(path.into()).expect("absolute")
    }

    #[test]
    fn worktree_paths_stay_under_the_root() {
        let wt = layout().worktree(&repo("/src/api"), "fix".parse().expect("parses"));
        assert_eq!(wt.path(), Path::new("/w/api/fix"));
    }

    #[test]
    fn enclosing_finds_the_agent_worktree_around_a_path() {
        let wt = layout()
            .enclosing(Path::new("/w/api/fix/src/main.rs"))
            .expect("succeeds");
        assert_eq!(wt.path(), Path::new("/w/api/fix"));
        assert_eq!(wt.name().as_str(), "fix");
    }

    #[test]
    fn a_root_behind_a_link_is_known_by_its_real_path_before_and_after_it_exists() {
        let tmp = tempfile::tempdir().expect("a temp dir");
        let real = tmp.path().canonicalize().expect("exists").join("real");
        std::fs::create_dir(&real).expect("creates");
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).expect("links");
        let followed = |root| Layout::followed(root, PATIENCE, resolved);
        let root = || followed(link.join("w")).expect("absolute").root;
        assert_eq!(root(), real.join("w"));
        std::fs::create_dir(real.join("w")).expect("creates");
        assert_eq!(root(), real.join("w"));
        assert!(followed("w".into()).is_err());
    }

    #[test]
    fn a_root_that_never_resolves_is_kept_as_given() {
        let (release, held) = std::sync::mpsc::channel::<()>();
        let layout = Layout::followed("/w".into(), Duration::from_millis(20), move |path| {
            let _ = held.recv();
            path.join("late")
        })
        .expect("absolute");
        assert_eq!(layout.root(), Path::new("/w"));
        drop(release);
    }

    #[test]
    fn a_worktree_git_is_still_creating_isnt_scanned() {
        let tmp = tempfile::tempdir().expect("a temp dir");
        let layout = Layout::new(tmp.path().join("w")).expect("absolute");
        let admin = tmp.path().join("repo/.git/worktrees/new");
        std::fs::create_dir_all(&admin).expect("creates");
        let new = layout.root().join("api/new");
        std::fs::create_dir_all(&new).expect("creates");
        let link = |gitdir: &str| {
            std::fs::write(new.join(".git"), format!("gitdir: {gitdir}\n")).expect("writes");
        };
        link(&admin.display().to_string());
        std::fs::write(admin.join("locked"), "initializing\n").expect("writes");
        let wt = layout.worktree_at(&new).expect("an agent worktree");
        assert_eq!(wt.state(), WorktreeState::Initialising);
        assert!(layout.scan().expect("scans").is_empty(), "not listed yet");
        assert_eq!(
            layout
                .named(&"new".parse().expect("parses"))
                .expect("scans"),
            vec![(wt.clone(), WorktreeState::Initialising)],
            "but findable by name, with its state"
        );

        // A relative gitdir, as `--relative-paths` writes, resolves from
        // the worktree.
        link("../../../repo/.git/worktrees/new");
        assert_eq!(wt.state(), WorktreeState::Initialising);

        std::fs::write(admin.join("locked"), "added with --lock\n").expect("writes");
        assert_eq!(wt.state(), WorktreeState::Ready, "other locks don't count");
        std::fs::write(admin.join("locked"), "").expect("writes");
        assert_eq!(wt.state(), WorktreeState::Ready);
        std::fs::remove_file(admin.join("locked")).expect("removes");
        assert_eq!(wt.state(), WorktreeState::Ready);
        assert_eq!(layout.scan().expect("scans").len(), 1);

        std::fs::remove_dir_all(&admin).expect("removes");
        assert_eq!(
            wt.state(),
            WorktreeState::Unlinked(Unlink::RepoReachable),
            "the admin dir is gone and the repo isn't"
        );
        std::fs::remove_dir_all(tmp.path().join("repo")).expect("removes");
        assert_eq!(
            wt.state(),
            WorktreeState::Unlinked(Unlink::RepoUnreachable),
            "the repo is gone too"
        );
        std::fs::remove_file(new.join(".git")).expect("removes");
        assert_eq!(wt.state(), WorktreeState::Gone);
        std::fs::create_dir(new.join(".git")).expect("creates");
        assert_eq!(
            wt.state(),
            WorktreeState::Ready,
            "a clone is a checkout too"
        );
    }

    #[test]
    fn worktree_at_only_matches_the_worktree_itself() {
        assert!(layout().worktree_at(Path::new("/w/api/fix")).is_some());
        assert!(layout().worktree_at(Path::new("/w/api/fix/src")).is_none());
    }

    #[test]
    fn paths_outside_agent_worktrees_are_rejected() {
        for path in [
            "/elsewhere/api/fix",
            "/w/api",
            "/w/.trash/fix-1",
            "/w/api/.hidden",
        ] {
            assert!(layout().enclosing(Path::new(path)).is_none(), "{path}");
        }
    }

    #[test]
    fn own_folders_are_the_directories_in_no_repo_whatever_is_in_them() {
        let tmp = tempfile::tempdir().expect("a temp dir");
        let layout = Layout::new(tmp.path().join("w")).expect("absolute");
        assert_eq!(layout.own_folders().expect("scans"), []);
        let dir = layout.root().join(".no-repo");
        for made in ["stats/.git", "empty", ".hidden", "stats/sub"] {
            std::fs::create_dir_all(dir.join(made)).expect("creates");
        }
        std::fs::write(dir.join("file"), "").expect("writes");
        std::os::unix::fs::symlink(tmp.path(), dir.join("link")).expect("links");
        let folder = |name: &str| layout.own_folder(name.parse().expect("parses"));
        assert_eq!(folder("stats").path(), dir.join("stats"));
        assert_eq!(
            layout.own_folders().expect("scans"),
            [folder("empty"), folder("stats")]
        );
        assert_eq!(layout.scan_states().expect("scans"), []);
    }

    #[test]
    fn own_folders_past_a_link_are_an_error_and_never_listed() {
        let tmp = tempfile::tempdir().expect("a temp dir");
        let layout = Layout::new(tmp.path().join("w")).expect("absolute");
        std::fs::create_dir(layout.root()).expect("creates");
        std::fs::create_dir_all(tmp.path().join("outside/mine")).expect("creates");
        for to in ["outside", "nowhere"] {
            let link = layout.own_folders_dir();
            std::os::unix::fs::symlink(tmp.path().join(to), &link).expect("links");
            assert!(layout.own_folders().is_err(), "{to}");
            let name = "stats".parse().expect("parses");
            assert!(layout.claim_folder(name).is_err(), "{to}");
            assert!(!tmp.path().join(to).join("stats").exists());
            std::fs::remove_file(link).expect("deletes");
        }
    }

    #[test]
    fn only_one_of_the_starts_that_want_a_folder_makes_it() {
        let tmp = tempfile::tempdir().expect("a temp dir");
        let layout = Layout::new(tmp.path().join("w")).expect("absolute");
        let together = std::sync::Barrier::new(8);
        let mut made = std::thread::scope(|scope| {
            let starts: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        together.wait();
                        let name = "stats".parse().expect("parses");
                        layout.claim_folder(name).expect("claims")
                    })
                })
                .collect();
            let claims = starts.into_iter().map(|s| s.join().expect("ends"));
            claims.flatten().collect::<Vec<_>>()
        });
        let claimed = made.pop().expect("one claims it");
        assert_eq!(made.len(), 0);
        let path = claimed.folder().path().to_path_buf();
        claimed.unclaim().expect("deletes");
        assert!(!path.exists());
    }

    #[test]
    fn a_folder_something_was_put_in_is_not_unclaimed() {
        let tmp = tempfile::tempdir().expect("a temp dir");
        let layout = Layout::new(tmp.path().join("w")).expect("absolute");
        let name = "stats".parse().expect("parses");
        let claimed = layout.claim_folder(name).expect("claims").expect("is free");
        let file = claimed.folder().path().join("a");
        std::fs::write(&file, "x").expect("writes");
        assert!(claimed.unclaim().is_err());
        assert!(file.exists());
    }

    #[test]
    fn a_path_in_an_own_folder_is_that_folders_and_in_no_worktree() {
        let stats = layout().own_folder("stats".parse().expect("parses"));
        for path in ["/w/.no-repo/stats", "/w/.no-repo/stats/api/fix"] {
            let path = Path::new(path);
            assert_eq!(layout().enclosing_folder(path), Some(stats.clone()));
            assert_eq!(layout().enclosing(path), None);
            assert!(layout().searchable(path).is_none());
        }
        for path in [
            "/w/.no-repo",
            "/w/api/stats",
            "/w/.no-repo/.x",
            "/elsewhere",
        ] {
            assert_eq!(layout().enclosing_folder(Path::new(path)), None, "{path}");
        }
    }

    #[test]
    fn dot_named_repos_get_visible_directories() {
        let wt = layout().worktree(&repo("/home/d/.config"), "fix".parse().expect("parses"));
        assert_eq!(wt.path(), Path::new("/w/_config/fix"));
        assert_eq!(layout().worktree_at(wt.path()), Some(wt));
        let trash = layout().worktree(&repo("/src/.trash"), "x".parse().expect("parses"));
        assert!(!trash.path().starts_with(layout().trash()));
    }

    #[test]
    fn typed_paths_expand_home_and_anchor_relative_ones() {
        let home = home().expect("HOME");
        let base = Path::new("/w/api/fix");
        assert_eq!(
            typed_path("~/code", base, Some(&home)),
            Some(Typed::Path(home.join("code")))
        );
        assert_eq!(
            typed_path("~", base, Some(&home)),
            Some(Typed::Path(home.clone()))
        );
        assert_eq!(
            typed_path("~bob/x", base, Some(&home)),
            Some(Typed::Unsupported)
        );
        assert_eq!(
            typed_path("../other", base, Some(&home)),
            Some(Typed::Path(base.join("../other")))
        );
        assert_eq!(
            typed_path("/srv", base, Some(&home)),
            Some(Typed::Path("/srv".into()))
        );
        assert_eq!(typed_path("api", base, Some(&home)), None);
    }

    #[test]
    fn normalising_folds_dots_without_the_filesystem() {
        assert_eq!(normalise(Path::new("/a/b/../c/./d")), Path::new("/a/c/d"));
        assert_eq!(normalise(Path::new("/../a")), Path::new("/a"));
        assert_eq!(normalise(Path::new("a/../../b")), Path::new("b"));
    }

    #[test]
    fn relative_roots_are_rejected() {
        assert!(Layout::new("worktrees".into()).is_err());
        assert!(RepoRoot::new("src/api".into()).is_err());
    }
}
