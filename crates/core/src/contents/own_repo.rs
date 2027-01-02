//! How the folder of an agent with no repo becomes one, to be moved to where
//! the user keeps their repos.

use std::fmt;
use std::fs::DirEntry;
use std::path::{Path, PathBuf};

use super::{NestedRepo, reading, there};
use crate::command;
use crate::ops::{Error, MoveError};
use crate::paths::OwnFolder;
use crate::ports::NestedRepos;

#[derive(Debug, PartialEq, Eq)]
pub enum OwnRepo {
    /// It is one, and stays as it is.
    Already,
    New(Unmade),
}

/// Where the repo of a folder without one is made. Nothing is there, or only
/// what a `git init` that was cut short left.
#[derive(Debug, PartialEq, Eq)]
pub struct Unmade(PathBuf);

/// The empty directory git makes a repo in before it goes in the folder. Only
/// [`Unmade`] gives one.
#[derive(Debug)]
pub struct Stage(PathBuf);

impl Stage {
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl fmt::Display for OwnRepo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Already => "its folder is a repo already",
            Self::New(_) => "its folder becomes a repo",
        })
    }
}

impl OwnRepo {
    /// Refuses a repo that wouldn't work once it is moved. Changes nothing.
    pub fn of(vcs: &dyn NestedRepos, folder: &OwnFolder) -> Result<Self, Error> {
        let root = folder.path();
        if git_dir(root)?.is_some() {
            let repo = NestedRepo {
                path: root.to_path_buf(),
                folder: root.to_path_buf(),
                scratch: None,
            };
            check_movable(vcs, &repo)?;
            return Ok(Self::Already);
        }
        if is_bare(root) {
            return Err(MoveError::Bare.into());
        }
        Unmade::of(folder).map(Self::New)
    }

    /// Refused when the folder isn't as it was seen. A repo that is new is
    /// there whole or not at all, wherever this is cut short.
    pub(crate) fn make(self, vcs: &dyn NestedRepos, folder: &OwnFolder) -> Result<(), Error> {
        let now = Self::of(vcs, folder)?;
        if now != self {
            return Err(Error::Changed(folder.name().session()));
        }
        match now {
            Self::Already => {
                // The repo doesn't need what is cleared here.
                let _ = Unmade::of(folder).and_then(|left| left.clear());
                Ok(())
            }
            Self::New(unmade) => unmade.make(vcs, folder),
        }
    }
}

impl Unmade {
    fn of(folder: &OwnFolder) -> Result<Self, Error> {
        let at = folder
            .path()
            .join(format!(".{}-init", command::installed()));
        if is_left_by_init(&at)? {
            Ok(Self(at))
        } else {
            Err(MoveError::InTheWay(at).into())
        }
    }

    fn clear(&self) -> Result<(), Error> {
        there(std::fs::remove_dir_all(&self.0))
            .map(drop)
            .map_err(making(&self.0))
    }

    /// A killed `git init` can leave a `.git` that git takes for no repo, and
    /// a lock that stops the next one.
    fn make(self, vcs: &dyn NestedRepos, folder: &OwnFolder) -> Result<(), Error> {
        self.clear()?;
        std::fs::create_dir(&self.0).map_err(making(&self.0))?;
        let stage = Stage(self.0);
        vcs.init(&stage)?;
        let made = folder.path().join(".git");
        std::fs::rename(stage.path().join(".git"), &made).map_err(making(&made))?;
        // The repo is made, whether or not this goes.
        let _ = std::fs::remove_dir(stage.path());
        Ok(())
    }
}

fn making(at: &Path) -> impl FnOnce(std::io::Error) -> Error {
    let context = format!("making a repo in {:?}", at.to_string_lossy());
    move |source| Error::Io { context, source }
}

/// Whether `at` holds at most the `.git` of a repo with no objects, so no
/// commits and nothing staged.
fn is_left_by_init(at: &Path) -> Result<bool, Error> {
    let Some(held) = entries(at)? else {
        return Ok(false);
    };
    if held.iter().any(|entry| entry.file_name() != ".git") {
        return Ok(false);
    }
    let git = at.join(".git");
    if entries(&git)?.is_none() {
        return Ok(false);
    }
    let Some(objects) = entries(&git.join("objects"))? else {
        return Ok(false);
    };
    for kind in objects {
        if entries(&kind.path())?.is_none_or(|held| !held.is_empty()) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Empty when nothing is at `dir`, and `None` when it is no directory, which a
/// link to one isn't.
fn entries(dir: &Path) -> Result<Option<Vec<DirEntry>>, Error> {
    match there(dir.symlink_metadata()).map_err(reading(dir))? {
        None => Ok(Some(Vec::new())),
        Some(found) if found.is_dir() => std::fs::read_dir(dir)
            .and_then(Iterator::collect)
            .map(Some)
            .map_err(reading(dir)),
        Some(_) => Ok(None),
    }
}

/// Refuses a repo that breaks when its directory is renamed.
fn check_movable(vcs: &dyn NestedRepos, repo: &NestedRepo) -> Result<(), Error> {
    if !git_dir(repo.path())?.is_some_and(|found| found.is_dir()) {
        return Err(MoveError::RepoElsewhere.into());
    }
    vcs.check_whole(repo).map_err(MoveError::NotWhole)?;
    let linked = repo.path().join(".git/worktrees");
    let entries = there(std::fs::read_dir(&linked)).map_err(reading(&linked))?;
    match entries.and_then(|mut entries| entries.next()) {
        Some(_) => Err(MoveError::Worktrees.into()),
        None => Ok(()),
    }
}

fn is_bare(dir: &Path) -> bool {
    dir.join("HEAD").is_file() && dir.join("objects").is_dir() && dir.join("refs").is_dir()
}

fn git_dir(folder: &Path) -> Result<Option<std::fs::Metadata>, Error> {
    let at = folder.join(".git");
    there(at.symlink_metadata()).map_err(reading(&at))
}
