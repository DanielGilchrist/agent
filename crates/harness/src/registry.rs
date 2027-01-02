use std::path::Path;
use std::sync::Arc;

use agent_core::config::HarnessTables;
use agent_core::names::HarnessId;
use agent_core::ports::{Harness, Harnesses};
use agent_core::process::Argv;

use crate::agy::Agy;
use crate::claude::Claude;
use crate::grok::Grok;
use crate::kit::settings::SettingsError;
use crate::opencode::OpenCode;

/// In the order they are offered. The first is the default.
static BUILTINS: &[Entry] = &[
    Entry::of::<Claude>(),
    Entry::of::<Agy>(),
    Entry::of::<OpenCode>(),
    Entry::of::<Grok>(),
];

pub(crate) trait Builtin: Harness + Sized + 'static {
    /// Names its `[harness.<id>]` table, and in capitals, with `_` for `-`, the
    /// environment variable that gives another program.
    const ID: &'static str;
    const PROGRAM: &'static str = Self::ID;

    fn configured(home: &Path, table: toml::Table) -> Result<Self, SettingsError>;

    /// Whether `argv` is a process of this harness that is meant to go on when
    /// the agent that started it is killed. One that is must be found by
    /// [`Program::survivor`](agent_core::ports::Program::survivor) too.
    fn outlives_its_agent(argv: &Argv) -> bool;

    #[cfg(test)]
    fn bench(home: &Path) -> Box<dyn crate::contract::Bench>;

    fn harness_id() -> HarnessId {
        Self::ID.parse().expect("an id written in this program")
    }
}

type Configure = fn(&Path, toml::Table) -> Result<Arc<dyn Harness>, SettingsError>;

#[derive(Clone, Copy)]
pub(crate) struct Entry {
    pub(crate) id: fn() -> HarnessId,
    pub(crate) configured: Configure,
    outlives_its_agent: fn(&Argv) -> bool,
    #[cfg(test)]
    pub(crate) bench: fn(&Path) -> Box<dyn crate::contract::Bench>,
}

impl Entry {
    const fn of<H: Builtin>() -> Self {
        Self {
            id: H::harness_id,
            configured: |home, table| Ok(Arc::new(H::configured(home, table)?)),
            outlives_its_agent: H::outlives_its_agent,
            #[cfg(test)]
            bench: H::bench,
        }
    }
}

#[cfg(test)]
pub(crate) fn builtins() -> &'static [Entry] {
    BUILTINS
}

pub fn outlives_its_agent(argv: &Argv) -> bool {
    BUILTINS
        .iter()
        .any(|harness| (harness.outlives_its_agent)(argv))
}

/// Why the config's `[harness]` tables can't be used.
#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    #[error("harness.{harness}{why}")]
    Settings {
        harness: HarnessId,
        why: SettingsError,
    },
    #[error("harness.{0} isn't a harness")]
    Unknown(HarnessId),
    #[error("harness.default: {0} isn't a harness")]
    UnknownDefault(HarnessId),
}

pub struct Registry {
    all: Vec<Arc<dyn Harness>>,
    default: Arc<dyn Harness>,
}

impl Registry {
    pub fn new(home: &Path, mut tables: HarnessTables) -> Result<Self, RegistryError> {
        let named = tables.take_default().unwrap_or_else(BUILTINS[0].id);
        let Some(default) = BUILTINS.iter().position(|b| (b.id)() == named) else {
            return Err(RegistryError::UnknownDefault(named));
        };
        let all = BUILTINS
            .iter()
            .map(|builtin| {
                let harness = (builtin.id)();
                (builtin.configured)(home, tables.take(&harness))
                    .map_err(|why| RegistryError::Settings { harness, why })
            })
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(unknown) = tables.unclaimed() {
            return Err(RegistryError::Unknown(unknown.clone()));
        }
        Ok(Self {
            default: Arc::clone(&all[default]),
            all,
        })
    }
}

impl Harnesses for Registry {
    fn get(&self, id: &HarnessId) -> Option<&dyn Harness> {
        self.all().into_iter().find(|h| h.id() == id)
    }

    fn default_harness(&self) -> &dyn Harness {
        &*self.default
    }

    fn all(&self) -> Vec<&dyn Harness> {
        self.all.iter().map(|harness| &**harness).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_setting_that_cannot_be_used_is_said_once() {
        let config = "[harness.grok]\nadd_dirs = ['notes']".parse::<agent_core::config::Config>();
        let tables = config.expect("parses").harnesses;
        let error = Registry::new(Path::new("/h"), tables)
            .err()
            .expect("refused");
        assert_eq!(
            error.to_string(),
            "harness.grok.add_dirs: \"notes\" must be absolute, or start with ~/"
        );
        assert!(std::error::Error::source(&error).is_none());
    }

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
        let bad_default = registry("[harness]\ndefault = 'nope'\n[harness.nope]")
            .err()
            .expect("refused");
        assert_eq!(
            bad_default.to_string(),
            "harness.default: nope isn't a harness"
        );
    }
}
