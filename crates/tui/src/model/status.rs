use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::time::{Instant, SystemTime};

use agent_core::activity::State;
use agent_core::brand::{Symbol, brand, symbol};
use agent_core::model::{
    Entry, EntryState, Removable, Revival, Running, Startable, Unremovable, Unstartable,
};
use agent_core::names::{BranchName, NameError, SessionName};
use agent_core::revision::BranchBase;

use super::{Focus, Model, Panel, Ticket, Windows};
use crate::in_flight::Underway;
use crate::track::Starting;

/// What a row says about an agent: its session and, while that's live,
/// what its harness reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentStatus {
    NoSession,
    Exited,
    /// Live, with nothing to report: waiting for a prompt, seen, or a
    /// harness without hooks.
    Idle,
    /// Launched through `agent` and nothing reported yet.
    Starting {
        since: SystemTime,
    },
    /// Handed to a worker and not answered yet.
    Busy(Underway),
    Working {
        doing: Doing,
        since: SystemTime,
        pulse: Pulse,
    },
    Asking {
        /// The oldest one open.
        question: String,
        /// How many others are open.
        more: usize,
        since: SystemTime,
    },
    Failed {
        failure: Failure,
        since: SystemTime,
    },
    /// Finished an activity the user hasn't looked at.
    Done {
        summary: Option<String>,
        since: SystemTime,
    },
    /// The user stopped the activity, and it is waiting for the next prompt.
    Interrupted {
        since: SystemTime,
    },
}

/// When an agent's git facts were asked for, how many events it had
/// reported then, and how many changes no hook reports had been suspected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inspection {
    pub events: Option<u64>,
    pub unreported: Unreported,
    pub at: Instant,
    pub stacking: Stacking,
}

/// What an agent's facts are asked for with. The bases facts were read
/// against can be others, so this is what tells whether to ask again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stacking {
    pub head: Option<BranchName>,
    /// Of each of its branches that is read against another than the default,
    /// since any may be checked out by the time git is read.
    pub bases: BTreeMap<BranchName, BranchBase>,
}

/// How many times an agent's checkout may have changed with no hook to say
/// so: the terminal came back from a program the TUI handed it to, or the
/// agent was selected, since a program outside the TUI may have changed it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Unreported(u64);

impl Unreported {
    pub fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

/// Why an activity failed, as far as the harness's reason says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    RateLimit,
    Overloaded,
    Billing,
    Other(String),
}

impl Failure {
    fn of(reason: &str) -> Self {
        let lower = reason.to_lowercase();
        if lower.contains("rate limit") {
            Self::RateLimit
        } else if lower.contains("overload") {
            Self::Overloaded
        } else if lower.contains("billing") {
            Self::Billing
        } else {
            Self::Other(reason.to_string())
        }
    }
}

/// What a tool acts on. A path keeps its end when cut, anything else its
/// start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Path(String),
    Text(String),
}

impl Target {
    fn of(target: &str) -> Self {
        if target.contains('/') && !target.contains(char::is_whitespace) {
            Self::Path(target.to_string())
        } else {
            Self::Text(target.to_string())
        }
    }
}

/// What a working agent is busy with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Doing {
    Thinking,
    Tool {
        name: String,
        target: Option<Target>,
    },
    /// Its activity ended and it waits on this many background subagents.
    Delegating(NonZeroUsize),
    /// Its activity ended and every subagent it waits on has gone quiet.
    Lost(NonZeroUsize),
    /// Its subagents finished and it's about to take their results.
    HandingBack,
}

/// Why an agent needs the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waiting {
    Asking,
    Failed,
    Done,
}

impl Waiting {
    pub fn glyph(self) -> &'static str {
        match self {
            Self::Asking => symbol(Symbol::Asking),
            Self::Failed => symbol(Symbol::Failed),
            Self::Done => symbol(Symbol::Done),
        }
    }
}

/// How many agents need the user, by kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Attention {
    pub asking: usize,
    pub failed: usize,
    pub done: usize,
}

impl Attention {
    /// The non-zero counts, most urgent first.
    pub fn parts(self) -> Vec<(Waiting, usize)> {
        [
            (Waiting::Asking, self.asking),
            (Waiting::Failed, self.failed),
            (Waiting::Done, self.done),
        ]
        .into_iter()
        .filter(|(_, n)| *n > 0)
        .collect()
    }

    /// The terminal title: counts first, so a narrow tab still shows them.
    pub fn title(self) -> String {
        let counts: Vec<String> = self
            .parts()
            .iter()
            .map(|(kind, n)| format!("{}{n}", kind.glyph()))
            .collect();
        match counts.as_slice() {
            [] => brand().title().into(),
            _ => format!("{} · {}", counts.join(" "), brand().title()),
        }
    }
}

