//! Making the folder of an agent with no repo one, with its files the first
//! commit, for it to be moved to where the user keeps their repos.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::File;
use std::io;
use std::num::NonZeroUsize;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use super::{Inode, NestedRepo, RepoWork, Tally, reading, there};
use crate::ops::Error;
use crate::paths::{Layout, OwnFolder, RepoRoot};
use crate::ports::{StartedRepo, Vcs};
use crate::process::CommandError;

#[derive(Debug, thiserror::Error)]
pub enum FirstCommitError {
    #[error(
        "git doesn't know who you are. Run `git config --global user.name \"Your Name\"` and `git config --global user.email you@example.com`"
    )]
    NoIdentity,
    #[error("its folder's .git isn't a directory, so its repo is kept somewhere else")]
    Elsewhere,
    #[error("its folder is a bare repo, which has no files to work on")]
    Bare,
    #[error("git doesn't take its folder for a repo of its own: {0}")]
    NotWhole(CommandError),
    #[error("its repo has other worktrees, which moving it would break. Remove them first")]
    Worktrees,
    #[error("not all of its folder can be read: {0:?}")]
    Unreadable(String),
    #[error("{0:?} isn't a plain file")]
    IgnoreFile(PathBuf),
    #[error("{0:?} has a line ending in its name, so no .gitignore can name it")]
    Unignorable(PathBuf),
    #[error("a repo is already being made in {0:?}")]
    Underway(PathBuf),
    #[error("git didn't commit {0:?} as planned")]
    Differs(PathBuf),
    #[error(transparent)]
    Git(#[from] CommandError),
    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: io::Error,
    },
}

/// What git makes of something in a folder with no repo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Listed {
    File,
    Repo,
    /// A file, or a directory with all that is in it.
    Ignored,
    /// A file git tracks none of that name of, such as `git~1`.
    Untrackable,
}

/// Why something isn't committed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeftOut {
    LooksSecret,
    /// Dependencies, build output or what the system leaves.
    Generated,
    Repo,
    /// A `.gitignore` or the user's own excludes already say so.
    Ignored,
    Untrackable,
    Unreadable,
}

impl fmt::Display for LeftOut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::LooksSecret => "looks like a secret",
            Self::Generated => "dependencies, build output or a system file",
            Self::Repo => "a repo of its own",
            Self::Ignored => "already ignored",
            Self::Untrackable => "git can't track its name",
            Self::Unreadable => "can't be read",
        })
    }
}

impl LeftOut {
    /// The topmost part of `path` that is left out.
    fn topmost(root: &Path, path: &Path, listed: Listed) -> Option<(PathBuf, Self)> {
        let mut at = PathBuf::new();
        let mut names = path.iter().peekable();
        while let Some(name) = names.next() {
            at.push(name);
            let folder = names.peek().is_some() || listed == Listed::Repo;
            // Git takes one whose `.git` is damaged for a plain folder.
            let is_repo = || {
                let dir = root.join(&at);
                dir.join(".git").symlink_metadata().is_ok() || is_bare(&dir)
            };
            if looks_secret(name, folder) {
                return Some((at, Self::LooksSecret));
            } else if is_generated(name, folder) {
                return Some((at, Self::Generated));
            } else if folder && is_repo() {
                return Some((at, Self::Repo));
            }
        }
        let why = match listed {
            Listed::File => return None,
            Listed::Repo => Self::Repo,
            Listed::Ignored => Self::Ignored,
            Listed::Untrackable => Self::Untrackable,
        };
        Some((at, why))
    }
}

fn is_generated(name: &OsStr, folder: bool) -> bool {
    const FOLDERS: [&str; 4] = ["node_modules", "target", ".venv", "__pycache__"];
    let is = |generated: &str| name.eq_ignore_ascii_case(generated);
    is(".DS_Store") || (folder && FOLDERS.into_iter().any(is))
}

fn is_bare(dir: &Path) -> bool {
    dir.join("HEAD").is_file() && dir.join("objects").is_dir() && dir.join("refs").is_dir()
}

