use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::activity::{InConversation, TranscriptRef};
use crate::command;
use crate::contents::FileNumber;
use crate::conversation::OwnConversation;
use crate::names::{HarnessId, Prompt};
use crate::paths::RepoRoot;
use crate::predecessor::Inheritance;

/// A prompt waiting for the agent's next launch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "StoredPrompt", into = "StoredPrompt")]
pub struct PendingPrompt {
    says: Says,
    pub since: SystemTime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Says {
    Prompt {
        prompt: Prompt,
        /// Set on the first one in a directory made for the agent, and on one
        /// that another joins.
        opening: Option<Opening>,
    },
    HandedOver(HandedOver),
}

/// Another harness's conversation, which the agent's hasn't seen. Another
/// prompt joins what was `typed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct HandedOver {
    handover: Prompt,
    /// What the user typed that no harness has seen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    typed: Option<Prompt>,
}

/// A [`PendingPrompt`] as it is stored. An older binary ignores `handed_over`
/// and takes the prompt for one that was moved, which another joins too.
#[derive(Serialize, Deserialize)]
struct StoredPrompt {
    prompt: Prompt,
    #[serde(alias = "queued")]
    since: SystemTime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    opening: Option<Opening>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    handed_over: Option<HandedOver>,
}

impl From<StoredPrompt> for PendingPrompt {
    fn from(stored: StoredPrompt) -> Self {
        Self {
            says: match stored.handed_over {
                Some(handed) => Says::HandedOver(handed),
                None => Says::Prompt {
                    prompt: stored.prompt,
                    opening: stored.opening,
                },
            },
            since: stored.since,
        }
    }
}

impl From<PendingPrompt> for StoredPrompt {
    fn from(pending: PendingPrompt) -> Self {
        let prompt = pending.prompt();
        let (opening, handed_over) = match pending.says {
            Says::Prompt { opening, .. } => (opening, None),
            Says::HandedOver(handed) => (Some(Opening::Moved), Some(handed)),
        };
        Self {
            prompt,
            since: pending.since,
            opening,
            handed_over,
        }
    }
}

/// What the first prompt in a directory made for the agent says, or one that
/// was carried there or to another harness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Opening {
    /// Only how to begin there, which the user didn't write.
    Intro,
    /// The user's task, behind the intro.
    Task,
    /// What the agent this continues was asked and left, behind the intro and
    /// the user's words or what stands in for them. It is already in the prompt,
    /// and kept for one that replaces it. An older binary can't read the record.
    Continuing(Inheritance),
    /// All an agent was asked before it was moved or got another harness, which
    /// its conversation hasn't seen. Another prompt joins it. An older binary
    /// can't read the record.
    Moved,
}

/// How an agent is told to begin in the directory made for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Intro {
    Worktree,
    OwnFolder,
}

impl Intro {
    const ALL: [Self; 2] = [Self::Worktree, Self::OwnFolder];
    /// Goes before the user's words. It and [`Inheritance::LABEL`] start with
    /// `Task`, which is how [`UsersWords`] finds either.
    const LABEL: &str = "Task:";

    /// Never changes, since stored prompts are told by it.
    fn opening(self) -> &'static str {
        match self {
            Self::Worktree => "This worktree is detached at the repo's default branch.",
            Self::OwnFolder => "You are in a folder of your own, with no repo.",
        }
    }

    fn sent(self) -> String {
        let opening = self.opening();
        match self {
            Self::Worktree => format!(
                "{opening} Once you understand the task, create a branch with \
                 `git checkout -b <kebab-case-name>` named for it before making any changes."
            ),
            Self::OwnFolder => format!(
                "{opening} Keep what you make in it. Read the user's repos where they are, and don't \
                 change them unless asked to. When the user wants this to be a repo, run \
                 `{me} move <path>`, which ends this session and carries you on there. When they \
                 want it carried on in a repo they have, write a summary to a file, with the path \
                 of anything it needs from here, and run \
                 `{me} attach <new-name> --seed <file> --repo <path>`, which starts another agent \
                 there.",
                me = command::name()
            ),
        }
    }

    fn before(self, task: Option<&Prompt>, inheritance: Option<&Inheritance>) -> Prompt {
        let valid = |text: &str| text.parse::<Prompt>().expect("a valid prompt");
        let intro = valid(&self.sent());
        match (task, inheritance) {
            (_, Some(inheritance)) => intro
                .then(&valid(Inheritance::LABEL))
                .then(&inheritance.after(task)),
            (Some(task), None) => intro.then(&valid(Self::LABEL)).then(task),
            (None, None) => intro,
        }
    }
}

