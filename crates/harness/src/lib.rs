use std::path::Path;

use agent_core::activity::TranscriptRef;
use agent_core::config::HarnessTables;
use agent_core::names::HarnessId;
use agent_core::ports::{Harness, Harnesses};

use crate::agy::{Agy, AgySettings, AgySettingsError, agy_id};
#[cfg(test)]
use crate::claude::claude_event;
use crate::claude::{
    INTERRUPTED, NOTIFICATION_PREFIXES, PS_TIMEOUT, TAIL_BYTES, TAIL_BYTES_MAX, Window, claude_id,
    contains, has_user_prompt, read_tail, read_whole_lines, read_window, resolved_inside, text_of,
};
use crate::grok::{Grok, GrokSettings, GrokSettingsError, grok_id};
use crate::opencode::{OpenCode, OpenCodeSettings, OpenCodeSettingsError, opencode_id};
use crate::settings::{ClaudeSettings, SettingsError};

mod activity;
mod agy;
mod background;
mod claude;
mod conversation;
#[cfg(test)]
mod fixtures;
mod grok;
mod launching;
mod log;
mod opencode;
mod output;
mod settings;
mod shared;
mod stopping;
mod tool;
mod transcript;

pub use background::is_background;
pub use claude::Claude;

/// How much of a tool's target or a message the TUI keeps.
const SNIPPET: usize = 160;
/// How much of a prompt or an agent's last message the TUI keeps, whole
/// lines and all, for [0] to show it in full.
const LONG: usize = 8000;

fn transcript_ref(path: &Path) -> TranscriptRef {
    TranscriptRef::new(path.to_string_lossy())
}

/// Why the config's `[harness]` tables can't be used.
#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    #[error(transparent)]
    Claude(#[from] SettingsError),
    #[error(transparent)]
    Agy(#[from] AgySettingsError),
    #[error(transparent)]
    OpenCode(#[from] OpenCodeSettingsError),
    #[error(transparent)]
    Grok(#[from] GrokSettingsError),
    #[error("harness.{0} isn't a harness")]
    Unknown(HarnessId),
    #[error("harness.default: {0} isn't a harness")]
    UnknownDefault(HarnessId),
}

#[derive(Clone, Copy)]
enum Builtin {
    Claude,
    Agy,
    OpenCode,
    Grok,
}

pub struct Registry {
    claude: Claude,
    agy: Agy,
    opencode: OpenCode,
    grok: Grok,
    default: Builtin,
}

impl Registry {
    pub fn new(home: &Path, mut tables: HarnessTables) -> Result<Self, RegistryError> {
        let claude_id = claude_id();
        let agy_id = agy_id();
        let opencode_id = opencode_id();
        let grok_id = grok_id();
        let default = match tables.take_default() {
            None => Builtin::Claude,
            Some(id) if id == claude_id => Builtin::Claude,
            Some(id) if id == agy_id => Builtin::Agy,
            Some(id) if id == opencode_id => Builtin::OpenCode,
            Some(id) if id == grok_id => Builtin::Grok,
            Some(unknown) => return Err(RegistryError::UnknownDefault(unknown)),
        };
        let claude_settings = ClaudeSettings::parse(tables.take(&claude_id), home)?;
        let agy_settings = AgySettings::parse(tables.take(&agy_id), home)?;
        let opencode_settings = OpenCodeSettings::parse(tables.take(&opencode_id), home)?;
        let grok_settings = GrokSettings::parse(tables.take(&grok_id), home)?;
        if let Some(unknown) = tables.unclaimed() {
            return Err(RegistryError::Unknown(unknown.clone()));
        }
        Ok(Self {
            claude: Claude::new(home, claude_settings),
            agy: Agy::new(home, agy_settings),
            opencode: OpenCode::new(home, opencode_settings),
            grok: Grok::new(home, grok_settings),
            default,
        })
    }
}

impl Harnesses for Registry {
    fn get(&self, id: &HarnessId) -> Option<&dyn Harness> {
        self.all().into_iter().find(|h| h.id() == id)
    }

    fn default_harness(&self) -> &dyn Harness {
        match self.default {
            Builtin::Claude => &self.claude,
            Builtin::Agy => &self.agy,
            Builtin::OpenCode => &self.opencode,
            Builtin::Grok => &self.grok,
        }
    }

    fn all(&self) -> Vec<&dyn Harness> {
        vec![&self.claude, &self.agy, &self.opencode, &self.grok]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_harness_table_nothing_reads_is_an_error_that_names_it() {
        let tables = |text: &str| {
            text.parse::<agent_core::config::Config>()
                .expect("parses")
                .harnesses
        };
        let registry = |text: &str| Registry::new(Path::new("/h"), tables(text));
        assert!(registry("").is_ok());
        assert!(registry("[harness.claude]\npermission_mode = 'plan'").is_ok());
        let unknown = registry("[harness.cladue]\npermission_mode = 'plan'")
            .err()
            .expect("refused");
        assert_eq!(unknown.to_string(), "harness.cladue isn't a harness");
        let bad_default = registry("[harness]\ndefault = 'nope'")
            .err()
            .expect("refused");
        assert_eq!(
            bad_default.to_string(),
            "harness.default: nope isn't a harness"
        );
    }
}