/// Folders and source files are often about tokens or keys, so those are judged
/// by their whole name.
fn looks_secret(name: &OsStr, folder: bool) -> bool {
    const SOURCE: [&str; 26] = [
        "c", "cpp", "cs", "css", "ex", "go", "h", "html", "java", "js", "jsx", "kt", "lua", "md",
        "mjs", "php", "py", "rb", "rs", "scss", "sh", "sql", "swift", "ts", "tsx", "vue",
    ];
    let name = name.to_string_lossy().to_ascii_lowercase();
    let bare = name.strip_prefix('.').unwrap_or(&name);
    let is_secret =
        |word: &str| matches!(word, "secret" | "secrets" | "credential" | "credentials");
    if matches!(
        name.as_str(),
        ".env.example" | ".env.sample" | ".env.template"
    ) {
        return false;
    }
    let hidden = |start: &&str| name.starts_with(*start);
    if name == ".env"
        || [".env.", ".env~", ".env-", ".env_", ".envrc"]
            .iter()
            .any(hidden)
    {
        return true;
    }
    let (stem, last) = bare.rsplit_once('.').unwrap_or((bare, ""));
    if folder || SOURCE.contains(&last) {
        return is_secret(if folder { bare } else { stem });
    }
    let starts = |start: &&str| bare.starts_with(*start);
    let squashed: String = bare.chars().filter(|c| c.is_alphanumeric()).collect();
    let mut words = bare.split(['.', '-', '_', '~']);
    let mut after_first = name.split('.').skip(1);
    words.any(|word| is_secret(word) || matches!(word, "token" | "tokens"))
        || matches!(
            name.as_str(),
            ".npmrc" | ".netrc" | ".pgpass" | ".pypirc" | ".htpasswd" | "kubeconfig"
        )
        || ["id_rsa", "id_ed25519", "id_ecdsa", "id_dsa"]
            .iter()
            .any(starts)
        || ["clientsecret", "serviceaccount", "firebaseadminsdk"]
            .iter()
            .any(|part| squashed.contains(part))
        || after_first.any(|part| {
            matches!(
                part,
                "env"
                    | "pem"
                    | "key"
                    | "p12"
                    | "pfx"
                    | "jks"
                    | "p8"
                    | "keystore"
                    | "tfstate"
                    | "tfvars"
            )
        })
}

/// What is in a folder, by whether it is committed. Paths are inside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    files: BTreeSet<PathBuf>,
    bytes: u64,
    left_out: BTreeMap<PathBuf, LeftOut>,
    ignores: BTreeMap<PathBuf, BTreeSet<OsString>>,
}

impl Selection {
    fn of(repo: &dyn StartedRepo, root: &Path) -> Result<Self, FirstCommitError> {
        let mut found = Self {
            files: BTreeSet::new(),
            bytes: 0,
            left_out: BTreeMap::new(),
            ignores: BTreeMap::new(),
        };
        for (path, listed) in repo.list()? {
            let left_out = match LeftOut::topmost(root, &path, listed) {
                Some(left_out) => left_out,
                None => match there(size(&root.join(&path))) {
                    Ok(None) => continue,
                    Ok(Some(bytes)) => {
                        found.bytes += bytes;
                        found.files.insert(path);
                        continue;
                    }
                    Err(_) => (path, LeftOut::Unreadable),
                },
            };
            let (top, why) = left_out;
            if listed != Listed::Ignored {
                found.ignore(root, &top, why)?;
            }
            found.left_out.insert(top, why);
        }
        Ok(found)
    }

    /// The line goes last in the nearest `.gitignore`, which outranks every
    /// other rule about `path`.
    ///
    /// <https://git-scm.com/docs/gitignore#_description>
    fn ignore(&mut self, root: &Path, path: &Path, why: LeftOut) -> Result<(), FirstCommitError> {
        let mut nearest = PathBuf::from(".gitignore");
        for dir in path.ancestors().skip(1) {
            let file = dir.join(".gitignore");
            match there(root.join(&file).symlink_metadata()) {
                Ok(None) => {}
                Ok(Some(found)) if found.is_file() => {
                    nearest = file;
                    break;
                }
                Ok(Some(_)) | Err(_) => return Err(FirstCommitError::IgnoreFile(file)),
            }
        }
        let inside = nearest.parent().and_then(|dir| path.strip_prefix(dir).ok());
        let line = match (why, path.file_name()) {
            (LeftOut::Generated, Some(name)) if is_generated(name, false) => name.to_os_string(),
            (LeftOut::Generated, Some(name)) => [name, OsStr::new("/")].into_iter().collect(),
            _ => only(inside.unwrap_or(path))?,
        };
        self.ignores.entry(nearest).or_default().insert(line);
        Ok(())
    }

    fn has_any_left_out_of(&self, shown: &Self) -> bool {
        let was_left_out = |part: &Path| shown.left_out.contains_key(part);
        let mut files = self.files.iter();
        files.any(|file| file.ancestors().any(was_left_out))
    }

    /// `None` when there are no files.
    pub fn tally(&self) -> Option<Tally> {
        Some(Tally::Exact {
            files: NonZeroUsize::new(self.files.len())?,
            bytes: self.bytes,
        })
    }

    pub fn files(&self) -> &BTreeSet<PathBuf> {
        &self.files
    }

    /// A directory stands for all that is in it.
    pub fn left_out(&self) -> &BTreeMap<PathBuf, LeftOut> {
        &self.left_out
    }

    /// The lines added, by the `.gitignore` they go in.
    pub fn ignores(&self) -> &BTreeMap<PathBuf, BTreeSet<OsString>> {
        &self.ignores
    }
}

