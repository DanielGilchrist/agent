//! What an agent with no repo leaves in its folder and its scratch directory,
//! which exists nowhere else.

use std::collections::{HashSet, VecDeque};
use std::ffi::OsString;
use std::fmt;
use std::fs::FileType;
use std::io;
use std::num::NonZeroUsize;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::ops::{Error, Services};
use crate::paths::{Layout, OwnFolder};
use crate::ports::{Harness, Maker, NestedRepos};
use crate::process::parallel_map;
use crate::several::Several;
use crate::tenancy::SessionFate;

pub mod own_repo;

/// Once this many files were found no other folder is read.
const COUNTED: usize = 50_000;

pub fn plural(n: impl Into<usize>, one: &str, many: &str) -> String {
    let n = n.into();
    format!("{n} {}", if n == 1 { one } else { many })
}

/// `50000` as `50,000`.
pub fn grouped(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// In decimal units, as Finder counts them.
fn sized(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if let Ok(few @ ..1000) = usize::try_from(bytes) {
        return plural(few, "byte", "bytes");
    }
    let tenths_of = |divisor: u128| (u128::from(bytes) * 10 + divisor / 2) / divisor;
    let mut divisor = 1000;
    let mut unit = 0;
    while tenths_of(divisor) >= 9_995 && unit + 1 < UNITS.len() {
        divisor *= 1000;
        unit += 1;
    }
    let tenths = tenths_of(divisor);
    if tenths < 100 {
        format!("{}.{} {}", tenths / 10, tenths % 10, UNITS[unit])
    } else {
        format!("{} {}", tenths / 10, UNITS[unit])
    }
}

/// How many files a directory holds, links to files or folders included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tally {
    Exact {
        files: NonZeroUsize,
        bytes: u64,
    },
    /// Too many to count.
    Over,
}

impl Tally {
    pub fn count(self) -> FileCount {
        match self {
            Self::Exact { files, .. } => FileCount::Exact(files),
            Self::Over => FileCount::Over,
        }
    }

    /// `None` when they weren't all counted.
    pub fn size(self) -> Option<String> {
        match self {
            Self::Exact { bytes, .. } => Some(sized(bytes)),
            Self::Over => None,
        }
    }
}

/// A [`Tally`] with no size, or several together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileCount {
    Exact(NonZeroUsize),
    /// More than are counted of one directory.
    Over,
}

impl FileCount {
    #[must_use]
    pub fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::Exact(files), Self::Exact(more)) => {
                Self::Exact(files.saturating_add(more.get()))
            }
            (Self::Over, _) | (_, Self::Over) => Self::Over,
        }
    }
}

impl fmt::Display for FileCount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exact(NonZeroUsize::MIN) => f.write_str("1 file"),
            Self::Exact(files) => write!(f, "{} files", grouped(files.get())),
            Self::Over => write!(f, "more than {} files", grouped(COUNTED)),
        }
    }
}

/// A git repo found inside an agent's folder or scratch directory. Only
/// looking through one makes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NestedRepo {
    path: PathBuf,
    folder: PathBuf,
    scratch: Option<PathBuf>,
}

impl NestedRepo {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Every directory this removal deletes. What the repo keeps outside
    /// them stays.
    pub fn deleted(&self) -> impl Iterator<Item = &Path> {
        std::iter::once(self.folder.as_path()).chain(self.scratch.as_deref())
    }

    /// For tests of a `Vcs` outside this crate.
    #[cfg(any(test, feature = "testing"))]
    pub fn for_testing(path: PathBuf, folder: PathBuf, scratch: Option<PathBuf>) -> Self {
        Self {
            path,
            folder,
            scratch,
        }
    }
}

/// Work in a [`NestedRepo`] that would be lost, by kind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Work {
    pub uncommitted_files: usize,
    pub unpushed_commits: usize,
    pub stashes: usize,
}

/// [`Work`] that aren't all zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unsaved(Work);

