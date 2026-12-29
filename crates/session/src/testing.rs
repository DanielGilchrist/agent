//! Helpers for tests that run a real host in a temporary directory and talk
//! to it as a client.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{self, Write};
use std::num::NonZeroU16;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use agent_core::config::Osc52;
use agent_core::names::SessionName;
use agent_core::size::TermSize;
use agent_host::{
    ClientList, Command, Decoder, ExitStatus, Frame, Greeting, Hello, HostFrame, PROTOCOL_VERSION,
    Progress, ReadError, Role, Welcome,
};
use nix::errno::Errno;
use nix::sys::signal::kill;
use nix::sys::stat::Mode;
use nix::unistd::{Pid, Uid, mkfifo};

use crate::paths::{Creation, HostFiles, Runtime, RuntimeDir, SocketPath};
use crate::record::HostCommand;
use crate::screen::ScrollbackCap;
use crate::{Fate, HostConfig, HostError, Launch, Timing, serve};

pub const WAIT: Duration = Duration::from_secs(60);

/// A limit no test reaches, for a host that must not run into it.
pub const NEVER: Duration = Duration::from_secs(3600);

pub fn size(rows: u16, cols: u16) -> TermSize {
    TermSize {
        rows: NonZeroU16::new(rows).unwrap_or(NonZeroU16::MIN),
        cols: NonZeroU16::new(cols).unwrap_or(NonZeroU16::MIN),
    }
}

pub fn session(name: &str) -> SessionName {
    name.parse()
        .unwrap_or_else(|_| panic!("{name} is a session name"))
}

/// Calls `ready` until it holds or `within` passes.
pub fn eventually(within: Duration, mut ready: impl FnMut() -> bool) -> bool {
    obtained(within, || ready().then_some(())).is_some()
}

/// Whether a process has this pid, one that ended and wasn't reaped included.
pub fn alive(pid: Pid) -> bool {
    kill(pid, None) != Err(Errno::ESRCH)
}

