//! The process an agent's harness keeps running with no terminal, stopped
//! along with the agent.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use super::restart::{Patience, clear};
use super::{Error, Result, Services};
use crate::activity::TranscriptRef;
use crate::conversation::{OwnConversation, also_in};
use crate::model::{Presence, Running};
use crate::names::SessionName;
use crate::ports::{Harness, HarnessError, Lookup, SurvivorState};
use crate::process::parallel_map;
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
    /// Whether `now` stops no more than this does.
    pub(super) fn covers(&self, now: &Self) -> bool {
        now.stops() <= self.stops()
    }

    fn stops(&self) -> Option<SurvivorState> {
        match self {
            Self::Stops(state) => Some(*state),
            Self::NoneFound | Self::Unknown | Self::Stays(_) => None,
        }
    }

    /// Why one may be left running, to follow `any`.
    pub fn staying(&self) -> Option<String> {
        match self {
            Self::Stays(other) => Some(format!(
                "background session stays for {other}, which is in the same conversation"
            )),
            Self::Unknown => {
                Some("background session stays, since its conversation isn't known".to_string())
            }
            Self::NoneFound | Self::Stops(_) => None,
        }
    }

    /// [`Self::staying`] as a sentence with no full stop.
    pub fn left(&self) -> Option<String> {
        self.staying().map(|why| format!("Any {why}"))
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

/// The agents that are stopped together, each as it was seen. One in the
/// conversation of another of them doesn't keep its background session. One
/// with no [`Conversant`] is left out, since what is recorded under its name
/// can be another's.
pub(super) struct Together(HashMap<SessionName, Member>);

struct Member {
    workdir: Option<PathBuf>,
    seen: Presence,
}

impl Together {
    pub(super) fn of<'a>(
        agents: impl IntoIterator<Item = (Option<&'a Conversant>, Presence)>,
    ) -> Self {
        let members = agents.into_iter().filter_map(|(agent, seen)| {
            let agent = agent?;
            let workdir = agent.workdir().map(Path::to_path_buf);
            Some((agent.name().clone(), Member { workdir, seen }))
        });
        Self(members.collect())
    }
}

enum Looked {
    /// `seen` is live while any agent stopped together with this one runs in
    /// the conversation, itself included.
    Found {
        lookup: Lookup,
        seen: Presence,
    },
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
    name: &'a SessionName,
    member: &'a Member,
    together: &'a Together,
}

impl<'a> Background<'a> {
    /// `None` when what is kept under the name may be another's, or there is
    /// no record.
    fn of(
        svc: Services<'a>,
        name: &'a SessionName,
        together: &'a Together,
    ) -> Result<Option<Self>> {
        let Some(member) = together.0.get(name) else {
            return Ok(None);
        };
        let Some(record) = svc.store.record(name)? else {
            return Ok(None);
        };
        let harness = svc
            .harnesses
            .get(record.harness())
            .ok_or_else(|| Error::UnknownHarness(record.harness().clone()))?;
        Ok(Some(Self {
            svc,
            harness,
            name,
            member,
            together,
        }))
    }

    /// The conversation is read each time, since a harness can move it to
    /// another process as the session ends. One that was never recorded could
    /// only be guessed from what is in the folder, so nothing is found for it.
    fn look(&self) -> Result<Looked> {
        let own = OwnConversation::of(self.svc.store, self.name)?;
        let current = match &own {
            OwnConversation::NotYet => {
                return Ok(Looked::Found {
                    lookup: Lookup::Gone,
                    seen: Presence::Exited,
                });
            }
            OwnConversation::Unrecorded { .. } => return Ok(Looked::Unrecorded),
            OwnConversation::Last { current, .. } => current,
        };
        let mut in_it = vec![self.member];
        for other in also_in(self.svc.store, self.name, &current.at)? {
            match self.together.0.get(&other) {
                None => return Ok(Looked::SharedWith(other)),
                Some(member) => in_it.push(member),
            }
        }
        Ok(Looked::Found {
            lookup: self.find(&own, &in_it)?,
            seen: if in_it.iter().any(|member| member.seen == Presence::Live) {
                Presence::Live
            } else {
                Presence::Exited
            },
        })
    }

    /// What is in the terminal of one agent's folder is elsewhere for another
    /// in the same conversation, so it is looked for from each.
    fn find(&self, own: &OwnConversation, in_it: &[&Member]) -> Result<Lookup> {
        let rank = |lookup: &Lookup| match lookup {
            Lookup::Gone => 0,
            Lookup::Elsewhere => 1,
            Lookup::NotYet(_) => 2,
            Lookup::Survivor(_) => 3,
        };
        let folders: BTreeSet<Option<&Path>> = in_it
            .iter()
            .map(|member| member.workdir.as_deref())
            .collect();
        let mut found = Lookup::Gone;
        for folder in folders {
            let next = self.harness.survivor(folder, own)?;
            if rank(&next) > rank(&found) {
                found = next;
            }
        }
        Ok(found)
    }

    /// Says which of several agents a harness failed for.
    fn named(&self, error: Error) -> Error {
        match error {
            Error::Harness(HarnessError { context, source }) => Error::Harness(HarnessError {
                context: format!("{}: {context}", self.name),
                source,
            }),
            named => named,
        }
    }

    /// What stopping the agent would stop beside its session. A process in
    /// the terminal of a live session is that session's own.
    fn beside(&self) -> Result<BackgroundFate> {
        let (lookup, seen) = match self.look().map_err(|error| self.named(error))? {
            Looked::SharedWith(other) => return Ok(BackgroundFate::Stays(other)),
            Looked::Unrecorded => return Ok(BackgroundFate::Unknown),
            Looked::Found { lookup, seen } => (lookup, seen),
        };
        match (lookup, seen) {
            (Lookup::Survivor(survivor), _) => Ok(BackgroundFate::Stops(survivor.state())),
            (Lookup::NotYet(_), Presence::Exited) => Err(Error::StillInTerminal {
                name: self.name.clone(),
                label: self.harness.label(),
            }),
            (Lookup::NotYet(_), Presence::Live) | (Lookup::Elsewhere | Lookup::Gone, _) => {
                Ok(BackgroundFate::NoneFound)
            }
        }
    }

    /// Returns what it did once nothing of the conversation runs in the
    /// background. One open in a terminal in another directory is the user's
    /// and is left. A session that ends can go on in the background, but one
    /// that had exited has nothing to add to what was `shown`.
    fn stop(&self, shown: &BackgroundFate, patience: Patience) -> Result<BackgroundFate> {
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
                Looked::Found { lookup, seen } => {
                    if let Lookup::Survivor(survivor) = &lookup {
                        let more = Some(survivor.state()) > shown.stops();
                        if did == BackgroundFate::NoneFound && seen == Presence::Exited && more {
                            return Err(Error::Changed(self.name.clone()));
                        }
                        did = BackgroundFate::Stops(survivor.state());
                    }
                    lookup
                }
            })
        };
        clear(self.name, self.harness.label(), lookup, patience)?;
        Ok(did)
    }
}

