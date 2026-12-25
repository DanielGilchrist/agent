//! The process an agent's harness keeps running with no terminal, stopped
//! along with the agent.

use super::restart::{Patience, clear};
use super::{Error, Result, Services};
use crate::conversation::{OwnConversation, also_in};
use crate::model::{Presence, Running};
use crate::names::SessionName;
use crate::ports::{Harness, Lookup, SurvivorState};
use crate::sentence::Sentence;
use crate::tenancy::Conversant;

/// What stopping an agent does to the background session of its
/// conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackgroundFate {
    NoneFound,
    /// The agent's conversation isn't known, so nothing is looked for.
    Unknown,
    Stops(SurvivorState),
    /// The agent named is in the same conversation, so it isn't looked for:
    /// it could be that agent's.
    Stays(SessionName),
}

impl BackgroundFate {
    pub(super) fn stops(&self) -> Option<SurvivorState> {
        match self {
            Self::Stops(state) => Some(*state),
            Self::NoneFound | Self::Unknown | Self::Stays(_) => None,
        }
    }

    /// Why one may be left running, to follow `any`.
    pub fn staying(&self) -> Option<Sentence> {
        match self {
            Self::Stays(other) => Some(Sentence::naming(
                "background session stays for ",
                other,
                ", which is in the same conversation",
            )),
            Self::Unknown => {
                Some("background session stays, since its conversation isn't known".into())
            }
            Self::NoneFound | Self::Stops(_) => None,
        }
    }
}

/// A session to kill, with what the user was shown would stop beside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kill {
    pub(super) running: Running,
    pub(super) shown: Shown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Shown {
    /// Nothing was looked for before asking.
    Unlooked,
    Looked(BackgroundFate),
}

impl Kill {
    pub fn name(&self) -> &SessionName {
        self.running.name()
    }
}

impl From<Running> for Kill {
    fn from(running: Running) -> Self {
        Self {
            running,
            shown: Shown::Unlooked,
        }
    }
}

enum Looked {
    Found(Lookup),
    SharedWith(SessionName),
    Unrecorded,
}

/// What is said of an agent that nothing is looked for. Nothing is stopped or
/// deleted by it, so a record that can't be read is only a conversation that
/// isn't known.
fn unlooked(svc: Services<'_>, name: &SessionName) -> BackgroundFate {
    match OwnConversation::of(svc.store, name) {
        Ok(OwnConversation::NotYet) => BackgroundFate::NoneFound,
        Ok(OwnConversation::Last { .. } | OwnConversation::Unrecorded { .. }) | Err(_) => {
            BackgroundFate::Unknown
        }
    }
}

/// Where the background session of an agent about to be stopped is looked
/// for, by the agent's conversation alone.
struct Background<'a> {
    svc: Services<'a>,
    harness: &'a dyn Harness,
    agent: Conversant,
}

impl<'a> Background<'a> {
    /// `None` when there is no agent whose own the conversation is, or it has
    /// no record.
    fn of(svc: Services<'a>, agent: Option<Conversant>) -> Result<Option<Self>> {
        let Some(agent) = agent else {
            return Ok(None);
        };
        let Some(record) = svc.store.record(agent.name())? else {
            return Ok(None);
        };
        let harness = svc
            .harnesses
            .get(record.harness())
            .ok_or_else(|| Error::UnknownHarness(record.harness().clone()))?;
        Ok(Some(Self {
            svc,
            harness,
            agent,
        }))
    }

    /// The conversation is read each time, since a harness can move it to
    /// another process as the session ends. One that was never recorded could
    /// only be guessed from what is in the folder, so nothing is found for it.
    fn look(&self) -> Result<Looked> {
        let name = self.agent.name();
        let own = OwnConversation::of(self.svc.store, name)?;
        let current = match &own {
            OwnConversation::NotYet => return Ok(Looked::Found(Lookup::Gone)),
            OwnConversation::Unrecorded { .. } => return Ok(Looked::Unrecorded),
            OwnConversation::Last { current, .. } => &current.current,
        };
        Ok(match also_in(self.svc.store, name, &current.at)? {
            Some(other) => Looked::SharedWith(other),
            None => Looked::Found(self.harness.survivor(self.agent.workdir(), &own)?),
        })
    }