/// What the user wrote of a prompt an agent was sent, without the intro it was
/// put behind and what it was told of the agent it continues. An intro sent
/// with no task is kept, and so is what stood in for words to continue with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsersWords(String);

impl From<&str> for UsersWords {
    fn from(sent: &str) -> Self {
        let task = Intro::ALL.iter().find_map(|intro| {
            let rest = sent.strip_prefix(intro.opening())?;
            let (_, labelled) = rest.split_once("\n\nTask")?;
            Some(match labelled.split_once(':')? {
                ("", task) => task,
                (_, continued) => Inheritance::words(continued),
            })
        });
        Self(task.unwrap_or(sent).trim().to_owned())
    }
}

impl UsersWords {
    #[must_use]
    pub fn cut_to(self, chars: usize) -> Self {
        Self(self.0.chars().take(chars).collect())
    }
}

impl From<UsersWords> for String {
    fn from(words: UsersWords) -> Self {
        words.0
    }
}

impl PendingPrompt {
    fn now(prompt: Prompt) -> Self {
        Self::opened(prompt, None)
    }

    fn opened(prompt: Prompt, opening: Option<Opening>) -> Self {
        Self {
            says: Says::Prompt { prompt, opening },
            since: SystemTime::now(),
        }
    }

    fn opening(intro: Intro, task: Option<&Prompt>, inheritance: Option<Inheritance>) -> Self {
        let prompt = intro.before(task, inheritance.as_ref());
        let opening = match (task, inheritance) {
            (_, Some(inheritance)) => Opening::Continuing(inheritance),
            (Some(_), None) => Opening::Task,
            (None, None) => Opening::Intro,
        };
        Self::opened(prompt, Some(opening))
    }

    /// Words no harness has seen, which another prompt joins.
    fn unseen(words: Prompt) -> Self {
        Self::opened(words, Some(Opening::Moved))
    }

    fn handed_over(handover: Prompt, typed: Option<Prompt>) -> Self {
        Self {
            says: Says::HandedOver(HandedOver { handover, typed }),
            since: SystemTime::now(),
        }
    }

    /// All of it, as the harness is told.
    pub fn prompt(&self) -> Prompt {
        match &self.says {
            Says::Prompt { prompt, .. } => prompt.clone(),
            Says::HandedOver(HandedOver { handover, typed }) => match typed {
                Some(typed) => handover.clone().then(typed),
                None => handover.clone(),
            },
        }
    }

    fn handover(&self) -> Option<&Prompt> {
        match &self.says {
            Says::Prompt { .. } => None,
            Says::HandedOver(handed) => Some(&handed.handover),
        }
    }

    /// What goes to another harness whatever is handed over to that, as words
    /// another prompt joins.
    fn carried(self) -> Option<Self> {
        match self.says {
            Says::Prompt { prompt, opening } => {
                Some(Self::opened(prompt, opening.or(Some(Opening::Moved))))
            }
            Says::HandedOver(handed) => handed.typed.map(Self::unseen),
        }
    }

    /// As it goes to the repo its agent is moved to.
    fn moved(&self) -> Self {
        let says = match &self.says {
            Says::Prompt {
                prompt,
                opening: Some(_),
            } => {
                let words = String::from(UsersWords::from(prompt.as_str()));
                Says::Prompt {
                    prompt: words.parse().unwrap_or_else(|_| prompt.clone()),
                    opening: Some(Opening::Moved),
                }
            }
            says @ (Says::Prompt { opening: None, .. } | Says::HandedOver(_)) => says.clone(),
        };
        Self {
            says,
            since: self.since,
        }
    }

    /// Whether it says more than how to begin.
    pub fn has_a_task(&self) -> bool {
        match &self.says {
            Says::Prompt { opening, .. } => *opening != Some(Opening::Intro),
            Says::HandedOver(_) => true,
        }
    }
}

/// The conversation the last launch of an agent opened.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Launches {
    Never,
    /// The record is from a binary that didn't say.
    #[default]
    Unrecorded,
    Into(TranscriptRef),
    /// It was never launched under its name, and goes on in the conversation
    /// of the agent it was moved from, or in the one it goes back to after a
    /// switch. What was reported under its name before is another agent's or
    /// harness's. An older binary can't read the record.
    Continuing {
        current: InConversation,
        earlier: BTreeMap<TranscriptRef, SystemTime>,
    },
    /// Switched to another harness: drop the previous harness's activity on
    /// launch and ask the new harness to resume its newest unclaimed
    /// conversation in this directory.
    ResumeLatest,
}

