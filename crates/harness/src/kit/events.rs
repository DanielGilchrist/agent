use agent_core::activity::{AgentId, CommandListing, Common, MainEvent, Reported, SubagentEvent};
use serde::Deserialize;

use crate::kit::text::{LONG, SNIPPET, clip};

/// An id or name a harness gave a tool call or a subagent. An empty one
/// would match every other empty one, so a payload carrying one is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NonEmpty(String);

impl NonEmpty {
    pub(crate) fn parse(raw: String) -> Option<Self> {
        (!raw.is_empty()).then_some(Self(raw))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<NonEmpty> for String {
    fn from(text: NonEmpty) -> Self {
        text.0
    }
}

impl<'de> Deserialize<'de> for NonEmpty {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::parse(String::deserialize(deserializer)?)
            .ok_or_else(|| serde::de::Error::custom("empty id"))
    }
}

/// `event` as told by the agent itself, or by its subagent when there is one.
pub(crate) fn reported(subagent: Option<AgentId>, event: Common) -> Reported {
    match subagent {
        Some(id) => Reported::subagent(id, event),
        None => Reported::main(event),
    }
}

/// The end of the agent's turn as `event`, or of its subagent when there is one.
pub(crate) fn stopped(subagent: Option<AgentId>, event: MainEvent) -> Reported {
    match subagent {
        Some(id) => Reported::subagent(id, SubagentEvent::Stopped),
        None => Reported::main(event),
    }
}

/// A turn that ended with `said`, from a harness that lists no commands.
pub(crate) fn finished(said: Option<&str>) -> MainEvent {
    MainEvent::Finished {
        summary: said
            .map(str::trim)
            .filter(|said| !said.is_empty())
            .map(|said| clip(said, LONG)),
        running: Vec::new(),
        commands: CommandListing::Unknown,
    }
}

/// What a harness said went wrong, which can be nothing.
pub(crate) fn failure(said: &str) -> String {
    if said.trim().is_empty() {
        "error".into()
    } else {
        clip(said, LONG)
    }
}

pub(crate) fn permission_question(
    action: &str,
    resources: &[String],
    message: Option<&str>,
) -> String {
    if let Some(msg) = message.map(str::trim).filter(|s| !s.is_empty()) {
        return clip(msg, SNIPPET);
    }
    match resources {
        [first] => clip(&format!("{action} {first}"), SNIPPET),
        [first, rest @ ..] => clip(&format!("{action} {first} (+{} more)", rest.len()), SNIPPET),
        [] if !action.is_empty() => clip(action, SNIPPET),
        [] => "permission requested".into(),
    }
}