impl Unsaved {
    pub fn of(work: Work) -> Option<Self> {
        (work != Work::default()).then_some(Self(work))
    }

    fn covers(self, now: Self) -> bool {
        now.0.uncommitted_files <= self.0.uncommitted_files
            && now.0.unpushed_commits <= self.0.unpushed_commits
            && now.0.stashes <= self.0.stashes
    }
}

impl fmt::Display for Unsaved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let said: Vec<String> = [
            (
                self.0.uncommitted_files,
                "uncommitted file",
                "uncommitted files",
            ),
            (
                self.0.unpushed_commits,
                "unpushed commit",
                "unpushed commits",
            ),
            (self.0.stashes, "stash", "stashes"),
        ]
        .into_iter()
        .filter_map(|(n, one, many)| Some(plural(NonZeroUsize::new(n)?, one, many)))
        .collect();
        match said.as_slice() {
            [rest @ .., last] if !rest.is_empty() => write!(f, "{} and {last}", rest.join(", ")),
            _ => f.write_str(&said.concat()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepoWork {
    Unsaved(Unsaved),
    /// Git couldn't say.
    Unknown,
}

impl RepoWork {
    /// `None` when it has none.
    fn of(vcs: &dyn NestedRepos, repo: &NestedRepo) -> Option<Self> {
        match vcs.unsaved(repo) {
            Ok(unsaved) => unsaved.map(Self::Unsaved),
            Err(_) => Some(Self::Unknown),
        }
    }
}

impl fmt::Display for RepoWork {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsaved(unsaved) => write!(f, "has {unsaved}"),
            Self::Unknown => f.write_str("can't be checked for unpushed work"),
        }
    }
}

/// A repo whose work would be lost with the directory it is in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoLoss {
    repo: NestedRepo,
    /// Relative to the directory of `place`.
    inside: PathBuf,
    place: Place,
    work: RepoWork,
}

impl RepoLoss {
    /// The repo as the user knows it: by its path in the folder.
    pub fn label(&self) -> String {
        match self.place {
            Place::Folder if self.inside.as_os_str().is_empty() => "its folder's repo".to_string(),
            Place::Folder => self.inside.display().to_string(),
            Place::Scratch => Path::new("scratch")
                .join(&self.inside)
                .display()
                .to_string(),
        }
    }

    pub fn work(&self) -> RepoWork {
        self.work
    }

    /// What is lost, to follow its label.
    pub fn loses(&self) -> String {
        self.work.to_string()
    }

    fn covers(&self, now: &Self) -> bool {
        self.repo.path == now.repo.path
            && match (self.work, now.work) {
                (RepoWork::Unknown, _) => true,
                (RepoWork::Unsaved(_), RepoWork::Unknown) => false,
                (RepoWork::Unsaved(shown), RepoWork::Unsaved(now)) => shown.covers(now),
            }
    }
}

impl fmt::Display for RepoLoss {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.label(), self.loses())
    }
}

/// Which of an agent's directories.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Folder,
    Scratch,
}

/// What a look at an agent's directories couldn't see.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gap {
    /// Some of its folders can't be read.
    Unreadable(Place),
    /// There were too many files to look everywhere for repos.
    Unsearched,
}

impl fmt::Display for Gap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unreadable(Place::Folder) => "part of its folder couldn't be read",
            Self::Unreadable(Place::Scratch) => "part of its scratch directory couldn't be read",
            Self::Unsearched => "not all the files were checked for repos",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Held<'a> {
    Nothing,
    /// Only folders, or what git keeps.
    NoFiles,
    /// No files were found, and not all of its folders could be read.
    Unread,
    Files {
        tally: Tally,
        /// The names of all that is directly in it, sorted.
        top: &'a Several<OsString>,
    },
}

/// Which directory is at an agent's folder, so another one put there since is
/// told apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Inode {
    device: u64,
    number: FileNumber,
}