/// Whether the terminal the TUI runs in has focus. Terminals that never
/// report it count as focused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalFocus {
    Focused,
    Unfocused,
}

/// Whether a working agent is still being heard from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pulse {
    Steady,
    /// Nothing heard for a while with no tool running: interrupted or stuck.
    Stale,
}

/// How urgently an agent needs the user, most urgent first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Urgency {
    Blocked,
    Unseen,
}

impl AgentStatus {
    /// Whether, and how urgently, it needs the user, and since when.
    pub fn urgency(&self) -> Option<(Urgency, SystemTime)> {
        match self {
            Self::Asking { since, .. } | Self::Failed { since, .. } => {
                Some((Urgency::Blocked, *since))
            }
            Self::Done { since, .. } => Some((Urgency::Unseen, *since)),
            Self::NoSession
            | Self::Exited
            | Self::Idle
            | Self::Starting { .. }
            | Self::Busy(_)
            | Self::Working { .. }
            | Self::Interrupted { .. } => None,
        }
    }
}

/// What this TUI can do with an entry, worked out in one place so the keys
/// and the hints agree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reach {
    /// The session this TUI runs in: nothing here can act on it.
    Own,
    /// A worker has it. Nothing acts on a session about to be stopped.
    Busy(Underway),
    Other {
        enter: Enter,
        kill: Option<Running>,
        remove: Result<Box<Removable>, Unremovable>,
        restart: Result<Box<Startable>, Unrestartable>,
    },
}

/// Why `r` has nothing to restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unrestartable {
    NoSession,
    Nowhere(Unstartable),
}

impl Reach {
    /// What ⏎ does, if it can act on the entry at all.
    pub fn enter(&self) -> Option<&Enter> {
        match self {
            Self::Other { enter, .. } => Some(enter),
            Self::Own | Self::Busy(_) => None,
        }
    }

    /// Whether `⏎` would attach to a live session.
    pub fn is_attach(&self) -> bool {
        matches!(
            self,
            Self::Other {
                enter: Enter::Attach,
                ..
            }
        )
    }
}

/// What ⏎ does to an entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Enter {
    Attach,
    /// Wait for the start already asked for.
    Await(Ticket),
    /// Start an exited agent again through `agent`, resuming its
    /// conversation.
    Restart(Startable),
    /// Let the session host replay a session we don't own the checkout of.
    Resurrect,
    Start(Startable),
    /// The session host can't take the agent's name.
    Refused(NameError),
}

impl Enter {
    /// What `⏎` says, or nothing when it can't do anything.
    pub fn verb(&self) -> Option<&'static str> {
        match self {
            Self::Attach | Self::Await(_) => Some("enter"),
            Self::Restart(_) | Self::Resurrect => Some("resurrect"),
            Self::Start(_) => Some("start"),
            Self::Refused(_) => None,
        }
    }
}

impl Model {
    pub fn status(&self, entry: &Entry) -> AgentStatus {
        if let Some(underway) = self.underway(entry.name()) {
            return AgentStatus::Busy(underway);
        }
        match entry.state() {
            EntryState::Idle(_) | EntryState::Unhostable(_) => return AgentStatus::NoSession,
            EntryState::Exited(_) => return AgentStatus::Exited,
            EntryState::Live => {}
        }
        let Some(activity) = self.activity(entry.name()) else {
            return AgentStatus::Idle;
        };
        let since = activity.since;
        if let Some(open) = activity.waiting() {
            return AgentStatus::Asking {
                question: open.oldest.text.to_string(),
                more: open.more,
                since: open.oldest.since,
            };
        }
        if let Some(boot) = activity.boot(self.clock.wall()) {
            return AgentStatus::Starting {
                since: boot.since(),
            };
        }
        match &activity.state {
            State::Idle | State::Exited => AgentStatus::Idle,
            State::Working { .. } | State::Delegating => {
                let pulse = if activity.stale(self.clock.wall()) {
                    Pulse::Stale
                } else {
                    Pulse::Steady
                };
                let doing = match (&activity.state, activity.current_tool()) {
                    (State::Delegating, _) => {
                        match (
                            NonZeroUsize::new(activity.running(self.clock.wall())),
                            NonZeroUsize::new(activity.lost(self.clock.wall())),
                        ) {
                            (Some(running), _) => Doing::Delegating(running),
                            (None, Some(lost)) => Doing::Lost(lost),
                            (None, None) => Doing::HandingBack,
                        }
                    }
                    (_, Some(tool)) => Doing::Tool {
                        name: tool.name.clone(),
                        target: tool.target.as_deref().map(Target::of),
                    },
                    (_, None) => Doing::Thinking,
                };
                AgentStatus::Working {
                    doing,
                    since,
                    pulse,
                }
            }
            State::Failed { reason } => AgentStatus::Failed {
                failure: Failure::of(reason),
                since,
            },
            State::Done { summary } => AgentStatus::Done {
                summary: summary.clone(),
                since,
            },
            State::Interrupted => AgentStatus::Interrupted { since },
        }
    }

