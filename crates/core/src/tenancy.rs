//! Which checkout a session belongs to. Session names are global, so two
//! checkouts can want the same one, and the directory a session was launched
//! in says whose it is.

use std::io;
use std::path::{Path, PathBuf};

use crate::model::{Checkout, EntryKind, Head, HostedRepo, Presence};
use crate::names::SessionName;
use crate::paths::{AgentWorktree, Layout, resolved};
use crate::ports::{HostError, SessionHost, SessionInfo};
use crate::process::parallel_map;

/// What is at the directory a session was launched in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Now {
    Standing,
    /// Gone from where agent worktrees live. A main checkout never lived
    /// there, so none can have moved from it.
    RemovedWorktree,
    /// Gone from anywhere else, as when a repo is moved or renamed.
    Gone,
}

impl Now {
    /// A directory that can't be read, as when permission is denied, is
    /// taken to stand, so its session isn't given to another checkout.
    fn look(launched: &Path, real: &Path, layout: &Layout) -> Self {
        let stands = match std::fs::metadata(launched) {
            Ok(found) => found.is_dir(),
            Err(error) => !matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ),
        };
        if stands {
            Self::Standing
        } else if [launched, real]
            .iter()
            .any(|path| layout.enclosing(path).is_some())
        {
            Self::RemovedWorktree
        } else {
            Self::Gone
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LaunchDir {
    /// The host doesn't know.
    Unknown,
    Known {
        launched: PathBuf,
        /// `launched` with links followed, and as the disk spells it.
        real: PathBuf,
        now: Now,
    },
}

impl LaunchDir {
    fn look(launched: PathBuf, layout: &Layout) -> Self {
        let real = resolved(&launched);
        Self::Known {
            now: Now::look(&launched, &real, layout),
            launched,
            real,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SeenSession {
    name: SessionName,
    presence: Presence,
    dir: LaunchDir,
}

impl SeenSession {
    fn placed(session: SessionInfo, place: impl FnOnce(PathBuf) -> LaunchDir) -> Self {
        Self {
            presence: session.status.presence(),
            dir: session
                .cwd()
                .map_or(LaunchDir::Unknown, |cwd| place(cwd.to_path_buf())),
            name: session.name,
        }
    }
}

/// The sessions the host listed, with what was at their directories then.
/// It can't be searched for a checkout's session by name, only asked for the
/// [`Tenancy`] of a site.
#[derive(Debug)]
#[cfg_attr(any(test, feature = "testing"), derive(Default))]
pub struct SessionListing(Vec<SeenSession>);

impl SessionListing {
    /// Reads the disk, so never on the UI thread.
    pub(crate) fn look(host: &dyn SessionHost, layout: &Layout) -> Result<Self, HostError> {
        Ok(Self::seen(&host.sessions()?, layout))
    }

    fn seen(sessions: &[SessionInfo], layout: &Layout) -> Self {
        Self(parallel_map(sessions, |session| {
            SeenSession::placed(session.clone(), |cwd| LaunchDir::look(cwd, layout))
        }))
    }

    /// Made-up sessions whose directories have no links in them.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn made_up(sessions: impl IntoIterator<Item = (SessionInfo, Now)>) -> Self {
        let place = |(session, now)| {
            SeenSession::placed(session, |launched| LaunchDir::Known {
                real: launched.clone(),
                launched,
                now,
            })
        };
        Self(sessions.into_iter().map(place).collect())
    }

    pub(crate) fn tenancy(&self, site: &Site) -> Tenancy {
        let name = site.name();
        let Some(session) = self.0.iter().find(|s| s.name == name) else {
            return Tenancy::Vacant(Vacancy(()));
        };
        match &session.dir {
            LaunchDir::Known { launched, real, .. }
                if launched == site.path() || real == site.path() =>
            {
                Tenancy::Ours(OurSession(session.clone()))
            }
            LaunchDir::Known {
                launched,
                now: Now::Standing | Now::RemovedWorktree,
                ..
            } => Tenancy::Theirs {
                at: launched.clone(),
            },
            LaunchDir::Known { now: Now::Gone, .. } | LaunchDir::Unknown => {
                Tenancy::Unplaced(UnplacedSession(session.clone()))
            }
        }
    }

    /// The real paths of the directories sessions were launched in.
    pub(crate) fn dirs(&self) -> impl Iterator<Item = &Path> {
        self.0.iter().filter_map(|session| match &session.dir {
            LaunchDir::Unknown => None,
            LaunchDir::Known { real, .. } => Some(real.as_path()),
        })
    }

    /// The sessions whose name isn't `claimed` by a checkout.
    pub(crate) fn strays(
        &self,
        claimed: impl Fn(&SessionName) -> bool,
    ) -> impl Iterator<Item = Stray<'_>> {
        self.0
            .iter()
            .filter(move |session| !claimed(&session.name))
            .map(Stray)
    }
}

/// A session that is no checkout's own. Its presence is only given out as
/// an entry that says so.
#[derive(Debug)]
pub(crate) struct Stray<'a>(&'a SeenSession);

impl Stray<'_> {
    pub(crate) fn name(&self) -> &SessionName {
        &self.0.name
    }

    pub(crate) fn is_within(&self, path: &Path) -> bool {
        match &self.0.dir {
            LaunchDir::Unknown => false,
            LaunchDir::Known { launched, real, .. } => {
                launched.starts_with(path) || real.starts_with(path)
            }
        }
    }

    pub(crate) fn adopted(&self, checkout: Checkout, head: Head) -> EntryKind {
        EntryKind::Adopted {
            checkout,
            head,
            presence: self.0.presence,
        }
    }

    pub(crate) fn orphan(&self) -> EntryKind {
        EntryKind::Orphan {
            cwd: match &self.0.dir {
                LaunchDir::Unknown => None,
                LaunchDir::Known { launched, .. } => Some(launched.clone()),
            },
            presence: self.0.presence,
        }
    }
}

/// A checkout that can have a session of its own, launched at its path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Site {
    Main(HostedRepo),
    Agent(AgentWorktree),
}