/// What a disk knows a directory by, which renaming it doesn't change. It says
/// nothing of which disk, since that can be numbered anew when it is mounted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FileNumber(u64);

impl FileNumber {
    /// Of the directory at `path`, if there is one.
    pub(crate) fn of(path: &Path) -> Option<Self> {
        let found = std::fs::symlink_metadata(path).ok()?;
        found.is_dir().then(|| Self(found.ino()))
    }
}

impl Inode {
    /// Refused when `folder` isn't a directory in the own folders, which a
    /// link anywhere on the way there would make it.
    pub(crate) fn of(layout: &Layout, folder: &OwnFolder) -> Result<Self, Error> {
        let changed = || Error::Changed(folder.name().session());
        let folders = layout.own_folders();
        let folders = folders.map_err(reading(&layout.own_folders_dir()))?;
        if !folders.contains(folder) {
            return Err(changed());
        }
        let found = there(std::fs::symlink_metadata(folder.path()));
        let found = found.map_err(reading(folder.path()))?;
        let found = found.filter(std::fs::Metadata::is_dir);
        let found = found.ok_or_else(changed)?;
        Ok(Self {
            device: found.dev(),
            number: FileNumber(found.ino()),
        })
    }

    pub(crate) fn number(self) -> FileNumber {
        self.number
    }

    pub(crate) fn is_on_the_disk_of(self, other: &std::fs::Metadata) -> bool {
        self.device == other.dev()
    }
}

/// What deleting an agent's folder and scratch directory loses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contents {
    inode: Inode,
    /// The names of all that is directly in the folder, sorted.
    top: Option<Several<OsString>>,
    folder: Listing,
    /// Less what the harness made. `None` when there is none, or it stays.
    scratch: Option<Listing>,
    repos: Vec<RepoLoss>,
}

impl Contents {
    /// Reads both directories without following links, and asks git about
    /// the repos in them. It can take seconds.
    pub(crate) fn look(
        svc: Services<'_>,
        folder: &OwnFolder,
        fate: &SessionFate,
    ) -> Result<Self, Error> {
        let name = folder.name().session();
        let inode = Inode::of(svc.layout, folder)?;
        let walked = Walked::through(folder.path(), COUNTED, |_| Maker::Agent)?
            .ok_or_else(|| Error::Changed(name.clone()))?;
        let scratch = match fate {
            SessionFate::Goes => svc.store.existing_scratch(&name)?,
            SessionFate::GoesButScratch | SessionFate::GoesAlone(_) | SessionFate::Stays(_) => None,
        };
        let harnesses = svc.harnesses.all();
        let maker = |inside: &Path| {
            let made = |harness: &&dyn Harness| harness.maker(inside) == Maker::Harness;
            if harnesses.iter().any(made) {
                Maker::Harness
            } else {
                Maker::Agent
            }
        };
        let scratch = match scratch {
            Some(path) => Walked::through(&path, COUNTED, maker)?.map(|walked| (path, walked)),
            None => None,
        };
        let (scratch_dir, scratch, in_scratch) = match scratch {
            Some((path, walked)) => (Some(path), Some(walked.listing), walked.repos),
            None => (None, None, Vec::new()),
        };
        let in_folder = walked.repos.into_iter().map(|at| (Place::Folder, at));
        let in_scratch = in_scratch.into_iter().map(|at| (Place::Scratch, at));
        let repos: Vec<(Place, PathBuf)> = in_folder.chain(in_scratch).collect();
        let losses = parallel_map(&repos, |(place, path)| {
            let repo = NestedRepo {
                path: path.clone(),
                folder: folder.path().to_path_buf(),
                scratch: scratch_dir.clone(),
            };
            let work = RepoWork::of(svc.vcs, &repo)?;
            let root = match place {
                Place::Folder => Some(folder.path()),
                Place::Scratch => scratch_dir.as_deref(),
            };
            let inside = root.and_then(|root| path.strip_prefix(root).ok());
            Some(RepoLoss {
                inside: inside.unwrap_or(path).to_path_buf(),
                repo,
                place: *place,
                work,
            })
        });
        Ok(Self {
            inode,
            top: Several::of(walked.top),
            folder: walked.listing,
            scratch,
            repos: losses.into_iter().flatten().collect(),
        })
    }

