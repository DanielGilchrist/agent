//! What a new agent is told of one with no repo that it continues.

use std::fmt::Write;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::names::{Prompt, SessionName, Title};
use crate::paths::OwnFolder;

/// The agent with no repo that another is to continue. `title` is what was
/// typed to start it, whatever it is shown as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Predecessor {
    pub folder: OwnFolder,
    pub title: Option<Title>,
}

impl Predecessor {
    pub fn name(&self) -> SessionName {
        self.folder.name().session()
    }
}

/// What the agent before was asked and where what it left is, as text that goes
/// after the user's words in the new agent's first prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct Inheritance(Prompt);

impl Inheritance {
    /// Goes before the user's words when an inheritance follows them.
    /// [`UsersWords`](crate::record::UsersWords) looks for `Task`, takes anything
    /// between that and the colon to mean one follows, and cuts the words at
    /// [`HEADING`](Self::HEADING), so those can't change in stored prompts.
    pub(crate) const LABEL: &str = "Task, continuing from another agent:";
    /// The last such line of a prompt starts its inheritance, since each line
    /// quoted from the agent before has `> ` in front.
    const HEADING: &str = "The agent it continues from:";
    const NOTHING_TYPED: &str = "Read what the agent before you was asked and what it left, then wait to be told what to do.";

    /// `left` is what each path is to the agent, and the path. `None` when there
    /// is nothing to pass on.
    pub(crate) fn of(task: Option<&Prompt>, left: &[(&str, PathBuf)]) -> Option<Self> {
        if task.is_none() && left.is_empty() {
            return None;
        }
        let mut text = format!(
            "{}\nIt had no repo, and may still be running. Read what it left and copy what you \
             need, but don't change any of it.",
            Self::HEADING
        );
        if let Some(task) = task {
            text.push_str("\n\nIt was asked:");
            for line in task.as_str().split('\n') {
                text.push_str("\n> ");
                text.push_str(line);
            }
        }
        if !left.is_empty() {
            text.push_str("\n\nIt left:");
        }
        for (what, path) in left {
            let path = path.to_string_lossy();
            write!(text, "\n- its {what}: {path:?}").expect("a string takes any text");
        }
        Some(Self(text.parse().expect("quoted paths have no controls")))
    }

    /// `words`, or what stands in for them, with this after.
    pub(crate) fn after(&self, words: Option<&Prompt>) -> Prompt {
        let words = words.cloned().unwrap_or_else(|| {
            let nothing = Self::NOTHING_TYPED.parse();
            nothing.expect("a valid prompt")
        });
        words.then(&self.0)
    }

    /// The words of what [`after`](Self::after) made.
    pub(crate) fn words(text: &str) -> &str {
        let heading = format!("\n\n{}\n", Self::HEADING);
        text.rsplit_once(&heading).map_or(text, |(words, _)| words)
    }
}
