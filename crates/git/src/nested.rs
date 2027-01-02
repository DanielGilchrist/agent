use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use agent_core::contents::NestedRepo;
use agent_core::paths::resolved;
use agent_core::process::{self, CommandError};

use crate::{Command, Git, Uncommitted, git, parse_error, query};

/// Git in a repo whose config may be from an archive an agent unpacked. It
/// runs no program that config names and reaches no network, so the commands
/// it runs stay in here.
pub struct NestedGit<'a> {
    repo: &'a NestedRepo,
}

impl<'a> NestedGit<'a> {
    /// Fails when what is left can't be read safely: a repo with filters of
    /// its own, which nothing turns off by one setting, or with its work tree
    /// somewhere else.
    pub fn open(repo: &'a NestedRepo) -> Result<Self, CommandError> {
        let nested = Self { repo };
        nested.refuse_own_filters()?;
        nested.refuse_other_work_tree()?;
        Ok(nested)
    }

    /// As [`NestedRepos::check_whole`](agent_core::ports::NestedRepos::check_whole). What it
    /// asks runs no filter, so a repo with its own is fine.
    pub fn check_whole(repo: &'a NestedRepo) -> Result<(), CommandError> {
        let nested = Self { repo };
        nested.refuse_other_work_tree()?;
        let kept_in = nested.common_dir()?;
        if resolved(&kept_in) == resolved(&repo.path().join(".git")) {
            return Ok(());
        }
        Err(CommandError::Parse {
            command: "git rev-parse --git-common-dir".into(),
            detail: format!("its commits are kept in {}", kept_in.display()),
        })
    }

    /// One whose `.git` is damaged isn't taken for the repo above it.
    fn command(&self) -> Command {
        let mut cmd = git(self.repo.path());
        cmd.args(["-c", "core.fsmonitor=false"])
            .args(["-c", "core.hooksPath=/dev/null"])
            .env("GIT_NO_LAZY_FETCH", "1")
            // Git before 2.45 fetches lazily whatever the variable above says.
            .env("GIT_ALLOW_PROTOCOL", "")
            // Either can make a commit no remote has look like one it does.
            .env("GIT_GRAFT_FILE", "/dev/null")
            .env("GIT_NO_REPLACE_OBJECTS", "1");
        if let Some(above) = self.repo.path().parent() {
            cmd.env("GIT_CEILING_DIRECTORIES", above);
        }
        cmd
    }

    fn refuse_own_filters(&self) -> Result<(), CommandError> {
        let mut cmd = self.command();
        cmd.args(["config", "--list", "--includes"]);
        cmd.args(["--show-scope", "--name-only", "-z"]);
        let out = process::output(&mut cmd)?;
        if !out.status.success() {
            return Err(process::failed(&cmd, &out));
        }
        match own_filter(&String::from_utf8_lossy(&out.stdout)) {
            Some(key) => Err(parse_error(&cmd, format!("the repo sets {key}"))),
            None => Ok(()),
        }
    }

    fn refuse_other_work_tree(&self) -> Result<(), CommandError> {
        let mut cmd = self.command();
        cmd.args(["rev-parse", "--is-inside-work-tree", "--show-prefix"]);
        match process::run(&mut cmd)?.as_str() {
            "true\n\n" => Ok(()),
            _ => Err(parse_error(&cmd, "its work tree is somewhere else")),
        }
    }

    /// A submodule is a repo of its own, so only a commit of it that isn't the
    /// recorded one counts here. Looking inside would run its filters.
    pub fn uncommitted(&self) -> Result<Vec<Uncommitted>, CommandError> {
        self.refuse_hidden_edits()?;
        Git::uncommitted(self.command(), &["--ignore-submodules=dirty"])
    }

    /// Fails for a file `status` was told not to look at. A sparse checkout's
    /// are skipped too, but aren't on disk.
    fn refuse_hidden_edits(&self) -> Result<(), CommandError> {
        let mut cmd = self.command();
        cmd.args(["ls-files", "-v", "-z"]);
        let out = process::output(&mut cmd)?;
        if !out.status.success() {
            return Err(process::failed(&cmd, &out));
        }
        for entry in out.stdout.split(|&b| b == 0) {
            let [tag, b' ', name @ ..] = entry else {
                continue;
            };
            let path = self.repo.path().join(OsStr::from_bytes(name));
            let hidden = tag.is_ascii_lowercase() || (*tag == b'S' && is_present(&path));
            if hidden {
                let detail = format!("git is told to ignore changes to {}", path.display());
                return Err(parse_error(&cmd, detail));
            }
        }
        Ok(())
    }