/// What an agent left by a switch to a harness it isn't known to have done
/// anything with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum CameFrom {
    /// It was in no conversation that is known to be its own.
    Unknown,
    Conversation {
        harness: HarnessId,
        current: InConversation,
        earlier: BTreeMap<TranscriptRef, SystemTime>,
    },
}

impl CameFrom {
    fn leaving(harness: HarnessId, own: &OwnConversation) -> Self {
        match own {
            OwnConversation::Last { current, earlier } => Self::Conversation {
                harness,
                current: current.clone(),
                earlier: earlier.clone(),
            },
            OwnConversation::NotYet | OwnConversation::Unrecorded { .. } => Self::Unknown,
        }
    }
}

/// The move of an agent's folder to a new repo, stored before anything is
/// done. It says nothing of how far that got: the disk does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Moving {
    to: RepoRoot,
    folder: FileNumber,
    since: SystemTime,
}

impl Moving {
    pub(crate) fn now(to: RepoRoot, folder: FileNumber) -> Self {
        Self {
            to,
            folder,
            since: SystemTime::now(),
        }
    }

    #[cfg(test)]
    pub(crate) fn but_to(&self, to: RepoRoot) -> Self {
        Self { to, ..self.clone() }
    }

    pub(crate) fn to(&self) -> &RepoRoot {
        &self.to
    }

    /// Whether the folder is there under its new name. Until it is, nothing
    /// was moved. Something can have made another where it was since.
    pub(crate) fn has_landed(&self) -> bool {
        FileNumber::of(self.to.path()) == Some(self.folder)
    }

    /// Whether a main checkout listed at the destination is only what this
    /// move listed or made.
    pub(crate) fn accounts_for_its_repo(&self) -> bool {
        let found = self.to.path().symlink_metadata();
        found.is_err_and(|e| e.kind() == io::ErrorKind::NotFound) || self.has_landed()
    }
}

/// Which side of a move a record is on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Side {
    Leaving(Moving),
    /// Made by the move for the agent in the new repo.
    Arrived(Moving),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRecord {
    harness: HarnessId,
    /// Sent on launches until the agent shows activity after it was recorded.
    #[serde(default)]
    pending: Option<PendingPrompt>,
    /// An older binary ignores it.
    #[serde(default)]
    launches: Launches,
    /// All that was typed to start an agent with no repo. An older binary
    /// ignores it and drops it when it rewrites the record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    task: Option<Prompt>,
    /// An older binary drops it as it does `task`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    moved: Option<Side>,
    /// Where the agent works. `None` in a record from an older binary, or one
    /// it rewrote, and for a path that isn't UTF-8.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    home: Option<PathBuf>,
    /// Optional model override passed to the harness on launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<crate::names::ModelName>,
    /// Set by a switch, until the agent has seen what waited or done anything
    /// else with its new harness. An older binary drops it as it does `task`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    came_from: Option<CameFrom>,
}

impl AgentRecord {
    pub fn new(harness: HarnessId, prompt: Option<Prompt>) -> Self {
        Self {
            harness,
            pending: prompt.map(PendingPrompt::now),
            launches: Launches::Never,
            task: None,
            moved: None,
            home: None,
            model: None,
            came_from: None,
        }
    }

    pub(crate) fn at_home(self, home: &Path) -> Self {
        Self {
            home: home.to_str().map(PathBuf::from),
            ..self
        }
    }

    /// An earlier build says it of an agent it moved only by the move.
    pub(crate) fn home(&self) -> Option<&Path> {
        let moved_to = || match &self.moved {
            Some(Side::Arrived(by)) => Some(by.to.path()),
            Some(Side::Leaving(_)) | None => None,
        };
        self.home.as_deref().or_else(moved_to)
    }

    /// The move its folder is on, or was when that was cut short.
    pub(crate) fn leaving(&self) -> Option<&Moving> {
        match &self.moved {
            Some(Side::Leaving(moving)) => Some(moving),
            Some(Side::Arrived(_)) | None => None,
        }
    }

    pub(crate) fn has_arrived_by(&self, moving: &Moving) -> bool {
        matches!(&self.moved, Some(Side::Arrived(by)) if by == moving)
    }