    /// The agent whose row shows the `⇄ … · ⏎ move here` banner: selected in
    /// [1] with [0] paused on it.
    pub fn moves_here(&self) -> Option<(&SessionName, &Windows)> {
        let selected = self.selected_entry()?.name();
        let held =
            matches!(self.panel, Panel::Agents) && self.pane.held_elsewhere() == Some(selected);
        held.then(|| self.company(selected).windows().map(|w| (selected, w)))
            .flatten()
    }

    /// Agents that need the user, in the order `a` visits them: blocked ones
    /// (asking or failed) before unseen ones, longest waiting first.
    pub fn needs_you(&self) -> Vec<SessionName> {
        let Some(snapshot) = self.snapshot() else {
            return Vec::new();
        };
        let mut waiting: Vec<_> = snapshot
            .entries()
            .filter(|(_, e)| self.own_session.as_ref() != Some(e.name()))
            .filter_map(|(_, e)| {
                self.status(e)
                    .urgency()
                    .map(|(urgency, since)| (urgency, since, e.name().clone()))
            })
            .collect();
        waiting.sort();
        waiting.into_iter().map(|(_, _, name)| name).collect()
    }

    /// The agents `a` would visit, by kind: needing the user, and not the
    /// one being typed into.
    pub fn attention(&self) -> Attention {
        let typing_into = match self.focus() {
            Focus::Agent(c) => Some(&c.name),
            Focus::Overlay(_) | Focus::Nav(_) => None,
        };
        let Some(snapshot) = self.snapshot() else {
            return Attention::default();
        };
        self.needs_you()
            .iter()
            .filter(|name| Some(*name) != typing_into)
            .fold(Attention::default(), |mut counts, name| {
                match snapshot.entry(name).map(|(_, e)| self.status(e)) {
                    Some(AgentStatus::Asking { .. }) => counts.asking += 1,
                    Some(AgentStatus::Failed { .. }) => counts.failed += 1,
                    Some(AgentStatus::Done { .. }) => counts.done += 1,
                    _ => {}
                }
                counts
            })
    }

    pub fn reach(&self, entry: &Entry) -> Reach {
        if self.own_session.as_ref() == Some(entry.name()) {
            return Reach::Own;
        }
        if let Some(underway) = self.underway(entry.name()) {
            return Reach::Busy(underway);
        }
        let starting = self.tracked(entry.name()).and_then(|t| t.starting.as_ref());
        let connected = self
            .pane
            .connection()
            .is_some_and(|c| &c.name == entry.name());
        let enter = match (entry.state(), starting) {
            (EntryState::Live, _)
            | (_, Some(Starting::Created(_) | Starting::Moved { .. } | Starting::Ran)) => {
                Enter::Attach
            }
            _ if connected => Enter::Attach,
            (_, Some(Starting::Asked(ticket))) => Enter::Await(*ticket),
            (EntryState::Exited(Revival::Restart(at)), None) => Enter::Restart(at),
            (EntryState::Exited(Revival::Resurrect), None) => Enter::Resurrect,
            (EntryState::Idle(at), None) => Enter::Start(at),
            (EntryState::Unhostable(why), None) => Enter::Refused(why),
        };
        Reach::Other {
            enter,
            kill: entry.running(self.own_session.as_ref()),
            remove: entry.removable().map(Box::new),
            restart: match (entry.presence(), entry.startable()) {
                (None, _) => Err(Unrestartable::NoSession),
                (Some(_), Err(why)) => Err(Unrestartable::Nowhere(why)),
                (Some(_), Ok(at)) => Ok(Box::new(at)),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_and_tool_targets_are_read_once() {
        assert_eq!(Failure::of("Rate limit"), Failure::RateLimit);
        assert_eq!(Failure::of("server overloaded"), Failure::Overloaded);
        assert_eq!(Failure::of("billing error"), Failure::Billing);
        assert_eq!(Failure::of("boom"), Failure::Other("boom".into()));
        assert_eq!(Target::of("src/a.rs"), Target::Path("src/a.rs".into()));
        assert_eq!(Target::of("ls src/"), Target::Text("ls src/".into()));
        assert_eq!(Target::of("cargo"), Target::Text("cargo".into()));
    }
}
