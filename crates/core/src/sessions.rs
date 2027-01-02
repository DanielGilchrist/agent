use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::model::Presence;
use crate::names::SessionName;
use crate::ports::{Handover, HostError};
use crate::process::LaunchSpec;
use crate::size::TermSize;

/// Whether a session is running or only resurrectable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Liveness {
    Live,
    Exited,
}

/// Where a live session's terminal is, when the host could tell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionStatus {
    Live {
        cwd: Option<PathBuf>,
    },
    /// Dead but resurrectable. `cwd` is where it last ran, when the host
    /// remembers.
    Exited {
        cwd: Option<PathBuf>,
    },
}

/// Tells one start of a session from every other, so one made again under the
/// same name in the same directory isn't taken for it. Only the session host
/// knows what is in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LaunchId(String);

impl LaunchId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Which start a session is from, or was when it ran, as its host recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Identity {
    Start(LaunchId),
    /// A host too old to say started it, so it is told from others only by
    /// its name and directory.
    Unidentified,
    /// The record can't be read. A running session is never taken for one.
    Unreadable,
}

/// A session as the host listed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    pub name: SessionName,
    pub status: SessionStatus,
    pub identity: Identity,
}

impl SessionInfo {
    pub fn cwd(&self) -> Option<&Path> {
        match &self.status {
            SessionStatus::Live { cwd } | SessionStatus::Exited { cwd } => cwd.as_deref(),
        }
    }
}

impl SessionStatus {
    pub fn presence(&self) -> Presence {
        match self {
            Self::Live { .. } => Presence::Live,
            Self::Exited { .. } => Presence::Exited,
        }
    }
}

/// A terminal client attached to a session, by its process id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ClientId(u32);

impl ClientId {
    pub fn new(raw: u32) -> Self {
        Self(raw)
    }

    pub fn get(self) -> u32 {
        self.0
    }
}

impl fmt::Display for ClientId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// A terminal application, by the short name it goes by (`wezterm`, `iTerm`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TerminalApp(String);

impl TerminalApp {
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }
}

impl fmt::Display for TerminalApp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Where another window showing a session lives, as far as its process
/// ancestry tells.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Place {
    Nvim,
    Ssh,
    Tmux,
    Terminal(TerminalApp),
    /// A client with no shell or terminal above it, left behind by one that
    /// went away.
    Detached,
    Unknown,
}

/// One client showing a session in a window of someone's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    pub client: ClientId,
    pub session: SessionName,
    pub place: Place,
    pub handle: WindowHandle,
}

/// Names a window to the host that listed it, so closing it goes to that
/// client and never to whoever has the same pid. Only the adapter that
/// builds one reads its key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WindowHandle(u32);

impl WindowHandle {
    pub fn new(key: u32) -> Self {
        Self(key)
    }

    pub fn key(self) -> u32 {
        self.0
    }
}

/// What a look found of one running session.
#[derive(Debug)]
pub struct Sighting {
    pub session: SessionName,
    /// Its windows, or why it couldn't be asked. A session that couldn't be
    /// asked may be open elsewhere.
    pub windows: Result<Vec<Window>, HostError>,
}

/// The command a new session's pane runs. Hosts store it to re-run when a
/// session is resurrected, so it carries no environment of its own. Only
/// `core` builds one, so a host is never handed an `agent exec` whose agent
/// has no record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneCommand {
    program: OsString,
    args: Vec<String>,
    cwd: PathBuf,
}

impl PaneCommand {
    pub(crate) fn new(
        program: impl Into<OsString>,
        args: Vec<String>,
        cwd: impl Into<PathBuf>,
    ) -> Self {
        Self {
            program: program.into(),
            args,
            cwd: cwd.into(),
        }
    }

    pub fn program(&self) -> &OsStr {
        &self.program
    }

    pub fn args(&self) -> &[String] {
        &self.args
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }
}

/// A read-only view of a live session. It isn't a client, so it resizes
/// nothing, and it draws the session at the session's own size, so its
/// terminal must be `cols` by `rows`.
#[derive(Debug, Clone)]
pub struct Observation {
    pub spec: LaunchSpec,
    pub size: TermSize,
}

/// How the program in a session a host started got on. It hands over by being
/// replaced by the agent's harness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Began {
    HandedOver,
    /// It ended, or its session did, without handing over.
    Failed(Reason),
    /// It did neither while it was waited for, so it may still do either.
    Unknown,
}

/// Why a program couldn't hand over, to tell the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reason(String);

impl Reason {
    /// `said` is the program's own words, blank when it had none.
    pub fn said(said: &str) -> Self {
        Self(match said.trim() {
            "" => "it ended without saying why".to_owned(),
            said => said.to_owned(),
        })
    }
}

impl std::fmt::Display for Reason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// What will be heard of the program in a session.
#[derive(Debug)]
#[must_use = "a started program may still fail"]
pub enum Word {
    Awaited(Box<dyn Handover>),
    /// The session was already live, another binary recorded it, or there was
    /// no way to listen.
    Never,
}

/// What attaching does when nothing runs the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhenDown {
    Fail,
    /// Start it as its last `create` set it up. Nobody hears how that goes.
    Start,
}

/// What an attach is for, which decides who owns the session's size and
/// whether the program's own keys are ever taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attachment {
    /// A person's terminal: takes the session over and can leave with the
    /// configured detach key.
    Window,
    /// This process's own pane. It owns the session only while no window
    /// does, and passes every key through.
    Preview,
}

/// How much of a session's terminal a read returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Extent {
    Visible,
    /// What has scrolled off, then the visible screen.
    Scrollback,
}

/// Whether a read of a session's terminal carries styling. Plain text keeps
/// the gaps between words that a program drew with cursor moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rendering {
    Styled,
    Plain,
}