    pub(crate) fn set_out(self, moving: Moving) -> Self {
        Self {
            moved: Some(Side::Leaving(moving)),
            ..self
        }
    }

    pub(crate) fn staying(self) -> Self {
        Self {
            moved: None,
            ..self
        }
    }

    /// The record the agent of this one gets in the repo that `by` moved its
    /// folder to. An agent whose conversation isn't known gets its whole task
    /// again.
    pub(crate) fn arriving(&self, by: &Moving, own: &OwnConversation) -> Self {
        let waiting = self.pending.as_ref().map(PendingPrompt::moved);
        let (launches, pending) = match own {
            OwnConversation::Last { current, earlier } => {
                let launches = Launches::Continuing {
                    current: current.clone(),
                    earlier: earlier.clone(),
                };
                (launches, waiting)
            }
            OwnConversation::NotYet | OwnConversation::Unrecorded { .. } => {
                let pending = self.with_its_task(waiting).map(|pending| PendingPrompt {
                    since: by.since,
                    ..pending
                });
                (Launches::Never, pending)
            }
        };
        Self {
            harness: self.harness.clone(),
            pending,
            launches,
            task: None,
            moved: Some(Side::Arrived(by.clone())),
            home: None,
            model: None,
            came_from: self.came_from.clone(),
        }
        .at_home(by.to.path())
    }

    /// `waiting` behind the whole task. One that a conversation the agent can go
    /// back to has is only handed over, so it isn't sent there again.
    fn with_its_task(&self, waiting: Option<PendingPrompt>) -> Option<PendingPrompt> {
        let handover = waiting.as_ref().and_then(PendingPrompt::handover).cloned();
        let typed = waiting.and_then(PendingPrompt::carried).map(|p| p.prompt());
        let task = self
            .task
            .clone()
            .filter(|task| Some(task) != typed.as_ref());
        let after = |first: Option<Prompt>, then: Option<Prompt>| match (first, then) {
            (Some(first), Some(then)) => Some(first.then(&then)),
            (first, then) => first.or(then),
        };
        if handover.is_none() && self.way_back().is_none() {
            return after(task, typed).map(PendingPrompt::unseen);
        }
        match after(task, handover) {
            Some(handover) => Some(PendingPrompt::handed_over(handover, typed)),
            None => typed.map(PendingPrompt::unseen),
        }
    }

    /// The record of an agent with no repo that was started to do `task`.
    pub fn with_no_repo(harness: HarnessId, task: Prompt) -> Self {
        Self {
            pending: Some(PendingPrompt::opening(Intro::OwnFolder, Some(&task), None)),
            task: Some(task),
            ..Self::new(harness, None)
        }
    }

    /// The record of an agent whose worktree was just made, to go on from the
    /// one of `inheritance`.
    pub(crate) fn in_new_worktree(harness: HarnessId, inheritance: Option<Inheritance>) -> Self {
        Self {
            pending: Some(PendingPrompt::opening(Intro::Worktree, None, inheritance)),
            ..Self::new(harness, None)
        }
    }

    /// This agent's record for another launch. A new prompt replaces the
    /// pending one, with the intro and inheritance that one has while it is still
    /// pending, and joins one that was moved, switched or handed over. Without
    /// one the pending prompt stays.
    #[must_use]
    pub fn relaunched(self, prompt: Option<Prompt>) -> Self {
        let Some(prompt) = prompt else {
            return self;
        };
        let pending = match self.pending.as_ref().map(|pending| pending.says.clone()) {
            Some(Says::HandedOver(HandedOver { handover, typed })) => {
                let typed = match typed {
                    Some(typed) => typed.then(&prompt),
                    None => prompt,
                };
                PendingPrompt::handed_over(handover, Some(typed))
            }
            Some(Says::Prompt {
                prompt: waiting,
                opening: Some(opening),
            }) => match opening {
                Opening::Intro | Opening::Task => {
                    PendingPrompt::opening(self.intro(), Some(&prompt), None)
                }
                Opening::Continuing(inheritance) => {
                    PendingPrompt::opening(self.intro(), Some(&prompt), Some(inheritance))
                }
                Opening::Moved => PendingPrompt::unseen(waiting.then(&prompt)),
            },
            Some(Says::Prompt { opening: None, .. }) | None => PendingPrompt::now(prompt),
        };
        Self {
            pending: Some(pending),
            ..self
        }
    }

