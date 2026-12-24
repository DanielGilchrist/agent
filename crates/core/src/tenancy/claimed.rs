//! Names for new agents. One is claimed before anything is made under it, and
//! until its session exists.

use std::fmt;
use std::path::{Path, PathBuf};

use super::{Bystander, Census, Deletable, Occupant, Site, Tenancy, UnplacedSession, is_same};
use crate::brand::says;
use crate::model::{HostedWorktree, Startable};
use crate::names::SessionName;
use crate::naming;
use crate::ops::{Error, Services, find_session};
use crate::paths::RepoRoot;
use crate::ports::{AgentRecord, HeldName, Launches};

/// What already has the name wanted for a new agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TakenBy {
    /// Another agent whose session isn't there yet.
    Starting,
    MainCheckout(PathBuf),
    Worktree(PathBuf),
    Session(Bystander),
}

impl From<Site> for TakenBy {
    fn from(site: Site) -> Self {
        let at = site.path().to_path_buf();
        match site {
            Site::Main(_) => Self::MainCheckout(at),
            Site::Agent(_) => Self::Worktree(at),
        }
    }
}

impl fmt::Display for TakenBy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Starting => f.write_str(&says("Another agent is starting under it")),
            Self::MainCheckout(at) => write!(
                f,
                "The checkout in {} has it. Run `{me} repo` there to attach to it",
                at.display(),
                me = crate::command::name()
            ),
            Self::Worktree(at) => write!(f, "The worktree in {} has it", at.display()),
            Self::Session(session) => write!(f, "A session has it. {session}"),
        }
    }
}

/// Proof that the name of the agent to start `at` somewhere was free once no
/// other process could take it, which none can until this is dropped.
pub(crate) struct ClaimedName<'a> {
    svc: Services<'a>,
    at: Startable,
    left: Option<AgentRecord>,
    _held: Box<dyn HeldName + 'a>,
}

impl<'a> ClaimedName<'a> {
    /// The first free `base-<number>`, counting from 2, for a quick agent in
    /// `folder`.
    pub(crate) fn numbered(svc: Services<'a>, base: &str, folder: PathBuf) -> Result<Self, Error> {
        let limit = svc.host.name_limit();
        let is_taken = |census: &Census, name: &SessionName| {
            census.checkout(svc, name).is_some() || census.sessions_called(name).next().is_some()
        };
        let mut last_look: Option<Census> = None;
        let mut number = 1;
        loop {
            number += 1;
            let host = limit.admit(naming::numbered(base, number, limit)?.session())?;
            let name = host.session();
            if last_look.as_ref().is_some_and(|seen| is_taken(seen, name)) || is_kept(svc, name)? {
                continue;
            }
            let Some(held) = svc.store.hold(name)? else {
                continue;
            };
            let seen = last_look.insert(Census::take(svc)?);
            if is_taken(seen, name) || is_kept(svc, name)? {
                continue;
            }
            return Ok(Self {
                svc,
                left: svc.store.record(name)?,
                at: Startable::quick(host, folder),
                _held: held,
            });
        }
    }

    pub(crate) fn at(&self) -> &Startable {
        &self.at
    }

    /// The record left by an agent that is gone, for the new one's to replace.
    pub(crate) fn left(&self) -> Option<&AgentRecord> {
        self.left.as_ref()
    }

    /// Leaves nothing under the name, unless its session was made after all.
    pub(crate) fn abandon(self) {
        let name = self.at.host_name().session();
        let forgotten = || -> Result<(), Error> {
            if find_session(self.svc, name)?.is_none() {
                let record = self.svc.store.record(name)?.map(Box::new);
                let name = name.clone();
                let _ = self.svc.store.forget(&Deletable { name, record })?;
            }
            Ok(())
        };
        if let Err(e) = forgotten() {
            let note = format!("{name}: what a failed start left is still there: {e}");
            self.svc.store.note(&note);
        }
    }
}

/// Whether anything of an agent is kept under `name`. A record that was never
/// launched, with no scratch directory, is what a start that was killed left.
fn is_kept(svc: Services<'_>, name: &SessionName) -> Result<bool, Error> {
    let never_ran = matches!(svc.store.record(name), Ok(Some(left)) if *left.launches() == Launches::Never)
        && svc.store.existing_scratch(name)?.is_none();
    let kept = svc.store.kept()?;
    let mut kept = kept.iter().filter(|kept| is_same(kept, name));
    Ok(kept.any(|kept| !never_ran || kept != name))
}

/// A [`ClaimedName`] with the worktree to make under it.
pub(crate) struct ClaimedWorktree<'a> {
    name: ClaimedName<'a>,
    worktree: HostedWorktree,
    occupant: Occupant,
}

impl<'a> ClaimedWorktree<'a> {
    /// Refused when anything but a session launched in this very worktree,
    /// before it went, has the name.
    pub(crate) fn claim(
        svc: Services<'a>,
        repo: &RepoRoot,
        worktree: HostedWorktree,
    ) -> Result<Self, Error> {
        let name = worktree.host().session();
        let taken = |by| Error::Taken {
            name: name.clone(),
            by,
        };
        let held = svc.store.hold(name)?;
        let held = held.ok_or_else(|| taken(TakenBy::Starting))?;
        let mut census = Census::take(svc)?;
        census.listed.push(repo.clone());
        if let Some(site) = census.checkout(svc, name) {
            return Err(taken(site.into()));
        }
        let by_session = |launched: Option<&Path>| {
            let launched = launched.map(Path::to_path_buf);
            taken(TakenBy::Session(Bystander { launched }))
        };
        if let Some(other) = census.sessions_called(name).find(|s| s.info.name != *name) {
            return Err(by_session(other.info.cwd()));
        }
        let occupant = match census.sessions.tenancy(&Site::Agent(worktree.at().clone())) {
            Tenancy::Vacant(vacancy) => vacancy.into(),
            Tenancy::Ours(session) => session.into(),
            Tenancy::Theirs { at } => return Err(by_session(Some(&at))),
            Tenancy::Unplaced(UnplacedSession(session)) => {
                return Err(by_session(session.info.cwd()));
            }
        };
        let left = svc.store.record(name)?;
        Ok(Self {
            name: ClaimedName {
                svc,
                at: Startable::worktree(worktree.clone()),
                left,
                _held: held,
            },
            worktree,
            occupant,
        })
    }

    pub(crate) fn worktree(&self) -> &HostedWorktree {
        &self.worktree
    }

    /// The name for a new agent, unless a session is already there under it.
    pub(crate) fn unoccupied(&self) -> Option<&ClaimedName<'a>> {
        match self.occupant.presence() {
            Some(_) => None,
            None => Some(&self.name),
        }
    }
}
