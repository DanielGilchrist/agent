use std::collections::{BTreeSet, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions, Permissions, TryLockError};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::thread;

use agent_core::command;
use agent_core::contents::first_commit::{FirstCommitError, Listed};
use agent_core::paths::{OwnFolder, RepoRoot};
use agent_core::ports::StartedRepo;
use agent_core::process::{self, CommandError};
use nix::fcntl::OFlag;
use tempfile::TempDir;

use crate::{CHECKOUT_TIMEOUT, git};

type Result<T, E = FirstCommitError> = std::result::Result<T, E>;

/// The git directory of a repo whose work tree is `folder`, which has only the
/// user's own config. It has no `.git` in its name, so it isn't listed as a
/// repo.
pub struct Beside {
    folder: PathBuf,
    git_dir: TempDir,
    /// On the directory `git_dir` is in, so one found there while unlocked
    /// was left by a killed run.
    _lock: File,
}

impl Beside {
    pub fn start(folder: &OwnFolder, destination: &RepoRoot) -> Result<Self> {
        let parent = destination.path().parent().unwrap_or(Path::new("/"));
        let at = parent.join(format!(
            ".{}.{}-first-commit",
            destination.name(),
            command::installed()
        ));
        for who in ["GIT_AUTHOR_IDENT", "GIT_COMMITTER_IDENT"] {
            match process::run(git_in(folder.path(), &at).args(["var", who])) {
                Err(CommandError::Failed { stderr, .. })
                    if stderr.contains("tell me who you are") =>
                {
                    return Err(FirstCommitError::NoIdentity);
                }
                said => said?,
            };
        }
        let lock = File::open(parent).map_err(failed("reading", parent))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(FirstCommitError::Underway(parent.to_path_buf()));
            }
            Err(TryLockError::Error(e)) => return Err(failed("locking", parent)(e)),
        }
        match std::fs::remove_dir_all(&at) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                return Err(failed("deleting", &at)(e));
            }
            _ => {}
        }
        let git_dir = tempfile::Builder::new()
            .prefix(at.file_name().unwrap_or_default())
            .rand_bytes(0)
            .permissions(Permissions::from_mode(0o777))
            .tempdir_in(parent)
            .map_err(failed("making", &at))?;
        let started = Self {
            folder: folder.path().to_path_buf(),
            git_dir,
            _lock: lock,
        };
        process::run(started.command().args(["init", "-q"]))?;
        // Git writes it since `git_dir` isn't in the folder yet, and it would
        // still say so once both are moved.
        process::run(
            started
                .command()
                .args(["config", "--unset", "core.worktree"]),
        )?;
        Ok(started)
    }

    fn command(&self) -> Command {
        let mut cmd = git_in(&self.folder, self.git_dir.path());
        cmd.env("GIT_WORK_TREE", &self.folder);
        cmd
    }

    /// Those of `files` git can't have in an index, which it only says in
    /// words when they are staged.
    fn untrackable(&self, files: &BTreeSet<PathBuf>) -> Result<HashSet<PathBuf>> {
        let blob = succeed(self.command().args(["hash-object", "--stdin"]))?.stdout;
        let mut entries = Vec::new();
        for file in files {
            let mode: &[u8] = if self.folder.join(file).is_symlink() {
                b"120000 "
            } else {
                b"100644 "
            };
            entries.extend([mode, blob.trim_ascii_end(), b" 0\t"].concat());
            entries.extend(file.as_os_str().as_bytes());
            entries.push(0);
        }
        let mut stage = self.command();
        stage.args(["update-index", "-z", "--index-info"]);
        succeed_given(&mut stage, entries)?;
        let staged = succeed(self.command().args(["ls-files", "-z"]))?.stdout;
        let staged: BTreeSet<PathBuf> = nul_ended(&staged).map(path_of).collect();
        succeed(self.command().args(["read-tree", "--empty"]))?;
        Ok(files.difference(&staged).cloned().collect())
    }
}

impl StartedRepo for Beside {
    fn list(&self) -> Result<Vec<(PathBuf, Listed)>> {
        let mut status = self.command();
        status
            .args(["status", "--porcelain=v1", "-z"])
            .args(["--untracked-files=all", "--ignored=matching"]);
        let out = succeed(&mut status)?;
        // Git leaves out what it can't read and succeeds.
        let said = String::from_utf8_lossy(&out.stderr);
        if let Some(warning) = said.lines().find_map(|line| line.strip_prefix("warning: ")) {
            return Err(FirstCommitError::Unreadable(warning.to_string()));
        }
        let mut listed: Vec<_> = nul_ended(&out.stdout).filter_map(entry).collect();
        let files = listed.iter().filter(|(_, listed)| *listed == Listed::File);
        let untrackable = self.untrackable(&files.map(|(path, _)| path.clone()).collect())?;
        for (path, listed) in &mut listed {
            if untrackable.contains(path) {
                *listed = Listed::Untrackable;
            }
        }
        Ok(listed)
    }

