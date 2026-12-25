use std::fmt;

use crate::names::SessionName;

/// Something said about an agent, with its name kept apart so that whoever
/// shows it decides what to call the agent. Shown as it is, it uses the name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sentence {
    before: String,
    agent: Option<Agent>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Agent {
    name: SessionName,
    after: String,
}

impl Sentence {
    pub fn naming(before: impl Into<String>, name: &SessionName, after: impl Into<String>) -> Self {
        Self {
            before: before.into(),
            agent: Some(Agent {
                name: name.clone(),
                after: after.into(),
            }),
        }
    }

    /// One that starts with the name.
    pub fn opening(name: &SessionName, after: impl Into<String>) -> Self {
        Self::naming("", name, after)
    }

    /// One that ends with the name.
    pub fn ending(before: impl Into<String>, name: &SessionName) -> Self {
        Self::naming(before, name, "")
    }

    pub fn agent(&self) -> Option<&SessionName> {
        self.agent.as_ref().map(|agent| &agent.name)
    }

    #[must_use]
    pub fn then(mut self, more: &str) -> Self {
        match &mut self.agent {
            Some(agent) => agent.after.push_str(more),
            None => self.before.push_str(more),
        }
        self
    }

    pub fn says(&self, called: impl FnOnce(&SessionName) -> String) -> String {
        match &self.agent {
            Some(Agent { name, after }) => format!("{}{}{after}", self.before, called(name)),
            None => self.before.clone(),
        }
    }
}

impl From<String> for Sentence {
    fn from(text: String) -> Self {
        Self {
            before: text,
            agent: None,
        }
    }
}

impl From<&str> for Sentence {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}

impl fmt::Display for Sentence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.says(ToString::to_string))
    }
}

#[cfg(test)]
mod tests {
    use crate::ops::{Error, MoveError};
    use crate::ports::HostError;

    #[test]
    fn an_error_about_an_agent_reads_with_its_name_and_can_be_told_with_another() {
        let name = || {
            "zebrafish"
                .parse::<crate::names::SessionName>()
                .expect("parses")
        };
        let path = || std::path::PathBuf::from("/w/web");
        let host = || HostError::Io {
            context: super::Sentence::ending("reaching ", &name()),
            source: std::io::Error::other("refused"),
        };
        let cases = [
            (
                Error::NotFound(name()),
                "no agent or session named zebrafish",
            ),
            (
                Error::WorktreeGone {
                    name: name(),
                    path: path(),
                },
                "zebrafish's worktree /w/web is gone. Run this from its repo to recreate it",
            ),
            (
                Error::NotRunning(name()),
                "zebrafish isn't running, so the prompt can't be delivered. Attach first, then \
                 send it",
            ),
            (
                Error::NoImagePaste(name()),
                "zebrafish's harness has no way to paste an image",
            ),
            (
                Error::ChangedWhileStarting(name()),
                "zebrafish changed while it was starting. Try again",
            ),
            (
                Error::OwnSession(name()),
                "zebrafish is the session this runs in. Do it from somewhere else",
            ),
            (
                Error::Changed(name()),
                "zebrafish changed since it was shown. Check it again",
            ),
            (
                Error::SessionGone(name()),
                "the session zebrafish that was listed is gone. Check it again",
            ),
            (
                Error::Lingers(name()),
                "zebrafish is still running after it was killed",
            ),
            (Error::NotStarted(name()), "zebrafish didn't start"),
            (
                Error::NotStartedYet(name()),
                "zebrafish hasn't started yet. Attach to see what it's waiting for",
            ),
            (
                Error::SessionElsewhere {
                    name: name(),
                    path: path(),
                },
                "zebrafish is already the session for /w/web",
            ),
            (Error::Host(host()), "reaching zebrafish: refused"),
            (
                Error::Host(HostError::Live(name())),
                "zebrafish is already running",
            ),
            (
                Error::Host(HostError::Replaced(name())),
                "zebrafish is gone or was started again since",
            ),
        ];
        assert_told(cases);
    }

    fn assert_told(cases: impl IntoIterator<Item = (Error, &'static str)>) {
        for (error, said) in cases {
            assert_eq!(error.to_string(), said);
            let told = error.told().says(|_| "pull stats".to_owned());
            assert_eq!(told, said.replace("zebrafish", "pull stats"));
        }
    }

    #[test]
    fn a_move_that_failed_names_its_agent_and_says_to_start_it_only_when_that_helps() {
        let name = || "zebrafish".parse().expect("parses");
        let path = || "/w/web".into();
        assert_told([
            (
                Error::Move(MoveError::NotItsOwn(name())),
                "zebrafish can't be moved, since something else may have its name",
            ),
            (
                Error::Move(MoveError::Elsewhere {
                    name: name(),
                    to: path(),
                }),
                "zebrafish was moved to \"/w/web\"",
            ),
            (
                Error::Move(MoveError::Unfinished {
                    name: name(),
                    to: path(),
                    why: Box::new(Error::NoRepo),
                }),
                "zebrafish's folder is now \"/w/web\", but the move isn't finished: not inside a git \
                 repository (pass --repo). Starting it there finishes it",
            ),
            (
                Error::Move(MoveError::Unfinished {
                    name: name(),
                    to: path(),
                    why: Box::new(MoveError::NameTaken("web".parse().expect("parses")).into()),
                }),
                "zebrafish's folder is now \"/w/web\", but the move isn't finished: the name web is \
                 taken",
            ),
        ]);
    }
}
