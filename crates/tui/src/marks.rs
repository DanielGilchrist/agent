//! Agents marked in [1], which `s`, `r`, `d` and `D` act on together while
//! any are marked, and what those bulk actions hold while they run.

use agent_core::contents::plural;
use agent_core::names::SessionName;
use agent_core::ops::{RemovalPlan, RestartApproval};
pub use agent_core::several::Several;

use crate::cause::Cause;
use crate::model::{Mention, Model, Proposal, StatusKind, Ticket};
use crate::typed::Message;
use crate::update::Untypeable;
use crate::worker::{Gone, SendError};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Mark {
    #[default]
    Unmarked,
    Marked,
}

impl Mark {
    pub fn toggled(self) -> Self {
        match self {
            Self::Unmarked => Self::Marked,
            Self::Marked => Self::Unmarked,
        }
    }
}

/// The marked agents, in the order the snapshot lists them.
pub type Marks = Several<SessionName>;

/// An agent a bulk action leaves alone, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    pub name: SessionName,
    pub why: Cause,
}

/// The message written for every marked agent. Each agent's own box and
/// its quotes and review comments are separate from it.
#[derive(Default)]
pub enum Broadcast {
    #[default]
    Idle,
    /// Kept across the box closing, and after a send some agents refused.
    Editing(Message),
    Sending(Sending),
}

impl Broadcast {
    pub fn holds_work(&self) -> bool {
        match self {
            Self::Idle => false,
            Self::Editing(text) => !text.is_blank(),
            Self::Sending(_) => true,
        }
    }

    pub fn awaits(&self, to: &SessionName, ticket: Ticket) -> bool {
        match self {
            Self::Sending(sending) => sending
                .waiting
                .iter()
                .any(|(name, t)| name == to && *t == ticket),
            Self::Idle | Self::Editing(_) => false,
        }
    }
}

/// A broadcast with the worker: whom it still waits on and what the others
/// came to.
pub struct Sending {
    pub text: Message,
    pub waiting: Vec<(SessionName, Ticket)>,
    pub sent: Vec<SessionName>,
    pub refused: Vec<(SessionName, Untypeable)>,
    pub failed: Vec<(SessionName, Cause)>,
}

impl Sending {
    /// Records `to`'s answer. An answer nothing waits on is ignored.
    pub fn answer(&mut self, to: &SessionName, ticket: Ticket, result: Result<(), SendError>) {
        let Some(at) = self
            .waiting
            .iter()
            .position(|(name, t)| name == to && *t == ticket)
        else {
            return;
        };
        let (name, _) = self.waiting.remove(at);
        match result {
            Ok(()) => self.sent.push(name),
            Err(SendError::Held(hold)) => self.refused.push((name, Untypeable::Held(hold))),
            Err(SendError::Failed(e)) => self.failed.push((name, e)),
        }
    }

    pub fn is_done(&self) -> bool {
        self.waiting.is_empty()
    }

    /// `sent 2 · x is asking (not sent)`, an error when any failed and a
    /// warning when any refused.
    pub fn summary(&self, m: &Model) -> (String, StatusKind) {
        let mut parts = Vec::new();
        if !self.sent.is_empty() {
            parts.push(format!("sent {}", self.sent.len()));
        }
        parts.extend(
            self.refused
                .iter()
                .map(|(name, why)| format!("{} (not sent)", why.says(&m.called(name)))),
        );
        parts.extend(
            self.failed
                .iter()
                .map(|(name, why)| format!("couldn't send to {}: {}", m.called(name), why.says(m))),
        );
        let kind = match (self.failed.is_empty(), self.refused.is_empty()) {
            (false, _) => StatusKind::Error,
            (true, false) => StatusKind::Warning,
            (true, true) => StatusKind::Info,
        };
        (parts.join(" · "), kind)
    }
}

/// The removals the action worker was given, until the last one answers. What
/// each agent is called is kept, since one that went is no longer listed.
#[derive(Default)]
pub struct Removals {
    waiting: Vec<(SessionName, Mention, Mark)>,
    removed: Vec<(SessionName, Mention, Gone)>,
    failed: Vec<(SessionName, Mention, Cause)>,
}

impl Removals {
    /// `had` is the mark it gets back if it isn't removed.
    pub fn add(&mut self, name: SessionName, called: Mention, had: Mark) {
        self.waiting.push((name, called, had));
    }

    /// Records how `name` went, and returns the mark to give back. An answer
    /// nothing waits on is ignored.
    pub fn answer(&mut self, name: &SessionName, result: Result<Gone, Cause>) -> Mark {
        let Some(at) = self.waiting.iter().position(|(n, ..)| n == name) else {
            return Mark::Unmarked;
        };
        let (name, called, had) = self.waiting.remove(at);
        match result {
            Ok(gone) => {
                self.removed.push((name, called, gone));
                Mark::Unmarked
            }
            Err(why) => {
                self.failed.push((name, called, why));
                had
            }
        }
    }

    /// Whether it was given any and all have answered.
    pub fn is_done(&self) -> bool {
        self.waiting.is_empty() && !(self.removed.is_empty() && self.failed.is_empty())
    }

    /// Those that haven't answered.
    pub fn names(&self) -> impl Iterator<Item = &SessionName> {
        self.waiting.iter().map(|(name, ..)| name)
    }

    /// What [`Removals::names`] are called.
    pub fn called(&self) -> impl Iterator<Item = &Mention> {
        self.waiting.iter().map(|(_, called, _)| called)
    }

