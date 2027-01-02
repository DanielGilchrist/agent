use std::path::{Path, PathBuf};

use agent_core::paths::{Typed, typed_path};
use serde::Deserialize;

/// The value of a command-line flag: never empty, and never read as a flag
/// itself. The harness says which values it knows.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub(crate) struct Word(String);

impl Word {
    pub(crate) fn new(word: &'static str) -> Self {
        Self(word.to_owned())
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Word {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        if text.is_empty() || text.starts_with('-') || text.contains(char::is_whitespace) {
            return Err(format!(
                "{text:?} must be one word that doesn't start with '-'"
            ));
        }
        Ok(Self(text))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(from = "bool")]
pub(crate) enum Sandbox {
    #[default]
    Off,
    On,
}

impl From<bool> for Sandbox {
    fn from(on: bool) -> Self {
        if on { Self::On } else { Self::Off }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(from = "bool")]
pub(crate) enum AutoApprove {
    #[default]
    Off,
    On,
}

impl From<bool> for AutoApprove {
    fn from(on: bool) -> Self {
        if on { Self::On } else { Self::Off }
    }
}

/// Worded to follow `harness.<id>`.
#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error(": {0}")]
    Toml(#[from] toml::de::Error),
    #[error(".add_dirs: {0:?} must be absolute, or start with ~/")]
    Dir(String),
}

pub(crate) fn expand_dirs(dirs: Vec<String>, home: &Path) -> Result<Vec<PathBuf>, SettingsError> {
    dirs.into_iter()
        .map(|dir| {
            if !dir.starts_with(['/', '~']) {
                return Err(SettingsError::Dir(dir));
            }
            match typed_path(&dir, home, Some(home)) {
                Some(Typed::Path(path)) => Ok(path),
                Some(Typed::Unsupported | Typed::NoHome) | None => Err(SettingsError::Dir(dir)),
            }
        })
        .collect()
}
