use std::time::Duration;

use super::Error;
use crate::names::SessionName;
use crate::process::LaunchSpec;
use crate::sentence::Sentence;
use crate::sessions::{Began, Reason, Word};

/// How long a session's program has to hand over to the harness. Working out
/// how to resume can mean stopping a background session first, which takes
/// seconds.
const HANDOVER_WITHIN: Duration = Duration::from_secs(30);

/// What becomes of the prompt the user wrote for the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    None,
    /// Typed into the running agent.
    Injected,
    /// Passed to the harness by this launch, or by the next if it fails.
    AtLaunch,
}

/// A live session, and what to run in a terminal to reach it.
#[derive(Debug)]
pub struct Launch {
    pub session: SessionName,
    pub spec: LaunchSpec,
    pub delivery: Delivery,
    pub word: Word,
}

/// How far an agent whose session is live got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use = "a live session doesn't mean its agent runs"]
pub enum Reached {
    Running,
    /// Its harness hasn't run yet, and may still.
    Late,
}

/// An agent's session couldn't be made, or its program ended without handing
/// over to the harness.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("{}", self.told())]
pub struct StartFailed {
    name: SessionName,
    why: Reason,
    delivery: Delivery,
}

impl StartFailed {
    /// `why` it failed with its task already on its record.
    pub(super) fn keeping_its_task(name: SessionName, why: &Error) -> Self {
        Self {
            name,
            why: Reason::said(&why.to_string()),
            delivery: Delivery::AtLaunch,
        }
    }

    pub fn told(&self) -> Sentence {
        let kept = match self.delivery {
            Delivery::AtLaunch => ". Its prompt is sent when it starts",
            Delivery::Injected | Delivery::None => "",
        };
        Sentence::opening(&self.name, format!(" didn't start: {}{kept}", self.why))
    }
}

impl Launch {
    /// Blocks until a session that was just started says how it got on. One
    /// there is no word of is taken to run.
    pub fn wait(self) -> Result<Reached, StartFailed> {
        let handover = match self.word {
            Word::Never => return Ok(Reached::Running),
            Word::Awaited(handover) => handover,
        };
        match handover.wait(HANDOVER_WITHIN) {
            Began::HandedOver => Ok(Reached::Running),
            Began::Unknown => Ok(Reached::Late),
            Began::Failed(why) => Err(StartFailed {
                name: self.session,
                why,
                delivery: self.delivery,
            }),
        }
    }
}
