//! What else runs in an agent worktree that is removed.

use std::fmt;
use std::io;
use std::path::PathBuf;

use super::{Census, Doomed, Picked, SessionListing, Site, Stray};
use crate::model::{ListedSession, Presence, Whose};
use crate::names::SessionName;
use crate::ops::{Error, LastSeen, Services};
use crate::paths::{AgentWorktree, TrashSlot, resolved};

/// The sessions launched in an agent worktree or a folder under it, by name,
/// apart from the worktree's own.
#[derive(Debug)]
pub(crate) struct Inside {
    /// The quick agents.
    pub(crate) agents: Vec<Picked>,
    pub(crate) strangers: Vec<Stranger>,
}

/// A session in a worktree that is never stopped with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stranger {
    session: Picked,
    why: WhyStranger,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum WhyStranger {
    /// Another program launched it.
    Foreign,
    /// The checkout at this path has its name, so what is kept under the name
    /// can be that checkout's.
    Namesake(PathBuf),
}

impl fmt::Display for WhyStranger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Foreign => write!(f, "It wasn't started by {}", crate::command::name()),
            Self::Namesake(at) => write!(f, "The checkout in {} has its name", at.display()),
        }
    }
}

impl fmt::Display for Stranger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (seen, spared) = match self.session.presence() {
            Presence::Live => (LastSeen::Running, "stopped"),
            Presence::Exited => (LastSeen::Exited, "deleted"),
        };
        write!(
            f,
            "{} ({seen}) loses its folder but isn't {spared}. {}",
            self.name(),
            self.why
        )
    }
}

impl Stranger {
    pub(crate) fn name(&self) -> &SessionName {
        self.session.name()
    }

    /// As [`Picked::covers`].
    pub(crate) fn covers(&self, now: &Self) -> bool {
        self.session.covers(&now.session)
    }
}

/// The sessions in the worktree, by either spelling of its path. Reads the
/// disk.
fn within<'a>(
    sessions: &'a SessionListing,
    worktree: &AgentWorktree,
) -> impl Iterator<Item = Stray<'a>> {
    let at = worktree.path().to_path_buf();
    let real = resolved(&at);
    sessions
        .strays(|_| false)
        .filter(move |stray| stray.is_within(&at) || stray.is_within(&real))
}

impl Inside {
    pub(crate) fn look(svc: Services<'_>, census: &Census, worktree: &AgentWorktree) -> Self {
        let site = Site::Agent(worktree.clone());
        let mut agents = Vec::new();
        let mut strangers = Vec::new();
        for stray in within(&census.sessions, worktree) {
            if stray.is_ours(&site) {
                continue;
            }
            let why = match census.checkout(svc, stray.name()) {
                Some(checkout) => WhyStranger::Namesake(checkout.path().to_path_buf()),
                None => match stray.whose(svc.layout, svc.host.name_limit()) {
                    Whose::Quick(_) => {
                        agents.push(stray.picked());
                        continue;
                    }
                    Whose::Foreign => WhyStranger::Foreign,
                    Whose::Worktree(own) => WhyStranger::Namesake(own.at().path().to_path_buf()),
                },
            };
            strangers.push(Stranger {
                session: stray.picked(),
                why,
            });
        }
        agents.sort_by(|one, other| one.name().cmp(other.name()));
        strangers.sort_by(|one, other| one.name().cmp(other.name()));
        Self { agents, strangers }
    }
}

/// Proof that, a moment ago, no session was in a worktree but those held here,
/// which can't be started, and strangers the user was shown. One made since
/// isn't noticed.
pub(crate) struct Vacated<'a> {
    worktree: AgentWorktree,
    left: Left<'a>,
}

/// What goes once its worktree has.
pub(crate) struct Left<'a> {
    pub(crate) own: Doomed<'a>,
    pub(crate) inside: Vec<(SessionName, Doomed<'a>)>,
}

impl<'a> Vacated<'a> {
    /// Asks git nothing, since that takes time in which another can start.
    pub(crate) fn look(
        svc: Services<'_>,
        worktree: &AgentWorktree,
        left: Left<'a>,
        shown: &[Stranger],
    ) -> Result<Self, Error> {
        let sessions = SessionListing::look(svc.host, svc.store, svc.layout)?;
        let inside = left.inside.iter().map(|(_, doomed)| doomed);
        let doomed = std::iter::once(&left.own).chain(inside);
        let doomed: Vec<&ListedSession> = doomed.filter_map(Doomed::session).collect();
        for found in within(&sessions, worktree).map(|stray| stray.picked()) {
            let was_shown = shown.iter().any(|shown| shown.session.covers(&found));
            if !was_shown && !doomed.contains(&&found.listed()) {
                return Err(Error::Changed(found.name().clone()));
            }
        }
        Ok(Self {
            worktree: worktree.clone(),
            left,
        })
    }

    pub(crate) fn move_to(self, slot: &TrashSlot) -> io::Result<Left<'a>> {
        std::fs::rename(self.worktree.path(), slot.path())?;
        Ok(self.left)
    }
}