    /// `2 not removed: a, b · a changed · b changed · removed c`, an error
    /// when any failed or left something behind.
    pub fn summary(&self, m: &Model) -> (String, StatusKind) {
        if let ([], [(_, _, why)]) = (self.removed.as_slice(), self.failed.as_slice()) {
            return (why.says(m), StatusKind::Error);
        }
        let listed = |names: Vec<String>| names.join(", ");
        let mut parts = Vec::new();
        if !self.failed.is_empty() {
            let names = self.failed.iter().map(|(_, called, _)| called.to_string());
            let names = listed(names.collect());
            parts.push(format!("{} not removed: {names}", self.failed.len()));
        }
        parts.extend(
            self.failed
                .iter()
                .map(|(name, called, why)| why.of_agent(m, name, called)),
        );
        let warnings = || {
            let each = self.removed.iter();
            each.flat_map(|(name, called, gone)| {
                gone.warnings.iter().map(move |w| (name, called, w))
            })
        };
        if !self.removed.is_empty() {
            let names = self
                .removed
                .iter()
                .map(|(_, called, gone)| match gone.branches {
                    Some(n) => format!("{called} and {}", plural(n, "branch", "branches")),
                    None => called.to_string(),
                });
            let staying = self.removed.iter().filter_map(|(_, called, gone)| {
                let stays = m.sentence(&gone.background.staying()?);
                Some(match self.removed.len() {
                    1 => format!(" · any {stays}"),
                    _ => format!(" · {called}: any {stays}"),
                })
            });
            let staying: String = staying.collect();
            let said = warnings().map(|(name, called, why)| match self.removed.len() {
                1 => why.says(m),
                _ => why.of_agent(m, name, called),
            });
            let but = listed(said.collect());
            let but = if but.is_empty() {
                but
            } else {
                format!(", but {but}")
            };
            let names = listed(names.collect());
            parts.push(format!("removed {names}{staying}{but}"));
        }
        let kind = if self.failed.is_empty() && warnings().next().is_none() {
            StatusKind::Info
        } else {
            StatusKind::Error
        };
        (parts.join(" · "), kind)
    }
}

/// The plans `r` or `D` asked for each marked agent, until the last
/// arrives and the confirmation replaces it.
pub enum Gathering {
    Restarts(Gather<RestartApproval>),
    Removals(Gather<RemovalPlan>),
}

impl Gathering {
    pub fn title(&self) -> String {
        match self {
            Self::Restarts(gather) => format!("Restart {} marked", gather.asked()),
            Self::Removals(gather) => format!("Remove {} marked", gather.asked()),
        }
    }

    pub fn checking(&self) -> &'static str {
        match self {
            Self::Restarts(_) => "checking what would be interrupted…",
            Self::Removals(_) => "checking what would be lost…",
        }
    }
}

pub struct Gather<T> {
    waiting: Vec<(Ticket, SessionName)>,
    pub planned: Vec<T>,
    pub skipped: Vec<Skipped>,
}

impl<T> Gather<T> {
    /// Waits on a plan for each of `asked`. Those in `skipped` aren't asked.
    pub fn new(asked: Vec<(Ticket, SessionName)>, skipped: Vec<Skipped>) -> Self {
        Self {
            waiting: asked,
            planned: Vec::new(),
            skipped,
        }
    }

    pub fn awaits(&self, ticket: Ticket) -> bool {
        self.waiting.iter().any(|(t, _)| *t == ticket)
    }

    fn asked(&self) -> usize {
        self.waiting.len() + self.planned.len() + self.skipped.len()
    }

    /// Records the plan `ticket` asked for, or why it couldn't be made. An
    /// answer nothing waits on is ignored.
    pub fn answer(&mut self, ticket: Ticket, result: Result<T, Cause>) {
        let Some(at) = self.waiting.iter().position(|(t, _)| *t == ticket) else {
            return;
        };
        let (_, name) = self.waiting.remove(at);
        match result {
            Ok(plan) => self.planned.push(plan),
            Err(why) => self.skipped.push(Skipped { name, why }),
        }
    }

    pub fn is_done(&self) -> bool {
        self.waiting.is_empty()
    }
}

/// What a bulk confirmation goes ahead with, and the marked agents it
/// leaves alone.
pub struct Bulk<T> {
    pub go: Several<T>,
    pub skipped: Vec<Skipped>,
}

impl Bulk<Proposal> {
    /// `y`, or `Y` when any of them would lose work.
    pub fn go_key(&self) -> char {
        if self.loses_work() { 'Y' } else { 'y' }
    }

    pub fn loses_work(&self) -> bool {
        self.go.iter().any(|p| matches!(p, Proposal::Hazardous(_)))
    }
}

/// `can't kill a: why · b: why`, for a bulk action nothing was left to do.
pub fn nothing_to_do(m: &Model, verb: &str, skipped: &[Skipped]) -> String {
    let reasons: Vec<String> = skipped
        .iter()
        .map(|s| format!("{}: {}", m.called(&s.name), s.why.first_line(m)))
        .collect();
    format!("can't {verb} {}", reasons.join(" · "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn several_is_never_empty_and_keeps_its_order() {
        assert!(Several::<u8>::of([]).is_none());
        let three = Several::of([3, 1, 2]).expect("three");
        assert_eq!(three.count().get(), 3);
        assert_eq!(three.iter().copied().collect::<Vec<_>>(), [3, 1, 2]);
        assert_eq!(three.into_vec(), [3, 1, 2]);
    }
}