impl Site {
    pub(crate) fn name(&self) -> SessionName {
        match self {
            Self::Main(repo) => repo.host().session().clone(),
            Self::Agent(worktree) => worktree.name().session(),
        }
    }

    pub(crate) fn path(&self) -> &Path {
        match self {
            Self::Main(repo) => repo.root().path(),
            Self::Agent(worktree) => worktree.path(),
        }
    }
}

/// Proof that no session had a site's name.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Vacancy(());

/// A session launched at its site's path, by either spelling of it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct OurSession(SeenSession);

/// A session of a site's name that may be the site's.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct UnplacedSession(SeenSession);

/// What the session of a site's name is to that site. Matches on it list
/// every variant, so each caller says what it does with an unplaced one.
/// Only a [`SessionListing`] makes one that holds a session.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Tenancy {
    Vacant(Vacancy),
    Ours(OurSession),
    /// Launched `at` another directory, which is still there or was an
    /// agent's worktree.
    Theirs {
        at: PathBuf,
    },
    /// Launched somewhere the host doesn't know, or that is gone, as when
    /// the repo was moved or renamed.
    Unplaced(UnplacedSession),
}

impl Tenancy {
    /// Reads the disk, but only for the session of the site's name.
    pub(crate) fn look(
        host: &dyn SessionHost,
        layout: &Layout,
        site: &Site,
    ) -> Result<Self, HostError> {
        let name = site.name();
        let mut sessions = host.sessions()?;
        sessions.retain(|session| session.name == name);
        Ok(SessionListing::seen(&sessions, layout).tenancy(site))
    }
}

/// The session a checkout is shown and opened with, or that it has none.
/// Made only from what a [`Tenancy`] holds, and never from one that is
/// another directory's.
#[derive(Debug)]
pub(crate) struct Occupant(Option<Presence>);

impl Occupant {
    pub(crate) fn presence(&self) -> Option<Presence> {
        self.0
    }
}

impl From<Vacancy> for Occupant {
    fn from(Vacancy(()): Vacancy) -> Self {
        Self(None)
    }
}

impl From<OurSession> for Occupant {
    fn from(OurSession(session): OurSession) -> Self {
        Self(Some(session.presence))
    }
}

impl From<UnplacedSession> for Occupant {
    fn from(UnplacedSession(session): UnplacedSession) -> Self {
        Self(Some(session.presence))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now(launched: &Path, layout: &Layout) -> Now {
        match LaunchDir::look(launched.to_path_buf(), layout) {
            LaunchDir::Known { now, .. } => now,
            LaunchDir::Unknown => panic!("a path was given"),
        }
    }

    #[test]
    fn only_a_directory_that_is_there_stands_and_one_gone_from_the_layout_was_a_worktree() {
        let base = tempfile::tempdir().expect("a temp dir");
        let layout = Layout::new(base.path().join("w")).expect("absolute");
        let file = base.path().join("file");
        std::fs::write(&file, "").expect("writes");
        assert_eq!(now(base.path(), &layout), Now::Standing);
        for gone in [
            file.clone(),
            file.join("under"),
            base.path().join("missing"),
        ] {
            assert_eq!(now(&gone, &layout), Now::Gone, "{}", gone.display());
        }
        for removed in ["w/web/api", "w/web/api/sub"] {
            let removed = base.path().join(removed);
            assert_eq!(now(&removed, &layout), Now::RemovedWorktree);
            std::fs::create_dir_all(&removed).expect("creates");
            assert_eq!(now(&removed, &layout), Now::Standing);
            std::fs::remove_dir_all(base.path().join("w")).expect("removes");
        }
    }
}
