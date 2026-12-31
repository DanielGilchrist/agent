//! The agents handed over to be restarted, removed or moved, until each is
//! answered.

use agent_core::names::SessionName;

use crate::cause::Cause;
use crate::marks::{Mark, Removals};
use crate::model::{Batch, Finish, Mention, Model, Ticket};
use crate::moving::{Moves, Moving};
use crate::worker::Gone;

/// What is being done to an agent that nothing else may be done to until it
/// is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Underway {
    Restarting,
    Removing,
    Moving,
}

impl Underway {
    pub fn says(self) -> &'static str {
        match self {
            Self::Restarting => "restarting",
            Self::Removing => "removing",
            Self::Moving => "moving",
        }
    }

    /// What the agent is said to be when something else is refused.
    pub fn refuses(self) -> &'static str {
        match self {
            Self::Removing => "being removed",
            Self::Restarting | Self::Moving => self.says(),
        }
    }

    /// What `r` says, which would start a restart over.
    pub fn refuses_restart(self) -> &'static str {
        match self {
            Self::Restarting => "already restarting",
            Self::Removing | Self::Moving => self.refuses(),
        }
    }
}

/// An agent has one thing underway at most, so each of these is refused with
/// what already is.
#[derive(Default)]
pub struct InFlight {
    restarts: Batch,
    removals: Removals,
    moves: Moves,
}

impl InFlight {
    pub fn underway(&self, name: &SessionName) -> Option<Underway> {
        if self.restarts.names().contains(name) {
            Some(Underway::Restarting)
        } else if self.removals.names().any(|removing| removing == name) {
            Some(Underway::Removing)
        } else if self.moves.names().any(|moving| moving == name) {
            Some(Underway::Moving)
        } else {
            None
        }
    }

    pub fn names(&self) -> impl Iterator<Item = &SessionName> {
        let restarts = self.restarts.names().iter();
        restarts
            .chain(self.removals.names())
            .chain(self.moves.names())
    }

    /// The one that goes by `name`, ignoring case.
    pub fn namesake(&self, name: &str) -> Option<&SessionName> {
        self.names()
            .find(|busy| busy.as_str().eq_ignore_ascii_case(name))
    }

    fn free(&self, name: &SessionName) -> Result<(), Underway> {
        self.underway(name).map_or(Ok(()), Err)
    }

    pub fn restart(&mut self, name: SessionName) -> Result<(), Underway> {
        self.free(&name)?;
        self.restarts.add(name);
        Ok(())
    }

    /// `had` is the mark it gets back if it isn't removed.
    pub fn remove(
        &mut self,
        name: SessionName,
        called: Mention,
        had: Mark,
    ) -> Result<(), Underway> {
        self.free(&name)?;
        self.removals.add(name, called, had);
        Ok(())
    }

    /// Refused with the name that is busy, which can be the one it would get.
    pub fn start_move(&mut self, moving: Moving) -> Result<(), (SessionName, Underway)> {
        for name in [&moving.from, &moving.to] {
            self.free(name)
                .map_err(|underway| (name.clone(), underway))?;
        }
        self.moves.add(moving);
        Ok(())
    }

    /// The restarts, once this answers the last of them.
    pub fn restarted(&mut self, name: &SessionName, finish: Finish) -> Option<Batch> {
        self.restarts.answer(name, finish);
        self.restarts
            .is_done()
            .then(|| std::mem::take(&mut self.restarts))
    }

    /// The mark to give back, and the removals once this answers the last of
    /// them.
    pub fn removed(
        &mut self,
        name: &SessionName,
        result: Result<Gone, Cause>,
    ) -> (Mark, Option<Removals>) {
        let mark = self.removals.answer(name, result);
        let done = self.removals.is_done();
        (mark, done.then(|| std::mem::take(&mut self.removals)))
    }

    pub fn moved(&mut self, ticket: Ticket) -> Option<Moving> {
        self.moves.answer(ticket)
    }

    pub fn moves(&self) -> &Moves {
        &self.moves
    }

    /// Restarts that haven't begun, which quitting drops.
    pub fn queued_restarts(&self) -> usize {
        self.restarts.queued()
    }

    /// How the restarts are going, while any is.
    pub fn progress(&self, m: &Model) -> Option<String> {
        self.restarts.progress(m)
    }

    /// What to say while quitting waits for what is in flight.
    pub fn finishing(&self, m: &Model) -> Option<String> {
        let Self {
            restarts,
            removals,
            moves,
        } = self;
        let moving: Vec<_> = moves.all().iter().map(|moving| &moving.called).collect();
        let removing: Vec<_> = removals.called().collect();
        let said = [
            restarts.finishing(m),
            finishing_all("removal", &removing),
            finishing_all("move", &moving),
        ];
        let said: Vec<String> = said.into_iter().flatten().collect();
        (!said.is_empty()).then(|| said.join(" · "))
    }
}

fn finishing_all(what: &str, called: &[&Mention]) -> Option<String> {
    match called {
        [] => None,
        [only] => Some(format!("finishing {what} of {}", only.ongoing())),
        [_, _, ..] => Some(format!("finishing {} {what}s…", called.len())),
    }
}