/// How a folder becomes a repo.
#[derive(Debug)]
pub enum Plan {
    /// It is one, and stays as it is.
    Already {
        repo: NestedRepo,
        /// What no remote has.
        work: Option<RepoWork>,
    },
    Commit(FirstCommit),
}

/// What was committed as a folder was moved.
#[derive(Debug, PartialEq, Eq)]
pub enum Committed {
    Now(Selection),
    WasARepo,
    /// By a move that was cut short, whose rest was done.
    Earlier,
}

impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Already { work, .. } => {
                f.write_str("its folder is a repo already")?;
                match work {
                    Some(work) => write!(f, ", which {work}"),
                    None => Ok(()),
                }
            }
            Self::Commit(first) => match first.selection().tally() {
                None => f.write_str("first commit, no files"),
                Some(tally) => match tally.size() {
                    Some(size) => write!(f, "first commit, {}, {size}", tally.count()),
                    None => write!(f, "first commit, {}", tally.count()),
                },
            },
        }
    }
}

impl Plan {
    /// Refuses a repo that wouldn't work once it is moved. Leaves nothing
    /// changed. It can take seconds. Git can still refuse a
    /// file's content when it is staged (encoding, filters).
    pub fn of(
        vcs: &dyn Vcs,
        layout: &Layout,
        folder: &OwnFolder,
        destination: &RepoRoot,
    ) -> Result<Self, Error> {
        let inode = Inode::of(layout, folder)?;
        let root = folder.path();
        if git_dir(root)?.is_some() {
            let repo = NestedRepo {
                path: root.to_path_buf(),
                folder: root.to_path_buf(),
                scratch: None,
            };
            check_movable(vcs, &repo)?;
            let work = RepoWork::of(vcs, &repo);
            return Ok(Self::Already { repo, work });
        }
        if is_bare(root) {
            return Err(FirstCommitError::Bare.into());
        }
        let repo = vcs.start_repo(folder, destination)?;
        Ok(Self::Commit(FirstCommit {
            folder: folder.clone(),
            destination: destination.clone(),
            inode,
            selection: Selection::of(repo.as_ref(), root)?,
        }))
    }

    /// Whether a plan made `now` commits nothing this one left out.
    pub(crate) fn covers(&self, now: &Self) -> bool {
        match (self, now) {
            (Self::Already { .. }, Self::Already { .. }) => true,
            (Self::Commit(shown), Self::Commit(now)) => {
                !now.selection.has_any_left_out_of(&shown.selection)
            }
            (Self::Already { .. }, Self::Commit(_)) | (Self::Commit(_), Self::Already { .. }) => {
                false
            }
        }
    }

    pub(crate) fn carry_out(self, vcs: &dyn Vcs, layout: &Layout) -> Result<Committed, Error> {
        match self {
            Self::Already { repo, .. } => check_movable(vcs, &repo).map(|()| Committed::WasARepo),
            Self::Commit(first) => first.carry_out(vcs, layout).map(Committed::Now),
        }
    }
}

/// Refuses a repo that breaks when its directory is renamed.
fn check_movable(vcs: &dyn Vcs, repo: &NestedRepo) -> Result<(), Error> {
    if !git_dir(repo.path())?.is_some_and(|found| found.is_dir()) {
        return Err(FirstCommitError::Elsewhere.into());
    }
    vcs.check_whole(repo).map_err(FirstCommitError::NotWhole)?;
    let linked = repo.path().join(".git/worktrees");
    let entries = there(std::fs::read_dir(&linked)).map_err(reading(&linked))?;
    match entries.and_then(|mut entries| entries.next()) {
        Some(_) => Err(FirstCommitError::Worktrees.into()),
        None => Ok(()),
    }
}

/// The first commit of a folder with no repo. Only [`Plan::of`] makes one.
#[derive(Debug)]
pub struct FirstCommit {
    folder: OwnFolder,
    destination: RepoRoot,
    inode: Inode,
    selection: Selection,
}

impl FirstCommit {
    /// With `files` as they were, without any `.gitignore` that is new.
    pub fn selection(&self) -> &Selection {
        &self.selection
    }

    /// Gives what was committed. What appeared since the plan is judged by the
    /// same rules, and what the plan left out is never committed. One cut short
    /// leaves at most lines in a `.gitignore`, and can be planned again.
    pub fn carry_out(self, vcs: &dyn Vcs, layout: &Layout) -> Result<Selection, Error> {
        let changed = || Error::Changed(self.folder.name().session());
        let root = self.folder.path();
        if Inode::of(layout, &self.folder)? != self.inode
            || git_dir(root)?.is_some()
            || is_bare(root)
        {
            return Err(changed());
        }
        let repo = vcs.start_repo(&self.folder, &self.destination)?;
        let found = Selection::of(repo.as_ref(), root)?;
        if found.has_any_left_out_of(&self.selection) {
            return Err(changed());
        }
        for (file, lines) in &found.ignores {
            repo.ignore(file, lines)?;
        }
        let now = Selection::of(repo.as_ref(), root)?;
        if !now.ignores.is_empty() || now.has_any_left_out_of(&self.selection) {
            return Err(changed());
        }
        repo.commit(&now.files)?;
        Ok(Selection {
            files: now.files,
            bytes: now.bytes,
            ..found
        })
    }
}