    fn intro(&self) -> Intro {
        match self.task {
            Some(_) => Intro::OwnFolder,
            None => Intro::Worktree,
        }
    }

    /// Switch to this harness and resume its newest unclaimed conversation in
    /// the directory on first launch, dropping the previous harness's activity.
    pub(crate) fn resume_latest(mut self) -> Self {
        self.launches = Launches::ResumeLatest;
        self
    }

    /// The record of this agent with another harness, which is told what is
    /// `handed` over, then what the user typed that still waits here. Only with
    /// nothing to tell it does it go on in one that it finds. `own` is the
    /// conversation it leaves, unless it has done nothing in that.
    pub(crate) fn switched(
        self,
        harness: HarnessId,
        handed: Option<Prompt>,
        own: &OwnConversation,
    ) -> Self {
        let carried = self.pending.and_then(PendingPrompt::carried);
        let pending = match handed {
            Some(handed) => {
                let typed = carried.map(|carried| carried.prompt());
                Some(PendingPrompt::handed_over(handed, typed))
            }
            None => carried,
        };
        let came_from = self
            .came_from
            .unwrap_or_else(|| CameFrom::leaving(self.harness, own));
        let switched = Self {
            pending,
            task: self.task,
            came_from: Some(came_from),
            ..Self::new(harness, None).resume_latest()
        };
        Self {
            launches: switched.launches().clone(),
            ..switched
        }
    }

    /// The record of this agent back with `harness`, in the conversation it left
    /// by a switch, with only what the user typed since.
    pub(crate) fn switched_back(&self, harness: &HarnessId) -> Option<Self> {
        let (left, own) = self.way_back()?;
        let launches = match own {
            OwnConversation::Last { current, earlier } if left == harness => {
                Launches::Continuing { current, earlier }
            }
            OwnConversation::Last { .. }
            | OwnConversation::NotYet
            | OwnConversation::Unrecorded { .. } => return None,
        };
        Some(Self {
            pending: self.pending.clone().and_then(PendingPrompt::carried),
            launches,
            task: self.task.clone(),
            ..Self::new(harness.clone(), None)
        })
    }

    /// The conversation it left by a switch, and the harness it had that with,
    /// while it isn't known to have done anything since.
    pub(crate) fn way_back(&self) -> Option<(&HarnessId, OwnConversation)> {
        match self.came_from.as_ref()? {
            CameFrom::Unknown => None,
            CameFrom::Conversation {
                harness,
                current,
                earlier,
            } => {
                let own = OwnConversation::Last {
                    current: current.clone(),
                    earlier: earlier.clone(),
                };
                Some((harness, own))
            }
        }
    }

    /// Whether what waits, if anything does, was there before its harness was
    /// first launched for this agent.
    pub(crate) fn is_new_to_its_harness(&self) -> bool {
        self.came_from.is_some()
    }

    pub(crate) fn handover(&self) -> Option<&Prompt> {
        self.pending.as_ref()?.handover()
    }

    pub fn model(&self) -> Option<&crate::names::ModelName> {
        self.model.as_ref()
    }

    pub(crate) fn with_model(mut self, model: Option<crate::names::ModelName>) -> Self {
        self.model = model;
        self
    }

    /// Launched by a binary that didn't record the conversation.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn launched_unrecorded(mut self) -> Self {
        self.launches = Launches::Unrecorded;
        self
    }

    /// Only for a [`crate::ports::Launching`], which opens the conversation.
    pub(crate) fn launch_into(&mut self, at: TranscriptRef) {
        self.launches = Launches::Into(at);
    }

    /// Launched into the conversation at `at`.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn launched_into(mut self, at: TranscriptRef) -> Self {
        self.launch_into(at);
        self
    }

    /// What waits is never sent into a conversation that was only found, so an
    /// agent that would resume one starts a new one while a prompt waits.
    pub fn launches(&self) -> &Launches {
        match (&self.launches, &self.pending) {
            (Launches::ResumeLatest, Some(_)) => &Launches::Never,
            (launches, _) => launches,
        }
    }

    pub fn harness(&self) -> &HarnessId {
        &self.harness
    }

    pub fn task(&self) -> Option<&Prompt> {
        self.task.as_ref()
    }

    pub fn pending(&self) -> Option<&PendingPrompt> {
        self.pending.as_ref()
    }

    /// This record with the pending prompt `other` has.
    #[must_use]
    pub(crate) fn with_pending_of(mut self, other: &Self) -> Self {
        self.pending.clone_from(&other.pending);
        self
    }

    /// The agent has seen its pending prompt, so it's no longer sent and there
    /// is no way back from what it did with it.
    pub fn acknowledge(&mut self, _: Seen) {
        self.pending = None;
        self.came_from = None;
    }
}