/// Calls `attempt` until it gives something or `within` passes.
pub fn obtained<T>(within: Duration, mut attempt: impl FnMut() -> Option<T>) -> Option<T> {
    let started = Instant::now();
    loop {
        if let Some(value) = attempt() {
            return Some(value);
        }
        if started.elapsed() >= within {
            return None;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// A runtime directory and a state directory that are removed when it drops.
/// They live under `/tmp` so a socket path stays short.
pub struct Sandbox {
    _dir: tempfile::TempDir,
    pub runtime: Runtime,
    pub files: HostFiles,
    pub state: PathBuf,
}

impl Sandbox {
    pub fn new() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("a")
            .tempdir_in("/tmp")
            .unwrap_or_else(|e| panic!("a temporary directory: {e}"));
        let runtime = RuntimeDir::locate(Some(dir.path().join("r")), None, Uid::current())
            .open(Creation::Create)
            .unwrap_or_else(|e| panic!("a runtime directory: {e}"));
        let state = dir.path().join("s");
        Self {
            files: HostFiles::under(&state),
            runtime,
            state,
            _dir: dir,
        }
    }

    /// Another sandbox that shares this one's runtime directory but keeps
    /// its records and logs elsewhere, like a second state directory.
    #[must_use]
    pub fn beside(&self) -> Self {
        let dir = tempfile::Builder::new()
            .prefix("b")
            .tempdir_in("/tmp")
            .unwrap_or_else(|e| panic!("a temporary directory: {e}"));
        let state = dir.path().join("s");
        Self {
            files: HostFiles::under(&state),
            runtime: self.runtime.clone(),
            state,
            _dir: dir,
        }
    }

    pub fn gate(&self, name: &str) -> Gate {
        std::fs::create_dir_all(&self.state).unwrap_or_else(|e| panic!("a state dir: {e}"));
        Gate::at(&self.state.join(name))
    }

    pub fn socket(&self, name: &SessionName) -> SocketPath {
        self.runtime
            .socket(name)
            .unwrap_or_else(|e| panic!("a socket path: {e}"))
    }

    /// A host for `name` that runs `script` under `sh -c`. The limits a
    /// client or a program could run into by being slow are long, and a test
    /// of one of them shortens it.
    pub fn config(&self, name: &SessionName, script: &str) -> HostConfig {
        HostConfig {
            name: name.clone(),
            files: self.files.clone(),
            runtime: self.runtime.clone(),
            launch: Launch::Command(HostCommand {
                program: "sh".into(),
                args: vec!["-c".into(), script.into()],
                cwd: std::env::temp_dir(),
            }),
            size: size(24, 80),
            scrollback: ScrollbackCap::DEFAULT,
            osc52: Osc52::Off,
            colours: None,
            inherited: vec![(
                OsString::from("PATH"),
                std::env::var_os("PATH").unwrap_or_default(),
            )],
            judge: |_| Fate::Stop,
            timing: Timing {
                hello: WAIT,
                drain: Duration::from_millis(600),
                kill_grace: Duration::from_millis(400),
                look: WAIT,
                settle: WAIT,
                output_after_exit: WAIT,
                socket_check: Duration::from_millis(40),
                input_wait: WAIT,
                write_stall: WAIT,
                ..Timing::default()
            },
            max_connections: None,
            ready: None,
        }
    }

    pub fn start(&self, config: HostConfig) -> RunningHost {
        let socket = config
            .runtime
            .socket(&config.name)
            .unwrap_or_else(|e| panic!("a socket path: {e}"));
        let thread = thread::spawn(move || serve(config));
        let up = eventually(WAIT, || UnixStream::connect(socket.as_path()).is_ok());
        assert!(up, "the host's socket never came up");
        RunningHost {
            thread: Some(thread),
            socket,
        }
    }

    pub fn host(&self, name: &str, script: &str) -> RunningHost {
        self.start(self.config(&session(name), script))
    }
}

impl Default for Sandbox {
    fn default() -> Self {
        Self::new()
    }
}

/// A FIFO a program blocks on, so a test decides when it goes on: a program
/// that exits by itself can be gone before a client connects.
pub struct Gate(PathBuf);

impl Gate {
    pub fn at(path: &Path) -> Self {
        mkfifo(path, Mode::S_IRWXU).unwrap_or_else(|e| panic!("the gate {}: {e}", path.display()));
        Self(path.to_path_buf())
    }

    /// A shell command that returns once the gate is open.
    pub fn wait(&self) -> String {
        format!("read gate < {}", self.0.display())
    }

    /// Waits for the program to reach the gate, and panics when it never
    /// does.
    pub fn open(self) {
        let Self(path) = self;
        let writer = obtained(WAIT, || {
            let opened = std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(nix::libc::O_NONBLOCK)
                .open(&path);
            match opened {
                Ok(writer) => Some(writer),
                Err(e) if e.raw_os_error() == Some(Errno::ENXIO as i32) => None,
                Err(e) => panic!("opening the gate {}: {e}", path.display()),
            }
        });
        let Some(mut writer) = writer else {
            panic!("nothing waits at the gate {}", path.display());
        };
        writeln!(writer).unwrap_or_else(|e| panic!("opening the gate {}: {e}", path.display()));
    }
}

pub struct RunningHost {
    thread: Option<JoinHandle<Result<ExitStatus, HostError>>>,
    pub socket: SocketPath,
}

impl RunningHost {
    pub fn is_running(&self) -> bool {
        self.thread
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
    }

    /// The host's result once it has ended, or a panic when it doesn't.
    pub fn finish(mut self) -> Result<ExitStatus, HostError> {
        let Some(thread) = self.thread.take() else {
            panic!("finished twice");
        };
        assert!(
            eventually(WAIT, || thread.is_finished()),
            "the host didn't end"
        );
        thread
            .join()
            .unwrap_or_else(|_| panic!("the host panicked"))
    }
}

impl Drop for RunningHost {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take()
            && !thread.is_finished()
            && let Ok(mut kill) = Conn::open(&self.socket, Role::Control)
        {
            kill.send(&Command::Kill);
            eventually(WAIT, || thread.is_finished());
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Heard {
    Frame,
    Quiet,
    Closed,
}

/// A client that said `Hello` and has not read the greeting, which a host
/// may be holding back.
pub struct Dialled(UnixStream);

impl Dialled {
    /// Sends `commands` in the same write as the hello.
    pub fn send(
        socket: &SocketPath,
        hello: &Hello,
        commands: &[Command],
    ) -> Result<Self, OpenError> {
        let mut stream = UnixStream::connect(socket.as_path())
            .map_err(|e| OpenError::Io(format!("connecting: {e}")))?;
        stream
            .set_read_timeout(Some(WAIT))
            .map_err(|e| match e.kind() {
                // macOS refuses a timeout on a socket the host already closed.
                io::ErrorKind::InvalidInput => OpenError::Closed,
                _ => OpenError::from(e),
            })?;
        let mut bytes = hello.encode();
        bytes.extend(commands.iter().flat_map(Frame::encode));
        stream.write_all(&bytes)?;
        Ok(Self(stream))
    }

    pub fn welcomed(self) -> Result<Conn, OpenError> {
        let Self(mut stream) = self;
        match agent_host::read_frame::<Greeting>(&mut stream) {
            Ok(Some(Greeting::Welcome(welcome))) => {
                let (rows, cols) = (welcome.size.rows.get(), welcome.size.cols.get());
                Ok(Conn {
                    stream,
                    decoder: Some(Decoder::new()),
                    welcome,
                    mirror: vt100::Parser::new(rows, cols, 0),
                    events: VecDeque::new(),
                    snapshot: Vec::new(),
                    output_bytes: 0,
                    output: Vec::new(),
                    closed: false,
                })
            }
            Ok(Some(Greeting::Refused(refusal))) => Err(OpenError::Refused(refusal)),
            Ok(None) | Err(ReadError::Cut) => Err(OpenError::Closed),
            Err(ReadError::Io(e)) => Err(e.into()),
            Err(ReadError::Decode(e)) => Err(OpenError::Io(e.to_string())),
        }
    }
}

/// A client of a host, with a screen of its own built from what it was sent.
pub struct Conn {
    stream: UnixStream,
    decoder: Option<Decoder<HostFrame>>,
    pub welcome: Welcome,
    pub mirror: vt100::Parser,
    /// Frames that aren't output, oldest first.
    pub events: VecDeque<HostFrame>,
    pub snapshot: Vec<u8>,
    /// Bytes of output received, replay included.
    pub output_bytes: usize,
    /// Those bytes, as they came.
    pub output: Vec<u8>,
    pub closed: bool,
}

#[derive(Debug)]
pub enum OpenError {
    Refused(agent_host::HelloRefusal),
    /// The host closed the connection before it sent a greeting.
    Closed,
    Io(String),
}

impl From<io::Error> for OpenError {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::ConnectionReset | io::ErrorKind::BrokenPipe => Self::Closed,
            _ => Self::Io(error.to_string()),
        }
    }
}

impl Conn {
    pub fn open(socket: &SocketPath, role: Role) -> Result<Self, OpenError> {
        Self::open_with(
            socket,
            &Hello {
                version: PROTOCOL_VERSION,
                role,
            },
        )
    }

    pub fn open_with(socket: &SocketPath, hello: &Hello) -> Result<Self, OpenError> {
        Dialled::send(socket, hello, &[])?.welcomed()
    }

    pub fn send(&mut self, command: &Command) {
        self.send_bytes(&command.encode());
    }

    pub fn send_bytes(&mut self, bytes: &[u8]) {
        let _ = self.stream.write_all(bytes);
    }

    /// Reads at most one frame, waiting up to `within`.
    pub fn pump(&mut self, within: Duration) -> Heard {
        let deadline = Instant::now() + within;
        let mut decoder = self.decoder.take().unwrap_or_default();
        loop {
            let Some(left) = deadline
                .checked_duration_since(Instant::now())
                .filter(|left| !left.is_zero())
            else {
                self.decoder = Some(decoder);
                return Heard::Quiet;
            };
            // A socket the host already shut down refuses a timeout on macOS,
            // and its last frames are still there to read.
            let _ = self.stream.set_read_timeout(Some(left));
            match decoder.read_from(&mut &self.stream) {
                Ok(Progress::Frame(frame, next)) => {
                    self.decoder = Some(next);
                    self.take(frame);
                    return Heard::Frame;
                }
                Ok(Progress::More(next) | Progress::Blocked(next)) => decoder = next,
                Ok(Progress::Closed) | Err(_) => {
                    self.closed = true;
                    return Heard::Closed;
                }
            }
        }
    }

    fn take(&mut self, frame: HostFrame) {
        match frame {
            HostFrame::Output(bytes) => {
                self.output_bytes += bytes.as_slice().len();
                self.output.extend_from_slice(bytes.as_slice());
                self.mirror.process(bytes.as_slice());
            }
            HostFrame::Resync => {
                let (rows, cols) = self.mirror.screen().size();
                self.mirror = vt100::Parser::new(rows, cols, 0);
            }
            HostFrame::Snapshot(bytes) => self.snapshot.extend_from_slice(bytes.as_slice()),
            other => self.events.push_back(other),
        }
    }

    /// Reads until the mirror's screen text satisfies `ready`.
    pub fn wait_screen(&mut self, within: Duration, ready: impl Fn(&str) -> bool) -> bool {
        let deadline = Instant::now() + within;
        loop {
            if ready(&self.mirror.screen().contents()) {
                return true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            match self.pump(left) {
                Heard::Frame => {}
                Heard::Quiet | Heard::Closed => return ready(&self.mirror.screen().contents()),
            }
        }
    }

    /// Reads until `ready` holds of the output received so far.
    pub fn wait_output(&mut self, within: Duration, ready: impl Fn(&[u8]) -> bool) -> bool {
        let deadline = Instant::now() + within;
        loop {
            if ready(&self.output) {
                return true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            match self.pump(left) {
                Heard::Frame => {}
                Heard::Quiet | Heard::Closed => return ready(&self.output),
            }
        }
    }

    /// The next frame that isn't output, waiting up to `within`.
    pub fn next_event(&mut self, within: Duration) -> Option<HostFrame> {
        let deadline = Instant::now() + within;
        loop {
            if let Some(event) = self.events.pop_front() {
                return Some(event);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            match self.pump(left) {
                Heard::Frame => {}
                Heard::Quiet | Heard::Closed => return self.events.pop_front(),
            }
        }
    }

    /// Reads until `ready` holds of a frame that isn't output, and returns
    /// it. Frames before it are dropped.
    pub fn wait_event(
        &mut self,
        within: Duration,
        ready: impl Fn(&HostFrame) -> bool,
    ) -> Option<HostFrame> {
        let deadline = Instant::now() + within;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let event = self.next_event(left)?;
            if ready(&event) {
                return Some(event);
            }
        }
    }

    /// Asks who is connected, the asker included. What came before the answer
    /// is left in `events`.
    pub fn clients(&mut self) -> ClientList {
        self.send(&Command::Clients);
        let deadline = Instant::now() + WAIT;
        loop {
            let answer = self
                .events
                .iter()
                .position(|event| matches!(event, HostFrame::Clients(_)));
            if let Some(at) = answer
                && let Some(HostFrame::Clients(list)) = self.events.remove(at)
            {
                return list;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert_eq!(self.pump(left), Heard::Frame, "no listing came");
        }
    }

    /// Reads until the connection closes.
    pub fn wait_closed(&mut self, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        while !self.closed {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            self.pump(left);
        }
        true
    }

    /// Asks for a snapshot and returns what it printed as text.
    pub fn snapshot_text(&mut self, scrollback: agent_host::Scrollback) -> String {
        let bytes = self.snapshot_bytes(scrollback, agent_host::Style::Styled);
        let mut parser = vt100::Parser::new(500, self.welcome.size.cols.get(), 0);
        parser.process(&bytes);
        parser.screen().contents()
    }

    /// Asks for a snapshot and returns the bytes it printed.
    pub fn snapshot_bytes(
        &mut self,
        scrollback: agent_host::Scrollback,
        style: agent_host::Style,
    ) -> Vec<u8> {
        self.snapshot.clear();
        self.send(&Command::Snapshot { scrollback, style });
        let ended = self.wait_event(WAIT, |frame| matches!(frame, HostFrame::SnapshotEnd));
        assert!(ended.is_some(), "no snapshot came");
        self.snapshot.clone()
    }
}

/// How two screens differ, cell by cell, with the cursor and the modes that
/// change how input is encoded.
pub fn screen_differences(left: &vt100::Screen, right: &vt100::Screen) -> Vec<String> {
    fn describe(screen: &vt100::Screen) -> Vec<String> {
        let (rows, cols) = screen.size();
        let mut cells = Vec::new();
        for row in 0..rows {
            for col in 0..cols {
                let Some(cell) = screen.cell(row, col) else {
                    continue;
                };
                cells.push(format!(
                    "{row},{col} {:?} {:?} {:?} b{} i{} u{} v{} w{}{}",
                    cell.contents(),
                    cell.fgcolor(),
                    cell.bgcolor(),
                    cell.bold(),
                    cell.italic(),
                    cell.underline(),
                    cell.inverse(),
                    cell.is_wide(),
                    cell.is_wide_continuation()
                ));
            }
        }
        cells.push(format!(
            "cursor {:?} hidden {} alt {} keypad {} appcursor {} paste {} mouse {:?} {:?}",
            screen.cursor_position(),
            screen.hide_cursor(),
            screen.alternate_screen(),
            screen.application_keypad(),
            screen.application_cursor(),
            screen.bracketed_paste(),
            screen.mouse_protocol_mode(),
            screen.mouse_protocol_encoding()
        ));
        cells
    }
    let (a, b) = (describe(left), describe(right));
    let mut differences: Vec<String> = a
        .iter()
        .zip(&b)
        .filter(|(x, y)| x != y)
        .map(|(x, y)| format!("{x} | {y}"))
        .collect();
    if a.len() != b.len() {
        differences.push(format!("{} cells against {}", a.len(), b.len()));
    }
    differences
}
