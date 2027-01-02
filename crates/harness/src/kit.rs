//! What harnesses are built from. Nothing here knows any of them.

use std::io;
use std::path::Path;

use agent_core::activity::TranscriptRef;
use agent_core::ports::HarnessError;

pub(crate) mod events;
pub(crate) mod files;
pub(crate) mod launching;
pub(crate) mod log;
pub(crate) mod output;
pub(crate) mod settings;
pub(crate) mod sqlite;
pub(crate) mod text;
pub(crate) mod time;
pub(crate) mod tool;

pub(crate) fn transcript_ref(path: &Path) -> TranscriptRef {
    TranscriptRef::new(path.to_string_lossy())
}

pub(crate) fn failed(context: impl Into<String>) -> impl FnOnce(io::Error) -> HarnessError {
    let context = context.into();
    move |source| HarnessError { context, source }
}
