use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use agent_core::activity::{Current, Talk, TranscriptRef};
use agent_core::conversation::OwnConversation;
use agent_core::names::{Prompt, SessionName};
use agent_core::ports::{HarnessError, LaunchCtx, Launching, Startup};
use agent_core::process::{LaunchSpec, output_within};

use crate::kit::failed;
use crate::kit::files::resolved;
use crate::kit::settings::Word;

const ASK_TIMEOUT: Duration = Duration::from_secs(30);

/// The `program` of the harness `id`, or what its environment variable names.
pub(crate) fn program_of(id: &str, program: &str) -> OsString {
    let setting = id.to_ascii_uppercase().replace('-', "_");
    std::env::var_os(agent_core::command::variable(&setting)).unwrap_or_else(|| program.into())
}

/// The working directory with no link left in it, as a harness compares it with
/// the folders it trusts.
pub(crate) fn resolved_workdir(ctx: &LaunchCtx<'_>) -> Result<PathBuf, HarnessError> {
    ctx.workdir
        .canonicalize()
        .map_err(failed(format!("resolving {}", ctx.workdir.display())))
}

/// As given when it can't be resolved.
pub(crate) fn scratch_of(ctx: &LaunchCtx<'_>) -> Option<PathBuf> {
    ctx.scratch.map(resolved)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Opening<'c, I> {
    Resume {
        id: I,
        talk: Talk,
    },
    /// `lost` is the conversation the agent had, when something was said in it.
    New {
        id: I,
        lost: Option<&'c TranscriptRef>,
    },
}

impl<'c, I> Opening<'c, I> {
    /// `resumed` is what the harness goes on with from the conversation the
    /// agent was last in. `newest` is asked only for an agent whose own isn't
    /// known, with those that are other agents'.
    pub(crate) fn of(
        own: &'c OwnConversation,
        resumed: impl FnOnce(&Current) -> Option<(I, Talk)>,
        newest: impl FnOnce(&BTreeSet<TranscriptRef>) -> Option<I>,
        fresh: impl FnOnce() -> I,
    ) -> Self {
        match own {
            OwnConversation::Last { current, .. } => {
                let last = &current.current;
                match resumed(last) {
                    Some((id, talk)) => Self::Resume { id, talk },
                    None => Self::New {
                        id: fresh(),
                        lost: (last.talk == Talk::Spoken).then_some(&last.at),
                    },
                }
            }
            OwnConversation::Unrecorded { others, .. } => match newest(others) {
                Some(id) => Self::Resume {
                    id,
                    talk: Talk::Spoken,
                },
                None => Self::New {
                    id: fresh(),
                    lost: None,
                },
            },
            OwnConversation::NotYet { .. } => Self::New {
                id: fresh(),
                lost: None,
            },
        }
    }

    pub(crate) fn id(&self) -> &I {
        match self {
            Self::Resume { id, .. } | Self::New { id, .. } => id,
        }
    }

    pub(crate) fn launching(
        self,
        spec: LaunchSpec,
        session: &SessionName,
        startup: Startup,
        at: impl FnOnce(&I) -> TranscriptRef,
    ) -> Launching {
        let at = at(self.id());
        match self {
            Self::Resume { talk, .. } => Launching::new(spec, Current { at, talk }, startup),
            Self::New { lost, .. } => {
                let spec = match lost {
                    Some(lost) => spec.noting(lost_note(session, lost)),
                    None => spec,
                };
                let talk = Talk::Unspoken;
                Launching::new(spec, Current { at, talk }, startup)
            }
        }
    }
}

pub(crate) fn model_or_configured<'a>(
    ctx: &LaunchCtx<'a>,
    configured: Option<&'a Word>,
) -> Option<&'a str> {
    ctx.model
        .map(agent_core::names::ModelName::as_str)
        .or_else(|| configured.map(Word::as_str))
}

/// What `command` printed, or nothing when it failed or printed nothing.
pub(crate) fn answer_of(
    command: &mut Command,
    harness: &str,
) -> Result<Option<String>, HarnessError> {
    let out = output_within(command, ASK_TIMEOUT)
        .map_err(|error| failed(format!("asking {harness}"))(io::Error::other(error)))?;
    let text = String::from_utf8_lossy(&out.stdout);
    Ok((out.status.success() && !text.trim().is_empty()).then(|| text.into_owned()))
}

/// The shell command of a hook whose harness reads an answer from its
/// output, so what `report` prints is dropped for an empty one.
pub(crate) fn hook_command(report: &Path, session: &str) -> String {
    let report = report.to_string_lossy();
    let report = shell_words::quote(&report);
    let session = shell_words::quote(session);
    format!("{report} event {session} >/dev/null 2>&1; printf '{{}}'")
}

pub(crate) fn lost_note(session: &SessionName, at: &TranscriptRef) -> String {
    format!(
        "{session}: its conversation at {} can't be resumed, so it starts a new one",
        at.as_str()
    )
}

pub(crate) fn bracketed_paste(prompt: &Prompt) -> Vec<u8> {
    format!("\x1b[200~{prompt}\x1b[201~\r").into_bytes()
}

#[cfg(test)]
mod tests {
    use agent_core::testing::{last_in, never_launched, unrecorded};

    use super::*;

    fn last(talk: Talk) -> OwnConversation {
        let at = TranscriptRef::new("/talks/old");
        last_in(Current { at, talk }, [])
    }

    fn opening(
        own: &OwnConversation,
        resumed: Option<&'static str>,
        newest: Option<&'static str>,
    ) -> (Talk, String, Vec<String>) {
        let launching = Opening::of(
            own,
            |last| resumed.map(|id| (id, last.talk)),
            |_| newest,
            || "fresh",
        )
        .launching(
            LaunchSpec::new("harness"),
            &"a1".parse().expect("name"),
            Startup::Reports,
            |id| TranscriptRef::new(format!("/talks/{id}")),
        );
        (
            launching.opens().talk,
            launching.opens().at.as_str().to_owned(),
            launching.spec().notes().to_vec(),
        )
    }

    #[test]
    fn an_agent_goes_on_with_its_own_conversation_when_that_can_be_resumed() {
        for talk in [Talk::Spoken, Talk::Unspoken] {
            let (opens, at, notes) = opening(&last(talk), Some("old"), Some("other"));
            assert_eq!((opens, at.as_str()), (talk, "/talks/old"));
            assert!(notes.is_empty(), "{notes:?}");
        }
    }

    #[test]
    fn losing_a_conversation_is_said_only_when_something_was_said_in_it() {
        for (talk, said) in [(Talk::Spoken, 1), (Talk::Unspoken, 0)] {
            let (opens, at, notes) = opening(&last(talk), None, Some("other"));
            assert_eq!((opens, at.as_str()), (Talk::Unspoken, "/talks/fresh"));
            assert_eq!(notes.len(), said, "{notes:?}");
            assert!(notes.iter().all(|note| note.contains("/talks/old")));
        }
    }

    #[test]
    fn the_newest_conversation_is_taken_only_when_the_agents_own_is_unknown() {
        let found = opening(&unrecorded([]), None, Some("found"));
        assert_eq!(found, (Talk::Spoken, "/talks/found".into(), Vec::new()));
        let fresh = (Talk::Unspoken, "/talks/fresh".to_string(), Vec::new());
        assert_eq!(opening(&unrecorded([]), None, None), fresh);
        assert_eq!(opening(&never_launched(), None, Some("found")), fresh);
    }
}