    /// What stopping the agent would stop beside its session, which was
    /// `seen`. A process in the terminal of a live session is that session's
    /// own.
    fn beside(&self, seen: Presence) -> Result<BackgroundFate> {
        match (self.look()?, seen) {
            (Looked::SharedWith(other), _) => Ok(BackgroundFate::Stays(other)),
            (Looked::Unrecorded, _) => Ok(BackgroundFate::Unknown),
            (Looked::Found(Lookup::Survivor(survivor)), _) => {
                Ok(BackgroundFate::Stops(survivor.state()))
            }
            (Looked::Found(Lookup::NotYet(_)), Presence::Exited) => Err(Error::StillInTerminal {
                name: self.agent.name().clone(),
                label: self.harness.label(),
            }),
            (Looked::Found(Lookup::NotYet(_)), Presence::Live)
            | (Looked::Found(Lookup::Elsewhere | Lookup::Gone), _) => Ok(BackgroundFate::NoneFound),
        }
    }

    /// Returns what it did once nothing of the conversation runs in the
    /// background. One open in a terminal in another directory is the user's
    /// and is left.
    fn stop(&self, patience: Patience) -> Result<BackgroundFate> {
        let mut did = BackgroundFate::NoneFound;
        let lookup = || {
            Ok(match self.look()? {
                Looked::SharedWith(other) => {
                    did = BackgroundFate::Stays(other);
                    Lookup::Gone
                }
                Looked::Unrecorded => {
                    did = BackgroundFate::Unknown;
                    Lookup::Gone
                }
                Looked::Found(Lookup::Survivor(survivor)) => {
                    did = BackgroundFate::Stops(survivor.state());
                    Lookup::Survivor(survivor)
                }
                Looked::Found(lookup) => lookup,
            })
        };
        clear(self.agent.name(), self.harness.label(), lookup, patience)?;
        Ok(did)
    }
}

/// The background session of an agent whose session was `seen`, which is
/// `None` when what is kept under its name may be another's.
pub(super) fn beside(
    svc: Services<'_>,
    name: &SessionName,
    agent: Option<Conversant>,
    seen: Presence,
) -> Result<BackgroundFate> {
    match Background::of(svc, agent)? {
        Some(background) => background.beside(seen),
        None => Ok(unlooked(svc, name)),
    }
}

/// Proof that an agent, and its background session if it stops, were stopped.
pub(super) struct Halted {
    background: BackgroundFate,
}

impl Halted {
    pub(super) fn into_background(self) -> BackgroundFate {
        self.background
    }
}

/// Stops the session the caller found `running`, if it was, then the
/// background one. Refused before touching either when the background one is
/// more than the user was `shown`.
pub(super) fn halt(
    svc: Services<'_>,
    name: &SessionName,
    agent: Option<Conversant>,
    running: Option<&Running>,
    shown: &BackgroundFate,
    patience: Patience,
) -> Result<Halted> {
    let seen = running.map_or(Presence::Exited, |_| Presence::Live);
    let background = Background::of(svc, agent)?;
    let found = match &background {
        Some(background) => background.beside(seen)?,
        None => unlooked(svc, name),
    };
    if found.stops() > shown.stops() {
        return Err(Error::Changed(name.clone()));
    }
    if let Some(running) = running {
        svc.host.kill(running)?;
    }
    let background = match (background, seen, &found) {
        (Some(background), Presence::Live, _)
        | (Some(background), Presence::Exited, BackgroundFate::Stops(_)) => {
            background.stop(patience)?
        }
        (None, ..)
        | (
            Some(_),
            Presence::Exited,
            BackgroundFate::NoneFound | BackgroundFate::Unknown | BackgroundFate::Stays(_),
        ) => found,
    };
    Ok(Halted { background })
}

/// Stops a session, and the background session of its conversation, and
/// returns what became of that one. The session can be resurrected later.
/// When nothing was looked for before asking, the session is stopped even
/// when the background one can't be, which is then the error. It can take
/// seconds.
pub fn kill(svc: Services<'_>, kill: &Kill) -> Result<BackgroundFate> {
    kill_within(svc, kill, Patience::SETTLE)
}

pub(super) fn kill_within(
    svc: Services<'_>,
    Kill { running, shown }: &Kill,
    patience: Patience,
) -> Result<BackgroundFate> {
    let name = running.name();
    let agent =
        Conversant::running(svc.host, running)?.ok_or_else(|| Error::Changed(name.clone()))?;
    match shown {
        Shown::Looked(shown) => {
            let halted = halt(svc, name, Some(agent), Some(running), shown, patience)?;
            Ok(halted.into_background())
        }
        Shown::Unlooked => {
            svc.host.kill(running)?;
            match Background::of(svc, Some(agent))? {
                Some(background) => background.stop(patience),
                None => Ok(BackgroundFate::NoneFound),
            }
        }
    }
}