    /// The autostashes of this worktree's paused rebase or merge.
    pub fn autostashes(&self) -> Result<usize, CommandError> {
        let dir = process::run(self.command().args(["rev-parse", "--git-dir"]))?;
        let dir = self.repo.path().join(dir.trim_end_matches('\n'));
        Ok(autostashes_in(&dir))
    }

    /// Those of every worktree that keeps its commits here.
    pub fn every_autostash(&self) -> Result<usize, CommandError> {
        let common = self.common_dir()?;
        let mut held = autostashes_in(&common);
        let linked = common.join("worktrees");
        match std::fs::read_dir(&linked) {
            Ok(entries) => {
                for entry in entries {
                    let entry = entry.map_err(|e| unreadable(&linked, &e))?;
                    held += autostashes_in(&entry.path());
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(unreadable(&linked, &e)),
        }
        Ok(held)
    }

    pub fn count(&self, range: &[&str]) -> Result<usize, CommandError> {
        Git::counted(self.command(), range)
    }

    pub fn resolves(&self, name: &str) -> Result<bool, CommandError> {
        query(
            self.command()
                .args(["rev-parse", "--verify", "--quiet", name]),
        )
    }

    /// Where its commits and stashes are kept.
    pub fn common_dir(&self) -> Result<PathBuf, CommandError> {
        let dir = process::run(self.command().args(["rev-parse", "--git-common-dir"]))?;
        Ok(self.repo.path().join(dir.trim_end_matches('\n')))
    }

    /// As `git remote --verbose` lists them.
    pub fn remotes(&self) -> Result<String, CommandError> {
        process::run(self.command().args(["remote", "--verbose"]))
    }
}

/// Whether something may be at `path`. One that can't be looked at may be.
fn is_present(path: &Path) -> bool {
    !matches!(
        path.symlink_metadata(),
        Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory)
    )
}

/// A paused `rebase --autostash` or `merge --autostash` keeps the changes it
/// took in a commit that only one of these files names.
fn autostashes_in(git_dir: &Path) -> usize {
    [
        "rebase-merge/autostash",
        "rebase-apply/autostash",
        "MERGE_AUTOSTASH",
    ]
    .iter()
    .filter(|name| is_present(&git_dir.join(name)))
    .count()
}

fn unreadable(path: &Path, error: &io::Error) -> CommandError {
    CommandError::Parse {
        command: format!("reading {}", path.display()),
        detail: error.to_string(),
    }
}

/// The first setting of the repo's own that has a filter run a program, in
/// NUL-ended pairs of a scope and a key. The user's own filters can be asked to
/// run one too: Git LFS runs the extensions a repo's config names.
///
/// <https://github.com/git-lfs/git-lfs/blob/main/docs/extensions.md>
fn own_filter(listed: &str) -> Option<&str> {
    let mut fields = listed.split_terminator('\0');
    while let (Some(scope), Some(key)) = (fields.next(), fields.next()) {
        let named = key.to_ascii_lowercase();
        let filter = named.starts_with("filter.")
            && matches!(named.rsplit('.').next(), Some("clean" | "process"));
        let runs = filter || named.starts_with("lfs.extension.");
        if runs && matches!(scope, "local" | "worktree") {
            return Some(key);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grafts_and_replacements_are_turned_off_over_what_is_inherited() {
        let repo = NestedRepo::for_testing("/w/site".into(), "/w".into(), None);
        let cmd = NestedGit { repo: &repo }.command();
        for (name, value) in [
            ("GIT_GRAFT_FILE", "/dev/null"),
            ("GIT_NO_REPLACE_OBJECTS", "1"),
        ] {
            let set = cmd.get_envs().find(|(found, _)| *found == name);
            assert_eq!(set.and_then(|(_, v)| v), Some(OsStr::new(value)), "{name}");
        }
    }
}
