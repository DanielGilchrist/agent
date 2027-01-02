pub mod actions;
pub mod activity;
pub mod branches;
pub mod brand;
pub mod changes;
pub mod command;
pub mod complete;
pub mod config;
pub mod contents;
pub mod conversation;
pub mod discover;
pub mod editor;
pub mod handoff;
pub mod keyspec;
pub mod model;
pub mod names;
pub mod naming;
pub mod ops;
pub mod paths;
pub mod ports;
pub mod predecessor;
pub mod process;
pub mod pulls;
pub mod record;
pub mod revision;
pub mod sentence;
pub mod sessions;
pub mod several;
pub mod size;
pub mod tenancy;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod theme;
pub mod transcript;
pub mod visible;

#[cfg(test)]
const PATIENCE: std::time::Duration = std::time::Duration::from_secs(30);