fn git_dir(folder: &Path) -> Result<Option<std::fs::Metadata>, Error> {
    let at = folder.join(".git");
    there(at.symlink_metadata()).map_err(reading(&at))
}

/// Fails when git couldn't read it to commit it. A link is committed as where
/// it points, so it isn't followed.
fn size(path: &Path) -> io::Result<u64> {
    let found = path.symlink_metadata()?;
    if found.is_file() {
        File::open(path)?;
    }
    Ok(found.len())
}

/// A line that ignores `path` and nothing else.
fn only(path: &Path) -> Result<OsString, FirstCommitError> {
    let mut line = vec![b'/'];
    for &byte in path.as_os_str().as_bytes() {
        match byte {
            b'\n' => return Err(FirstCommitError::Unignorable(path.to_path_buf())),
            // Git drops one that ends a line.
            b'\r' => line.extend(b"[\r]"),
            b'\\' | b'*' | b'?' | b'[' | b' ' => line.extend([b'\\', byte]),
            _ => line.push(byte),
        }
    }
    Ok(OsString::from_vec(line))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_control_character_in_a_file_name_is_never_said_raw() {
        let path = PathBuf::from("a\x1b[2J/.gitignore");
        for why in [
            FirstCommitError::IgnoreFile(path.clone()),
            FirstCommitError::Differs(path.clone()),
            FirstCommitError::Underway(path),
        ] {
            assert!(!why.to_string().contains('\x1b'), "{why}");
        }
    }

    #[test]
    fn a_name_looks_secret_by_its_words_or_a_part_of_it_in_any_case() {
        for (name, secret) in [
            (".env", true),
            (".env.local", true),
            (".ENV", true),
            (".env~", true),
            (".envrc", true),
            (".envrc.local", true),
            ("prod.env", true),
            ("prod.env.local", true),
            ("token.json", true),
            (".token", true),
            ("tokens.txt", true),
            ("Secrets", true),
            (".secrets", true),
            ("secrets.py", true),
            ("secrets~", true),
            ("credentials-prod.yml", true),
            (".credentials.json", true),
            ("client_secret_1.json", true),
            ("client-secrets.json", true),
            ("service-account-1.json", true),
            ("service_account.json", true),
            (".pgpass", true),
            (".pypirc", true),
            (".npmrc", true),
            (".netrc", true),
            (".git-credentials", true),
            (".htpasswd", true),
            ("a.pem", true),
            ("a.KEY", true),
            (".key", true),
            ("server.key.bak", true),
            ("a.p12", true),
            ("a.pfx", true),
            ("a.jks", true),
            ("a.p8", true),
            ("id_rsa", true),
            ("id_rsa.pub", true),
            ("id_rsa~", true),
            ("ID_ed25519-work", true),
            ("id_ecdsa", true),
            ("id_dsa_old", true),
            (".env.example", false),
            (".env.sample", false),
            (".env.template", false),
            (".environment", false),
            ("env", false),
            ("env.py", false),
            ("tokenizer.py", false),
            ("keyboard.rs", false),
            ("monkey.py", false),
            ("secretary.md", false),
            ("client.py", false),
            ("service.rs", false),
            ("id_card.png", false),
            ("id_generator.rs", false),
            ("keys.md", false),
            (".env-production", true),
            (".env_local", true),
            (".env.sh", true),
            ("serviceAccountKey.json", true),
            ("app-firebase-adminsdk-ab1-0123.json", true),
            ("gcp-credentials.json", true),
            ("aws_secret.txt", true),
            ("api_token.json", true),
            ("terraform.tfstate.backup", true),
            ("prod.tfvars", true),
            ("release.keystore", true),
            ("kubeconfig", true),
            ("credentials.js", true),
            ("token.rs", false),
            ("token_stream.rs", false),
            ("secret_santa.py", false),
            ("service-account.md", false),
        ] {
            assert_eq!(looks_secret(OsStr::new(name), false), secret, "{name}");
        }
        for (name, secret) in [
            (".env", true),
            (".secrets", true),
            ("credentials", true),
            ("env", false),
            ("token", false),
            ("tokens", false),
            ("secret-santa", false),
            ("app.key", false),
        ] {
            assert_eq!(looks_secret(OsStr::new(name), true), secret, "{name}/");
        }
    }
}
