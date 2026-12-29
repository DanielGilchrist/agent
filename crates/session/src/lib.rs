//! The native session host and its clients.

mod answer;
mod client;
mod colours;
mod control;
mod daemon;
mod egress;
mod environment;
mod handover;
mod host;
mod ledger;
mod paths;
mod peer;
mod record;
mod screen;
mod seating;
mod spawn;

pub use agent_places::{Fate, Judge};
pub use client::{
    ClientError, Console, DetachKey, Ended, External, Options, Outer, Seat, Wiring, attach, run,
};
pub use colours::{from_env as colours_from_env, hex as colour_hex, palette_hex};
pub use control::{ANSWER_WITHIN, Control, ControlError};
pub use daemon::{DaemonError, detach_from_terminal};
pub use environment::{own_session, session_variable};
pub use handover::{Started, Starter, handover_variable};
pub use host::{HostConfig, HostError, Launch, Timing, serve};
pub use paths::{
    Creation, HostFiles, Runtime, RuntimeDir, RuntimeError, SocketPath, SocketPathTooLong, Unfit,
    runtime_variable,
};
pub use peer::Foreign;
pub use record::{HostCommand, HostRecord, Liveness, LockError, RecordError, Reservation, probe};
pub use screen::ScrollbackCap;
pub use spawn::{SpawnError, spawn_host};

#[cfg(any(test, feature = "testing"))]
#[doc(hidden)]
pub mod testing;