/// What stopping an agent, with those it is stopped `together` with, does to
/// the background session of its conversation.
pub(super) fn beside(
    svc: Services<'_>,
    name: &SessionName,
    together: &Together,
) -> Result<BackgroundFate> {
    match Background::of(svc, name, together)? {
        Some(background) => background.beside(),
        None => Ok(unlooked(svc, name)),
    }
}

/// An agent to stop.
pub(super) struct ToHalt {
    pub(super) name: SessionName,
    /// `None` when what is kept under its name may be another's.
    pub(super) agent: Option<Conversant>,
    /// Its session, if the caller found it running.
    pub(super) running: Option<Running>,
    /// What the user was shown would stop beside it.
    pub(super) shown: BackgroundFate,
}

impl ToHalt {
    fn seen(&self) -> (Option<&Conversant>, Presence) {
        let seen = match self.running {
            Some(_) => Presence::Live,
            None => Presence::Exited,
        };
        (self.agent.as_ref(), seen)
    }

    /// Refused when its background session is more than the user was shown.
    fn check(&self, svc: Services<'_>, together: &Together) -> Result<()> {
        if self.shown.covers(&beside(svc, &self.name, together)?) {
            Ok(())
        } else {
            Err(Error::Changed(self.name.clone()))
        }
    }

    fn kill(&self, svc: Services<'_>) -> Result<()> {
        if let Some(running) = &self.running {
            svc.host.kill(running)?;
        }
        Ok(())
    }

    fn stop_background(
        &self,
        svc: Services<'_>,
        together: &Together,
        patience: Patience,
    ) -> Result<BackgroundFate> {
        match Background::of(svc, &self.name, together)? {
            Some(background) => background.stop(&self.shown, patience),
            None => Ok(unlooked(svc, &self.name)),
        }
    }
}

/// Proof that the session `of` was seen with is killed, if it was running,
/// and that no background session of its conversation that was its to stop was
/// left after that. Either can have been started again since.
pub(super) struct Halted<T> {
    of: T,
    background: BackgroundFate,
}

impl<T> Halted<T> {
    pub(super) fn of(&self) -> &T {
        &self.of
    }

    /// With what became of its background session.
    pub(super) fn into_parts(self) -> (T, BackgroundFate) {
        (self.of, self.background)
    }
}

/// Some of the agents to be removed together couldn't be stopped, so none was
/// removed.
#[derive(Debug)]
pub struct NotStopped {
    failed: Vec<(SessionName, Arc<Error>)>,
    /// Those that were running, or whose background session was, and aren't
    /// any more.
    stopped: Vec<SessionName>,
}

impl NotStopped {
    fn of<'a>(done: impl IntoIterator<Item = (&'a ToHalt, Stopping)>) -> Self {
        let mut failed = Vec::new();
        let mut stopped = Vec::new();
        for (agent, did) in done {
            let name = agent.name.clone();
            match did {
                Err(why) => failed.push((name, why)),
                Ok(BackgroundFate::Stops(_)) => stopped.push(name),
                Ok(_) if agent.running.is_some() => stopped.push(name),
                Ok(_) => {}
            }
        }
        Self { failed, stopped }
    }
}