    pub fn folder(&self) -> Held<'_> {
        match (&self.top, self.folder.tally()) {
            (None, _) => Held::Nothing,
            (Some(top), Some(tally)) => Held::Files { tally, top },
            (Some(_), None) if self.folder.unreadable.is_empty() => Held::NoFiles,
            (Some(_), None) => Held::Unread,
        }
    }

    /// `None` when it has no files of the agent's, or stays.
    pub fn scratch(&self) -> Option<Tally> {
        self.scratch.as_ref().and_then(Listing::tally)
    }

    pub fn repos(&self) -> &[RepoLoss] {
        &self.repos
    }

    pub fn gaps(&self) -> Vec<Gap> {
        let listings = || {
            let scratch = self.scratch.iter().map(|listing| (Place::Scratch, listing));
            std::iter::once((Place::Folder, &self.folder)).chain(scratch)
        };
        let unreadable = listings()
            .filter(|(_, listing)| !listing.unreadable.is_empty())
            .map(|(place, _)| Gap::Unreadable(place));
        let unsearched = listings().any(|(_, listing)| !listing.unreached.is_empty());
        unreadable
            .chain(unsearched.then_some(Gap::Unsearched))
            .collect()
    }

    /// Whether `now` is the same folder and loses nothing that this doesn't
    /// say.
    pub(crate) fn covers(&self, now: &Self) -> bool {
        let scratch = match (&self.scratch, &now.scratch) {
            (_, None) => true,
            (None, Some(now)) => now.is_empty(),
            (Some(shown), Some(now)) => shown.covers(now),
        };
        self.inode == now.inode
            && self.folder.covers(&now.folder)
            && scratch
            && now
                .repos
                .iter()
                .all(|now| self.repos.iter().any(|shown| shown.covers(now)))
    }

    /// Whether `folder` is still the one this is of, whatever is in it.
    pub(crate) fn is_of(&self, layout: &Layout, folder: &OwnFolder) -> Result<bool, Error> {
        Ok(self.inode == Inode::of(layout, folder)?)
    }
}

/// The files in a directory, links to files or folders included, by their
/// paths inside it. What git keeps in a `.git` isn't among them: the repo it
/// is of says what that loses.
///
/// Past the limit only the paths of the folders not reached yet are known.
/// Agreeing to lose more files than could be counted is agreeing to lose
/// whatever is in those, so a file written there since isn't noticed. One
/// written in any folder that was read is.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Listing {
    files: HashSet<PathBuf>,
    /// `None` past the limit.
    bytes: Option<u64>,
    unreached: HashSet<PathBuf>,
    unreadable: HashSet<PathBuf>,
}

impl Listing {
    fn tally(&self) -> Option<Tally> {
        let files = NonZeroUsize::new(self.files.len())?;
        Some(match self.bytes {
            Some(bytes) => Tally::Exact { files, bytes },
            None => Tally::Over,
        })
    }

    fn is_empty(&self) -> bool {
        self.files.is_empty() && self.unreached.is_empty() && self.unreadable.is_empty()
    }