/// Activity a harness observed at or after a prompt was recorded. Only
/// harnesses should construct one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seen(SystemTime);

impl Seen {
    pub fn at(activity: SystemTime) -> Self {
        Self(activity)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::{Current, Talk};

    #[test]
    fn a_moved_record_from_before_it_carried_a_prompt_and_a_title_reads() {
        let current = Current {
            at: TranscriptRef::new("/t/a.jsonl"),
            talk: Talk::Spoken,
        };
        let json = serde_json::json!({"continuing": {"current": current, "earlier": {}}});
        let known = InConversation {
            prompt: Some("go".into()),
            title: "Graph".parse().ok(),
            ..current.clone().into()
        };
        let continuing = |current| Launches::Continuing {
            current,
            earlier: BTreeMap::new(),
        };
        let read = |json| serde_json::from_value::<Launches>(json).expect("reads");
        assert_eq!(read(json), continuing(current.into()));
        let saved = serde_json::to_value(continuing(known.clone())).expect("writes");
        assert_eq!(saved["continuing"]["current"]["talk"], "spoken");
        assert_eq!(read(saved), continuing(known));
    }

    #[test]
    fn a_first_prompt_is_shown_as_the_users_words_and_any_other_as_it_is() {
        let harness: HarnessId = "claude".parse().expect("parses");
        let task = "Task: pull the stats\n\nTask:\n\nand rank them";
        let prompt: Prompt = task.parse().expect("parses");
        for record in [
            AgentRecord::with_no_repo(harness.clone(), prompt.clone()),
            AgentRecord::in_new_worktree(harness, None).relaunched(Some(prompt)),
        ] {
            let sent = record.pending().expect("waits").prompt();
            assert_ne!(sent.as_str(), task);
            assert_eq!(String::from(UsersWords::from(sent.as_str())), task);
        }
        assert_eq!(String::from(UsersWords::from(task)), task);
        for sent in [
            Intro::OwnFolder.opening().to_owned(),
            Intro::OwnFolder.sent().replace("`agent ", "`intern "),
            format!("{} Worded another way.", Intro::Worktree.opening()),
        ] {
            let labelled = format!("{sent}\n\nTask:\n\n{task}");
            assert_eq!(String::from(UsersWords::from(labelled.as_str())), task);
        }
        for command in [
            "run `agent move <path>`, which ends this session",
            "run `agent attach <new-name> --seed <file> --repo <path>`",
        ] {
            assert!(Intro::OwnFolder.sent().contains(command), "{command}");
        }
        for intro in Intro::ALL {
            let alone = UsersWords::from(intro.sent().as_str());
            assert_eq!(String::from(alone), intro.sent());
        }
    }

    #[test]
    fn prompts_stored_as_these_show_only_what_the_user_typed() {
        for (stored, typed) in [
            (
                "This worktree is detached at the repo's default branch. Once you understand the \
                 task, create a branch with `git checkout -b <kebab-case-name>` named for it before \
                 making any changes.\n\nTask:\n\nfix the flaky test",
                "fix the flaky test",
            ),
            (
                "You are in a folder of your own, with no repo. Keep what you make in it. Read the \
                 user's repos where they are, and don't change them unless asked to. When the user \
                 wants this to be a repo, run `agent move <path>`, which ends this session and \
                 carries you on there.\n\nTask:\n\npull the stats",
                "pull the stats",
            ),
            (
                "This worktree is detached at the repo's default branch. Once you understand the \
                 task, create a branch with `git checkout -b <kebab-case-name>` named for it before \
                 making any changes.\n\nTask, continuing from another agent:\n\nmake it a rake \
                 task\n\nThe agent it continues from:\nIt had no repo, and may still be running. \
                 Read what it left and copy what you need, but don't change any of it.\n\nIt was \
                 asked:\n> pull the stats\n\nIt left:\n- its folder: \"/w/.no-repo/stats\"",
                "make it a rake task",
            ),
        ] {
            assert_eq!(String::from(UsersWords::from(stored)), typed, "{stored}");
        }
    }
}