impl fmt::Display for NotStopped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (name, why) in &self.failed {
            write!(f, "couldn't stop {name}: {why}. ")?;
        }
        match self.stopped.as_slice() {
            [] => {}
            [one] => write!(f, "{one} is stopped. ")?,
            [first @ .., last] => {
                write!(
                    f,
                    "{} and {last} are stopped. ",
                    super::comma_separated(first)
                )?;
            }
        }
        f.write_str("Nothing was removed.")
    }
}

/// Stops the background session of each conversation once, whichever of the
/// agents in it asks, and answers all of them with that.
struct Stops<'a> {
    svc: Services<'a>,
    together: &'a Together,
    patience: Patience,
    conversations: BTreeMap<TranscriptRef, OnceLock<Stopping>>,
}

type Stopping = Result<BackgroundFate, Arc<Error>>;

impl<'a> Stops<'a> {
    fn new(svc: Services<'a>, together: &'a Together, patience: Patience) -> Self {
        let names = together.0.keys();
        Self {
            svc,
            together,
            patience,
            conversations: names
                .filter_map(|name| Some((conversation(svc, name)?, OnceLock::new())))
                .collect(),
        }
    }

    /// An agent that moved to another conversation since is on its own.
    fn stop(&self, agent: &ToHalt) -> Stopping {
        let stop = || {
            agent
                .stop_background(self.svc, self.together, self.patience)
                .map_err(Arc::new)
        };
        let of_its_own = self.together.0.contains_key(&agent.name);
        let at = of_its_own.then(|| conversation(self.svc, &agent.name));
        match at.flatten().and_then(|at| self.conversations.get(&at)) {
            Some(once) => once.get_or_init(stop).clone(),
            None => stop(),
        }
    }
}

/// `None` when it isn't known. A record that can't be read fails the stop,
/// which reads it again.
fn conversation(svc: Services<'_>, name: &SessionName) -> Option<TranscriptRef> {
    match OwnConversation::of(svc.store, name) {
        Ok(OwnConversation::Last { current, .. }) => Some(current.at),
        Ok(OwnConversation::NotYet | OwnConversation::Unrecorded { .. }) | Err(_) => None,
    }
}

/// Stops one agent and its background session. Refused before touching either
/// when the background one is more than the user was shown.
pub(super) fn halt<T>(
    svc: Services<'_>,
    (of, agent): (T, ToHalt),
    patience: Patience,
) -> Result<Halted<T>> {
    let alone = Together::of([agent.seen()]);
    agent.check(svc, &alone)?;
    agent.kill(svc)?;
    let background = agent.stop_background(svc, &alone, patience)?;
    Ok(Halted { of, background })
}

/// [`halt`] for a worktree's `own` agent and the `others` in it, sessions
/// first. Refused before touching any when one is refused. After that a
/// failure of one doesn't keep the rest from being stopped.
pub(super) fn halt_together<A, B>(
    svc: Services<'_>,
    own: (A, ToHalt),
    others: Vec<(B, ToHalt)>,
    patience: Patience,
) -> Result<(Halted<A>, Vec<Halted<B>>)> {
    let agents: Vec<&ToHalt> = std::iter::once(&own.1)
        .chain(others.iter().map(|(_, agent)| agent))
        .collect();
    let together = Together::of(agents.iter().map(|agent| agent.seen()));
    each(&agents, |agent| agent.check(svc, &together))?;

    let killed = parallel_map(&agents, |agent| agent.kill(svc).map_err(Arc::new));
    let killed: Vec<_> = agents.iter().copied().zip(killed).collect();
    let stops = Stops::new(svc, &together, patience);
    let done = parallel_map(&killed, |(agent, killed)| {
        killed.clone().and_then(|()| stops.stop(agent))
    });
    let fates: Result<Vec<BackgroundFate>, _> = done.iter().cloned().collect();
    let Ok([background, backgrounds @ ..]) = fates.as_deref() else {
        return Err(Error::NotStopped(NotStopped::of(
            agents.into_iter().zip(done),
        )));
    };
    let halted = others.into_iter().zip(backgrounds);
    Ok((
        Halted {
            of: own.0,
            background: background.clone(),
        },
        halted
            .map(|((of, _), background)| Halted {
                of,
                background: background.clone(),
            })
            .collect(),
    ))
}

/// `f` over every one of `items` at once, and the first failure if any.
pub(super) fn each<T: Sync, R: Send>(
    items: &[T],
    f: impl Fn(&T) -> Result<R> + Sync,
) -> Result<Vec<R>> {
    parallel_map(items, f).into_iter().collect()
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
            let agent = ToHalt {
                name: name.clone(),
                agent: Some(agent),
                running: Some(running.clone()),
                shown: shown.clone(),
            };
            Ok(halt(svc, ((), agent), patience)?.into_parts().1)
        }
        Shown::Unlooked => {
            svc.host.kill(running)?;
            let alone = Together::of([(Some(&agent), Presence::Live)]);
            match Background::of(svc, name, &alone)? {
                Some(background) => background.stop(&BackgroundFate::NoneFound, patience),
                None => Ok(BackgroundFate::NoneFound),
            }
        }
    }
}