    fn covers(&self, now: &Self) -> bool {
        let in_unread = |path: &PathBuf| {
            path.ancestors()
                .any(|dir| self.unreached.contains(dir) || self.unreadable.contains(dir))
        };
        now.files
            .iter()
            .all(|file| self.files.contains(file) || in_unread(file))
            && now.unreached.iter().all(in_unread)
            && now.unreadable.iter().all(in_unread)
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Walked {
    listing: Listing,
    top: Vec<OsString>,
    /// The directories with a `.git` in them.
    repos: Vec<PathBuf>,
}

/// Whether an entry of a directory is work, and where to go on.
enum Kind {
    Folder,
    File,
    /// A socket, pipe or device, which keeps nothing.
    Passing,
}

impl Kind {
    fn of(kind: FileType) -> Self {
        if kind.is_dir() {
            Self::Folder
        } else if kind.is_file() || kind.is_symlink() {
            Self::File
        } else {
            Self::Passing
        }
    }
}

impl Walked {
    /// Nearest the top first and in the order of their names, so what isn't
    /// reached within `limit` files is the deepest, and the same each time.
    /// What `maker` says a harness made is skipped, given paths inside `root`.
    /// `None` when `root` isn't a directory.
    fn through(
        root: &Path,
        limit: usize,
        maker: impl Fn(&Path) -> Maker,
    ) -> Result<Option<Self>, Error> {
        let found = there(std::fs::symlink_metadata(root)).map_err(reading(root))?;
        if !found.is_some_and(|found| found.is_dir()) {
            return Ok(None);
        }
        let mut top = Vec::new();
        let mut repos = Vec::new();
        let mut files = HashSet::new();
        let mut unreadable = HashSet::new();
        let mut bytes = 0u64;
        let mut left = VecDeque::from([PathBuf::new()]);
        while files.len() <= limit
            && let Some(dir) = left.pop_front()
        {
            let at = root.join(&dir);
            // The agent can still be running, and deleting.
            let entries = match there(std::fs::read_dir(&at)) {
                Ok(Some(entries)) => entries,
                Ok(None) => continue,
                Err(e) if dir.as_os_str().is_empty() => return Err(reading(&at)(e)),
                Err(_) => {
                    unreadable.insert(dir);
                    continue;
                }
            };
            let mut folders = Vec::new();
            for entry in entries {
                let Ok(entry) = entry else {
                    unreadable.insert(dir.clone());
                    continue;
                };
                let inside = dir.join(entry.file_name());
                if maker(&inside) == Maker::Harness {
                    continue;
                }
                let kind = match there(entry.file_type()) {
                    Ok(Some(kind)) => Kind::of(kind),
                    Ok(None) => continue,
                    Err(_) => {
                        unreadable.insert(dir.clone());
                        Kind::File
                    }
                };
                if dir.as_os_str().is_empty() {
                    top.push(entry.file_name());
                }
                if entry.file_name() == ".git" {
                    repos.push(at.clone());
                    continue;
                }
                match kind {
                    Kind::Folder => folders.push(inside),
                    Kind::File => {
                        if files.len() <= limit {
                            match there(entry.metadata()) {
                                Ok(Some(found)) => bytes += found.len(),
                                Ok(None) => continue,
                                Err(_) => {
                                    unreadable.insert(dir.clone());
                                }
                            }
                        }
                        files.insert(inside);
                    }
                    Kind::Passing => {}
                }
            }
            folders.sort();
            left.extend(folders);
        }
        top.sort();
        repos.sort();
        Ok(Some(Self {
            listing: Listing {
                bytes: (files.len() <= limit).then_some(bytes),
                files,
                unreached: left.into_iter().collect(),
                unreadable,
            },
            top,
            repos,
        }))
    }
}

fn reading(at: &Path) -> impl FnOnce(io::Error) -> Error {
    let context = format!("reading {:?}", at.to_string_lossy());
    move |source| Error::Io { context, source }
}

/// `None` for what was deleted meanwhile.
fn there<T>(found: io::Result<T>) -> io::Result<Option<T>> {
    match found {
        Ok(found) => Ok(Some(found)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(n: usize) -> NonZeroUsize {
        NonZeroUsize::new(n).expect("not zero")
    }

    fn walk(root: &Path, limit: usize) -> Walked {
        let walked = Walked::through(root, limit, |_| Maker::Agent);
        walked.expect("reads").expect("a directory")
    }

    fn put(file: &Path) {
        std::fs::create_dir_all(file.parent().expect("a parent")).expect("creates");
        std::fs::write(file, "four").expect("writes");
    }

    #[test]
    fn a_link_is_one_file_and_nothing_past_it_is_counted_or_searched() {
        let base = tempfile::tempdir().expect("a temp dir");
        let outside = base.path().join("outside");
        std::fs::create_dir_all(outside.join("repo/.git")).expect("creates");
        std::fs::write(outside.join("big"), [0; 5000]).expect("writes");
        let root = base.path().join("root");
        put(&root.join("a"));
        std::os::unix::fs::symlink(&outside, root.join("link")).expect("links");
        let walked = walk(&root, COUNTED);
        let Some(Tally::Exact { files, bytes }) = walked.listing.tally() else {
            panic!("{walked:?}");
        };
        assert_eq!(files, n(2));
        assert!(bytes < 5000, "{bytes}");
        assert_eq!(walked.repos, [] as [PathBuf; 0]);
        assert_eq!(walked.top, ["a", "link"]);

        let linked = Walked::through(&root.join("link"), COUNTED, |_| Maker::Agent);
        assert_eq!(linked.expect("reads"), None, "a link isn't the folder");
    }

    #[test]
    fn past_the_limit_no_other_folder_is_read_and_all_that_is_at_the_top_is_named() {
        let root = tempfile::tempdir().expect("a temp dir");
        for name in ["a", "b", "c", "d"] {
            put(&root.path().join(name));
        }
        std::fs::create_dir_all(root.path().join("z/repo/.git")).expect("creates");
        let all = walk(root.path(), 4);
        let tally = Tally::Exact {
            files: n(4),
            bytes: 16,
        };
        assert_eq!(all.listing.tally(), Some(tally));
        assert_eq!(all.repos.len(), 1);
        let over = walk(root.path(), 3);
        assert_eq!(over.listing.tally(), Some(Tally::Over));
        assert_eq!(over.top, ["a", "b", "c", "d", "z"]);
        assert_eq!(over.repos, [] as [PathBuf; 0]);
        assert_eq!(over.listing.unreached, HashSet::from(["z".into()]));
    }

    #[test]
    fn what_git_keeps_is_no_file_and_holds_no_repo_but_the_repo_is_found() {
        let root = tempfile::tempdir().expect("a temp dir");
        put(&root.path().join(".git/HEAD"));
        put(&root.path().join(".git/modules/lib/.git/HEAD"));
        put(&root.path().join("linked/.git"));
        let walked = walk(root.path(), COUNTED);
        assert_eq!(walked.listing.tally(), None);
        assert_eq!(walked.repos, [root.path(), &root.path().join("linked")]);
    }

    #[test]
    fn counts_and_sizes_read_as_a_person_writes_them() {
        for (bytes, said) in [
            (0, "0 bytes"),
            (1, "1 byte"),
            (999, "999 bytes"),
            (1_000, "1.0 KB"),
            (42_400, "42 KB"),
            (999_999, "1.0 MB"),
            (42_000_000, "42 MB"),
            (1_250_000_000, "1.3 GB"),
            (5_000_000_000_000_000, "5000 TB"),
        ] {
            assert_eq!(sized(bytes), said, "{bytes}");
        }
        for (count, said) in [(1, "1"), (999, "999"), (1_000, "1,000"), (50_000, "50,000")] {
            assert_eq!(grouped(count), said);
        }
        assert_eq!(Tally::Over.count().to_string(), "more than 50,000 files");
        for (uncommitted_files, unpushed_commits, stashes, said) in [
            (1, 0, 0, "1 uncommitted file"),
            (0, 2, 1, "2 unpushed commits and 1 stash"),
            (
                2,
                1,
                3,
                "2 uncommitted files, 1 unpushed commit and 3 stashes",
            ),
        ] {
            let unsaved = Unsaved::of(Work {
                uncommitted_files,
                unpushed_commits,
                stashes,
            });
            assert_eq!(unsaved.expect("some").to_string(), said);
        }
    }

    #[test]
    fn files_of_several_directories_add_up_and_a_count_past_the_limit_wins_on_either_side() {
        let exact = |n| FileCount::Exact(NonZeroUsize::new(n).expect("some"));
        let over = FileCount::Over;
        for (one, other, both) in [
            (exact(1), exact(2), exact(3)),
            (over, exact(2), over),
            (exact(1), over, over),
            (over, over, over),
        ] {
            assert_eq!(one.and(other), both, "{one:?} and {other:?}");
        }
    }

    #[test]
    fn past_the_limit_a_new_file_is_seen_in_a_folder_that_was_read_and_not_in_one_that_wasnt() {
        let root = tempfile::tempdir().expect("a temp dir");
        let at = |inside: &str| root.path().join(inside);
        for file in ["a", "b/one", "b/two", "c/deep/one", "d/one"] {
            put(&at(file));
        }
        let shown = walk(root.path(), 2).listing;
        assert_eq!(
            shown.unreached,
            HashSet::from(["c".into(), "d".into()]),
            "b was read"
        );
        put(&at("c/deep/two"));
        put(&at("d/two"));
        assert!(shown.covers(&walk(root.path(), 2).listing));
        assert!(shown.covers(&walk(root.path(), COUNTED).listing));
        for new in ["b/three", "e/one", "new"] {
            put(&at(new));
            let now = walk(root.path(), COUNTED).listing;
            assert!(!shown.covers(&now), "{new}");
            std::fs::remove_file(at(new)).expect("deletes");
        }
        std::fs::remove_dir(at("e")).expect("deletes");
        put(&at("b/deeper/one"));
        assert!(!shown.covers(&walk(root.path(), 2).listing), "unreached");
    }

    #[test]
    fn folders_past_the_limit_in_either_directory_are_said_not_to_have_been_searched() {
        let root = tempfile::tempdir().expect("a temp dir");
        for file in ["a", "b", "z/repo/file"] {
            put(&root.path().join(file));
        }
        let gaps = |folder: usize, scratch: usize| {
            let contents = Contents {
                inode: Inode {
                    device: 0,
                    number: FileNumber(0),
                },
                top: None,
                folder: walk(root.path(), folder).listing,
                scratch: Some(walk(root.path(), scratch).listing),
                repos: Vec::new(),
            };
            contents.gaps()
        };
        assert_eq!(gaps(9, 9), []);
        assert_eq!(gaps(1, 9), [Gap::Unsearched]);
        assert_eq!(gaps(9, 1), [Gap::Unsearched]);
        assert_eq!(gaps(1, 1), [Gap::Unsearched]);
        let said = Gap::Unsearched.to_string();
        assert_eq!(said, "not all the files were checked for repos");
    }

    #[test]
    fn a_repo_may_lose_no_more_than_was_shown_of_any_kind() {
        let loss = |work| RepoLoss {
            repo: NestedRepo::for_testing("/w/site".into(), "/w".into(), None),
            inside: "site".into(),
            place: Place::Folder,
            work,
        };
        let unsaved = |uncommitted_files, unpushed_commits, stashes| {
            let work = Work {
                uncommitted_files,
                unpushed_commits,
                stashes,
            };
            loss(RepoWork::Unsaved(Unsaved::of(work).expect("some")))
        };
        let shown = unsaved(2, 2, 2);
        let unknown = loss(RepoWork::Unknown);
        for less in [unsaved(2, 2, 2), unsaved(1, 0, 0)] {
            assert!(shown.covers(&less), "{less:?}");
            assert!(unknown.covers(&less), "{less:?}");
        }
        for more in [
            unsaved(3, 0, 0),
            unsaved(0, 3, 0),
            unsaved(0, 0, 3),
            unknown,
        ] {
            assert!(!shown.covers(&more), "{more:?}");
        }
    }
}
