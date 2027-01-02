mod agy;
mod claude;
#[cfg(test)]
mod contract;
mod grok;
mod kit;
mod opencode;
mod registry;

pub use kit::settings::SettingsError;
pub use registry::{Registry, RegistryError, outlives_its_agent};
