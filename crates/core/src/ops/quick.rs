use std::path::{Path, PathBuf};

use super::{Error, Installed, Launch, Result, Services, io_error, snapshot, start_new};
use crate::model::{Entry, EntryKind, Presence, Removable, Snapshot};
use crate::names::{Prompt, SessionName};
use crate::paths::{AgentWorktree, WorktreeState};
use crate::ports::{AgentRecord, Harness};
use crate::tenancy::ClaimedName;

/// Starts an agent in `folder` itself, with no worktree, under a name of its
/// own.
pub fn quick(
    svc: Services<'_>,
    folder: &Path,
    task: Option<Prompt>,
    harness: &dyn Harness,
) -> Result<Launch> {
    let installed = Installed::find(harness)?;
    let folder = folder
        .canonicalize()
        .map_err(io_error(folder.display().to_string()))?;
    if !folder.is_dir() {
        return Err(Error::NotAFolder(folder));
    }
    let repo = svc.vcs.repo_of(&folder).ok().flatten();
    let named_after = repo.as_ref().map_or(folder.as_path(), |repo| repo.path());
    let base = named_after.file_name().unwrap_or_default();
    let base = base.to_string_lossy().into_owned();
    let claimed = ClaimedName::numbered(svc, &base, folder)?;
    let opened = AgentRecord::new(harness.id().clone(), None);
    let launch = start_new(svc, &claimed, installed, &opened, task);
    if launch.is_err() {
        claimed.abandon();
    }
    launch
}

/// What a command given no name acts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Here {
    /// Known by its path, since a worktree of another repo can have the name.
    Worktree(AgentWorktree),
    Entry(Box<Entry>),
}

impl Here {
    pub fn name(&self) -> SessionName {
        match self {
            Self::Worktree(worktree) => worktree.name().session(),
            Self::Entry(entry) => entry.name().clone(),
        }
    }

    pub fn removable(&self) -> Result<Removable> {
        match self {
            Self::Worktree(worktree) => match worktree.state() {
                WorktreeState::Initialising => Err(Error::Creating(worktree.name().clone())),
                WorktreeState::Ready | WorktreeState::Unlinked(_) | WorktreeState::Gone => {
                    Ok(Removable::Worktree(worktree.clone()))
                }
            },
            Self::Entry(entry) => entry
                .removable()
                .ok_or_else(|| Error::NotFound(entry.name().clone())),
        }
    }
}

/// The caller's own agent while `cwd` is in its folder or in no agent's, and
/// refused in another's. For a caller in none, or whose session isn't running,
/// the one agent `cwd` is in.
pub fn here(svc: Services<'_>, cwd: &Path) -> Result<Here> {
    let (snapshot, _) = snapshot(svc)?;
    let own = svc.own.and_then(|own| snapshot.entry(own));
    let own = own.filter(|(_, entry)| entry.presence() == Some(Presence::Live));
    let Some((_, own)) = own else {
        let Around { agents, idle } = around(svc, &snapshot, cwd)?;
        return match one_of(agents)? {
            Some(only) => Ok(only),
            None => one_of(idle)?.ok_or(Error::NobodyHere),
        };
    };
    if !holds(own, cwd) {
        let Around { agents, .. } = around(svc, &snapshot, cwd)?;
        if !agents.is_empty() {
            return Err(Error::AnotherHere {
                own: own.name().clone(),
                here: agents.iter().map(Here::name).collect(),
            });
        }
    }
    Ok(shown(own))
}

fn one_of(mut found: Vec<Here>) -> Result<Option<Here>> {
    if found.len() > 1 {
        return Err(Error::SeveralHere(found.iter().map(Here::name).collect()));
    }
    Ok(found.pop())
}

fn holds(entry: &Entry, cwd: &Path) -> bool {
    let folder = entry.folder().known();
    folder.is_some_and(|folder| cwd.starts_with(folder.path()))
}

fn shown(entry: &Entry) -> Here {
    Here::Entry(Box::new(entry.clone()))
}

/// What is in the innermost checkout around a directory that has any of it.
struct Around {
    agents: Vec<Here>,
    /// A main checkout with no session.
    idle: Vec<Here>,
}

/// Passes over a submodule or a clone with no agent, for the checkout around
/// it. An agent in a folder around a repo, such as the home directory, isn't
/// in the repo.
fn around(svc: Services<'_>, snapshot: &Snapshot, cwd: &Path) -> Result<Around> {
    let repo = svc.vcs.repo_of(cwd)?;
    let mut idle = Vec::new();
    let mut agents: Vec<(Option<PathBuf>, Here)> = Vec::new();
    if let Some((worktree, state)) = svc.layout.enclosing_state(cwd) {
        match state {
            WorktreeState::Ready | WorktreeState::Initialising | WorktreeState::Unlinked(_) => {
                agents.push((
                    Some(worktree.path().to_path_buf()),
                    Here::Worktree(worktree),
                ));
            }
            WorktreeState::Gone => {}
        }
    }
    let entries = snapshot.entries().map(|(_, entry)| entry);
    for entry in entries.filter(|entry| entry.worktree().is_none() && holds(entry, cwd)) {
        let checkout = match entry.kind() {
            EntryKind::Main { repo, session, .. } => {
                let root = Some(repo.root().path().to_path_buf());
                if session.is_none() {
                    idle.push((root, shown(entry)));
                    continue;
                }
                root
            }
            EntryKind::Agent { .. } => continue,
            EntryKind::Adopted { checkout, .. } => Some(checkout.path().to_path_buf()),
            EntryKind::Orphan { .. } => {
                let Some(folder) = entry.path() else {
                    continue;
                };
                if svc.vcs.repo_of(folder)? != repo {
                    continue;
                }
                let worktree = svc.layout.enclosing(folder);
                worktree.map(|worktree| worktree.path().to_path_buf())
            }
        };
        agents.push((checkout, shown(entry)));
    }
    Ok(Around {
        agents: innermost(agents),
        idle: innermost(idle),
    })
}

/// The ones whose checkout, which is around the cwd, is the deepest. Being in
/// none is the shallowest.
fn innermost(found: Vec<(Option<PathBuf>, Here)>) -> Vec<Here> {
    let depth = |checkout: &Option<PathBuf>| {
        let checkout = checkout.as_ref();
        checkout.map(|checkout| checkout.components().count())
    };
    let deepest = found.iter().map(|(checkout, _)| depth(checkout)).max();
    let kept = found
        .into_iter()
        .filter(|(checkout, _)| Some(depth(checkout)) == deepest);
    kept.map(|(_, here)| here).collect()
}
