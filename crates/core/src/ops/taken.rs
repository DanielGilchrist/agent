//! Whether a name is free for a new agent. Case is ignored, since the store's
//! files and the folders can be on a disk that ignores it.

use super::{Error, NamedRepo, Result, Services, io_error};
use crate::discover::Warning;
use crate::model::HostedWorktree;
use crate::names::{NameError, NameLimit, SessionName};
use crate::paths::{Layout, RepoRoot, resolved};
use crate::ports::{SessionInfo, SessionStatus};
use crate::tenancy::{SessionListing, Site, Sites};

/// Every name something goes by, or has kept something under.
pub(super) struct Names {
    sites: Vec<Site>,
    listed: Vec<RepoRoot>,
    /// Of sessions and what the store keeps.
    others: Vec<SessionName>,
}

impl Names {
    /// Reads the disk and asks git about every repo.
    pub(super) fn look(svc: Services<'_>) -> Result<Self> {
        let sessions = svc.host.sessions()?;
        let sites = Sites::look(svc, &SessionListing::seen(&sessions, svc.layout))?;
        for warning in sites.warnings {
            if let Warning::Scan { root, error } = warning {
                return Err(io_error(format!("scanning {}", root.display()))(error));
            }
        }
        let kept = [svc.store.recorded()?, svc.store.pinned()?].concat();
        Ok(Self {
            sites: sites.found,
            listed: sites.listed,
            others: sessions
                .into_iter()
                .map(|session| session.name)
                .chain(kept)
                .chain(svc.store.activities()?.into_keys())
                .collect(),
        })
    }

    /// A repo that was listed at `free` and is gone from there has no name.
    pub(super) fn take(
        &self,
        svc: Services<'_>,
        name: &SessionName,
        free: Option<&RepoRoot>,
    ) -> Result<bool> {
        Ok(self.site(name).is_some()
            || self.listed(name).any(|repo| Some(repo) != free)
            || self.others(name).next().is_some()
            || svc.store.existing_scratch(name)?.is_some())
    }

    fn site(&self, name: &SessionName) -> Option<&Site> {
        self.sites.iter().find(|site| same(site.name(), name))
    }

    fn listed(&self, name: &SessionName) -> impl Iterator<Item = &RepoRoot> {
        self.listed.iter().filter(|repo| same(repo.name(), name))
    }

    fn others(&self, name: &SessionName) -> impl Iterator<Item = &SessionName> {
        self.others.iter().filter(|other| same(other, name))
    }
}

fn same(one: impl AsRef<str>, other: &SessionName) -> bool {
    one.as_ref().eq_ignore_ascii_case(other.as_str())
}

/// As [`Names::take`].
pub(super) fn is_taken(
    svc: Services<'_>,
    name: &SessionName,
    free: Option<&RepoRoot>,
) -> Result<bool> {
    Names::look(svc)?.take(svc, name, free)
}

/// The worktree that the live session of its name was launched in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StillRunning(HostedWorktree);

impl StillRunning {
    pub(super) fn find(
        session: &SessionInfo,
        layout: &Layout,
        limit: NameLimit,
    ) -> Result<Option<Self>, NameError> {
        let SessionStatus::Live { cwd: Some(cwd) } = &session.status else {
            return Ok(None);
        };
        let at = layout.enclosing(cwd);
        at.filter(|at| at.name().session() == session.name)
            .map(|at| HostedWorktree::admit(limit, at).map(Self))
            .transpose()
    }

    pub(super) fn hosted(&self) -> &HostedWorktree {
        &self.0
    }
}

/// A worktree that can be made, since its agent has its name to itself.
pub(super) struct NewWorktree<'a>(&'a HostedWorktree);

impl<'a> NewWorktree<'a> {
    /// Refuses a name anything has, but for a session of exactly that name and
    /// what is kept under it. Those can be what a worktree removed before left,
    /// and an agent made again takes them up.
    pub(super) fn find(svc: Services<'_>, worktree: &'a HostedWorktree) -> Result<Self> {
        let name = worktree.host().session();
        let names = Names::look(svc)?;
        if let Some(site) = names.site(name) {
            return Err(match site {
                Site::NoRepo(folder) => Error::InOwnFolder {
                    name: site.name(),
                    folder: folder.clone(),
                },
                Site::Main(repo) => NamedRepo::There(repo.root().clone()).into(),
                Site::Agent(worktree) => Error::SessionElsewhere {
                    name: site.name(),
                    path: worktree.path().to_path_buf(),
                },
            });
        }
        if let Some(repo) = names.listed(name).next() {
            let named = match repo.path().try_exists() {
                Ok(false) => NamedRepo::Gone,
                Ok(true) | Err(_) => NamedRepo::There,
            };
            return Err(named(repo.clone()).into());
        }
        if let Some(other) = names.others(name).find(|other| *other != name) {
            return Err(Error::OtherCase(other.clone()));
        }
        let scratch = svc.store.existing_scratch(name)?.map(|dir| resolved(&dir));
        let spelled = scratch.as_deref().and_then(|dir| dir.file_name()?.to_str());
        match spelled.and_then(|name| name.parse::<SessionName>().ok()) {
            Some(other) if other != *name && same(&other, name) => Err(Error::OtherCase(other)),
            Some(_) | None => Ok(Self(worktree)),
        }
    }

    pub(super) fn again(StillRunning(worktree): &'a StillRunning) -> Self {
        Self(worktree)
    }

    pub(super) fn hosted(&self) -> &'a HostedWorktree {
        self.0
    }
}