    fn ignore(&self, file: &Path, lines: &BTreeSet<OsString>) -> Result<()> {
        let to = self.folder.join(file);
        let write = || {
            let mut found = OpenOptions::new()
                .read(true)
                .append(true)
                .create(true)
                .custom_flags(OFlag::O_NOFOLLOW.bits())
                .open(&to)?;
            let mut last = *b"\n";
            if let Some(end) = found.metadata()?.len().checked_sub(1) {
                found.read_exact_at(&mut last, end)?;
            }
            let mut text = Vec::new();
            if last != *b"\n" {
                text.push(b'\n');
            }
            for line in lines {
                text.extend(line.as_bytes());
                text.push(b'\n');
            }
            found.write_all(&text)
        };
        write().map_err(failed("writing", &to))
    }

    fn commit(self: Box<Self>, files: &BTreeSet<PathBuf>) -> Result<()> {
        let mut names = Vec::new();
        for file in files {
            names.extend(file.as_os_str().as_bytes());
            names.push(0);
        }
        let mut stage = self.command();
        stage.args(["update-index", "--add", "-z", "--stdin"]);
        succeed_given(&mut stage, names)?;
        succeed(
            self.command()
                .args(["commit", "-q", "--no-verify", "--allow-empty"])
                .args(["-m", "Initial commit"]),
        )?;
        let mut tree = self.command();
        tree.args(["ls-tree", "-r", "-z", "HEAD"]);
        let listed = succeed(&mut tree)?.stdout;
        let mut committed = BTreeSet::new();
        for entry in nul_ended(&listed) {
            let mut halves = entry.splitn(2, |&b| b == b'\t');
            if let (Some(about), Some(name)) = (halves.next(), halves.next()) {
                let path = path_of(name);
                // A link is a blob too.
                if !about.split(|&b| b == b' ').any(|word| word == b"blob") {
                    return Err(FirstCommitError::Differs(path));
                }
                committed.insert(path);
            }
        }
        if let Some(path) = committed.symmetric_difference(files).next() {
            return Err(FirstCommitError::Differs(path.clone()));
        }
        let to = self.folder.join(".git");
        std::fs::rename(self.git_dir.path(), &to).map_err(failed("making", &to))?;
        let _ = self.git_dir.keep();
        Ok(())
    }
}

/// Runs none of the user's hooks, and leaves nothing running that would write
/// to `git_dir` once it is renamed.
fn git_in(folder: &Path, git_dir: &Path) -> Command {
    let mut cmd = git(folder);
    cmd.args(["-c", "core.hooksPath=/dev/null"])
        .args(["-c", "core.fsmonitor=false"])
        .args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"])
        // Otherwise git makes an address up from the machine's name.
        .args(["-c", "user.useConfigOnly=true"])
        .env("GIT_DIR", git_dir);
    cmd
}

/// The files can take git's filters a while, and signing can wait for the user.
fn succeed(cmd: &mut Command) -> Result<Output> {
    let out = process::output_within(cmd, CHECKOUT_TIMEOUT)?;
    if out.status.success() {
        Ok(out)
    } else {
        Err(process::failed(cmd, &out).into())
    }
}

fn succeed_given(cmd: &mut Command, input: Vec<u8>) -> Result<()> {
    let (read, mut write) = io::pipe().map_err(failed("listing files for", Path::new("git")))?;
    cmd.stdin(read);
    // Git says so itself when it stops reading early.
    thread::spawn(move || write.write_all(&input));
    succeed(cmd).map(drop)
}

fn failed(doing: &str, at: &Path) -> impl FnOnce(io::Error) -> FirstCommitError {
    let context = format!("{doing} {:?}", at.to_string_lossy());
    move |source| FirstCommitError::Io { context, source }
}

fn nul_ended(listed: &[u8]) -> impl Iterator<Item = &[u8]> {
    listed.split(|&b| b == 0).filter(|entry| !entry.is_empty())
}

fn path_of(name: &[u8]) -> PathBuf {
    PathBuf::from(OsStr::from_bytes(name))
}

/// An entry of `git status` when nothing is tracked.
fn entry(entry: &[u8]) -> Option<(PathBuf, Listed)> {
    let (path, listed) = match entry {
        [b'?', b'?', b' ', repo @ .., b'/'] => (repo, Listed::Repo),
        [b'?', b'?', b' ', file @ ..] => (file, Listed::File),
        [b'!', b'!', b' ', dir @ .., b'/'] => (dir, Listed::Ignored),
        [b'!', b'!', b' ', file @ ..] => (file, Listed::Ignored),
        _ => return None,
    };
    Some((path_of(path), listed))
}

#[cfg(test)]
mod tests;
