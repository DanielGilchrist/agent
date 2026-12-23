//! The raw thin client: it puts a terminal on a session. What it draws is
//! what the host sends, byte for byte, and what is typed goes to the host.

mod detach;
mod events;
mod outer;
mod tty;
mod typing;

use std::io::Write;
use std::io::{self, Read};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use agent_core::size::TermSize;
use agent_host::{
    ClientInfo, Command, ExitStatus, Frame, Greeting, Hello, HelloRefusal, HostFrame,
    PROTOCOL_VERSION, Payload, Purpose, ReadError, Role, Standing, Take, Welcome, read_frame,
    write_frame,
};

use crate::paths::SocketPath;
use crate::peer::{Foreign, Peer, PeerPolicy};

pub use detach::DetachKey;
use events::{Event, Events, Next, Stamped};
pub use outer::Outer;
pub use tty::{Console, run};
use typing::Typing;

/// Bytes of typing waiting for a host that doesn't read, past which more is
/// dropped. Typing is still scanned for the detach key, which is what lets a
/// person leave a session whose host has stopped.
const UPLINK_BYTES: usize = 16 * 1024 * 1024;

/// How long the host has to answer a `Hello`.
const GREETING_WAIT: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("connecting to the session: {0}")]
    Connect(io::Error),
    #[error("the session's host was refused: {0}")]
    Refused(String),
    #[error("the socket is served by {0}")]
    Foreign(#[from] Foreign),
    #[error("the host sent something that isn't a greeting")]
    NoGreeting,
    #[error("writing to the terminal: {0}")]
    Terminal(io::Error),
    #[error("talking to the host: {0}")]
    Host(io::Error),
}

fn refusal_text(refusal: HelloRefusal) -> String {
    match refusal {
        HelloRefusal::Version { supported } => format!(
            "this host speaks protocol {} to {} and this client {}, restart the session to upgrade its host",
            supported.min().get(),
            supported.max().get(),
            PROTOCOL_VERSION.get()
        ),
        HelloRefusal::Malformed => "its hello was malformed".into(),
        HelloRefusal::HelloTimeout => "its hello came too late".into(),
    }
}

/// How the attachment ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// The detach key, or a `Bye`.
    Detached,
    /// A signal asked this process to end.
    Terminated(i32),
    /// Another client closed this one.
    DetachedBy(ClientInfo),
    Exited(ExitStatus),
    HostGone,
}

/// What reaches the client from outside its connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum External {
    Resized(TermSize),
    /// A signal that asks the process to end, by number.
    Terminated(i32),
}

pub struct Wiring {
    pub input: Box<dyn Read + Send>,
    pub outer: Arc<Outer>,
    pub external: Receiver<External>,
}

/// What a client attaches as, before it has a terminal size to say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seat {
    Window(Take),
    Preview,
    Watch(Purpose),
}

impl Seat {
    fn role(self, size: TermSize) -> Role {
        match self {
            Self::Window(take) => Role::Window {
                take,
                size,
                colours: None,
            },
            Self::Preview => Role::Preview {
                size,
                colours: None,
            },
            Self::Watch(purpose) => Role::Watch { purpose },
        }
    }
}

pub struct Options {
    pub role: Role,
    /// `None` for an embedder that must pass every key through.
    pub detach: Option<DetachKey>,
}

/// Where the client sits, which decides what a key does. A window that was
/// told it lost the session takes it back on a key, and so does a preview. A
/// window that asked politely waits to be promoted when the owner leaves, and
/// a watcher never owns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Posture {
    Owning,
    Demoted,
    /// A preview another window displaced: it draws nothing more, since what
    /// the new owner's size makes the program repaint would show for as long
    /// as it takes the TUI to learn the agent is open elsewhere.
    Displaced,
    WaitingWindow,
    WaitingPreview,
    Watching,
}

impl Posture {
    fn at_welcome(role: Role, standing: Standing) -> Self {
        match (role, standing) {
            (_, Standing::Owner) => Self::Owning,
            (Role::Window { .. }, Standing::Watcher) => Self::WaitingWindow,
            (Role::Preview { .. }, Standing::Watcher) => Self::WaitingPreview,
            (Role::Watch { .. } | Role::Control, Standing::Watcher) | (_, Standing::Control) => {
                Self::Watching
            }
        }
    }

    fn demoted(role: Role) -> Self {
        match role {
            Role::Window { .. } => Self::Demoted,
            Role::Preview { .. } => Self::Displaced,
            Role::Watch { .. } | Role::Control => Self::Watching,
        }
    }

    fn draws(self) -> bool {
        self != Self::Displaced
    }

    fn on_typing(self) -> OnTyping {
        match self {
            Self::Owning => OnTyping::Forward,
            Self::Demoted => OnTyping::Claim,
            Self::Displaced | Self::WaitingPreview => OnTyping::ClaimAndForward,
            Self::WaitingWindow | Self::Watching => OnTyping::Ignore,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OnTyping {
    Forward,
    /// The key that takes the session back is not typed into it.
    Claim,
    ClaimAndForward,
    Ignore,
}

fn role_size(role: Role) -> Option<TermSize> {
    match role {
        Role::Window { size, .. } | Role::Preview { size, .. } => Some(size),
        Role::Watch { .. } | Role::Control => None,
    }
}

fn connect(socket: &SocketPath, role: Role) -> Result<(UnixStream, Welcome), ClientError> {
    let mut stream = UnixStream::connect(socket.as_path()).map_err(ClientError::Connect)?;
    let peer = Peer::of(&stream).map_err(ClientError::Connect)?;
    PeerPolicy::current_user().admit(peer)?;
    stream
        .set_read_timeout(Some(GREETING_WAIT))
        .map_err(ClientError::Connect)?;
    write_frame(
        &mut stream,
        &Hello {
            version: PROTOCOL_VERSION,
            role,
        },
    )
    .map_err(ClientError::Host)?;
    match read_frame::<Greeting>(&mut stream) {
        Ok(Some(Greeting::Welcome(welcome))) => {
            stream.set_read_timeout(None).map_err(ClientError::Host)?;
            Ok((stream, welcome))
        }
        Ok(Some(Greeting::Refused(refusal))) => Err(ClientError::Refused(refusal_text(refusal))),
        Ok(None) | Err(ReadError::Decode(_) | ReadError::Cut) => Err(ClientError::NoGreeting),
        Err(ReadError::Io(e)) => Err(ClientError::Host(e)),
    }
}

/// Attaches to a session and runs until it ends. The caller restores the
/// terminal afterwards ([`Outer::restore`]), so it is restored however this
/// returns.
pub fn attach(socket: &SocketPath, options: Options, wiring: Wiring) -> Result<Ended, ClientError> {
    let Options { role, detach } = options;
    let (stream, welcome) = connect(socket, role)?;
    let (events, heard) = events::channel();
    let mut host = stream.try_clone().map_err(ClientError::Host)?;
    let host_events = events.clone();
    thread::spawn(move || {
        while let Ok(Some(frame)) = read_frame::<HostFrame>(&mut host) {
            if host_events.send(Event::Host(frame)).is_err() {
                return;
            }
        }
        let _ = host_events.send(Event::HostClosed);
    });
    let Wiring {
        mut input,
        outer,
        external,
    } = wiring;
    let typed = events.clone();
    thread::spawn(move || {
        let mut buffer = [0u8; 4096];
        loop {
            match input.read(&mut buffer) {
                Ok(0) | Err(_) => {
                    let _ = typed.send(Event::InputClosed);
                    return;
                }
                Ok(n) => {
                    if typed.send(Event::Input(buffer[..n].to_vec())).is_err() {
                        return;
                    }
                }
            }
        }
    });
    let outside = events.clone();
    let outside_events = events;
    thread::spawn(move || {
        for happened in external {
            if outside.send(Event::External(happened)).is_err() {
                return;
            }
        }
    });

    let uplink = Uplink::start(
        stream.try_clone().map_err(ClientError::Host)?,
        outside_events,
    );
    let mut client = Client {
        stream,
        uplink,
        role,
        posture: Posture::at_welcome(role, welcome.standing),
        size: role_size(role).unwrap_or(welcome.size),
        typing: Typing::new(detach),
        outer,
    };
    let ended = client.run(&heard);
    let _ = client.stream.shutdown(std::net::Shutdown::Both);
    ended
}

/// Writes to the host on a thread of its own, so a host that has stopped
/// reading stops only that thread, and the client still sees the detach key
/// and signals.
struct Uplink {
    queue: Sender<Vec<u8>>,
    queued: Arc<AtomicUsize>,
}

impl Uplink {
    fn start(mut stream: UnixStream, events: Events) -> Self {
        let (queue, writing) = mpsc::channel::<Vec<u8>>();
        let queued = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&queued);
        thread::spawn(move || {
            for bytes in writing {
                if stream.write_all(&bytes).is_err() {
                    let _ = events.send(Event::HostClosed);
                    return;
                }
                counted.fetch_sub(bytes.len(), Ordering::AcqRel);
            }
        });
        Self { queue, queued }
    }

    /// Typing is dropped once [`UPLINK_BYTES`] wait. A command is a few bytes
    /// and always queues.
    fn typing(&self, command: &Command) {
        self.push(command, UPLINK_BYTES);
    }

    fn command(&self, command: &Command) {
        self.push(command, usize::MAX);
    }

    fn push(&self, command: &Command, cap: usize) {
        let bytes = command.encode();
        if self
            .queued
            .load(Ordering::Acquire)
            .saturating_add(bytes.len())
            > cap
        {
            return;
        }
        self.queued.fetch_add(bytes.len(), Ordering::AcqRel);
        let _ = self.queue.send(bytes);
    }
}

struct Client {
    stream: UnixStream,
    uplink: Uplink,
    role: Role,
    posture: Posture,
    size: TermSize,
    typing: Typing,
    outer: Arc<Outer>,
}

impl Client {
    fn run(&mut self, queue: &Receiver<Stamped>) -> Result<Ended, ClientError> {
        loop {
            if let Some(ended) = self.step(queue, Instant::now())? {
                return Ok(ended);
            }
        }
    }

    fn step(
        &mut self,
        queue: &Receiver<Stamped>,
        now: Instant,
    ) -> Result<Option<Ended>, ClientError> {
        match Next::of(&mut self.typing, queue, now) {
            Next::Due(due) => {
                self.typed(&due);
                Ok(None)
            }
            Next::Heard { due, heard } => {
                self.typed(&due);
                self.handle(heard)
            }
            Next::Closed => Ok(Some(Ended::HostGone)),
        }
    }

    fn handle(&mut self, Stamped { at, event }: Stamped) -> Result<Option<Ended>, ClientError> {
        match event {
            Event::Input(bytes) => {
                let scanned = self.typing.feed(&bytes, at);
                self.typed(&scanned.forward);
                if scanned.detach {
                    self.send(&Command::Bye);
                    return Ok(Some(Ended::Detached));
                }
            }
            Event::InputClosed => {}
            Event::External(External::Resized(size)) => {
                self.size = size;
                if self.posture == Posture::Owning {
                    self.send(&Command::Resize(size));
                }
            }
            Event::External(External::Terminated(signal)) => {
                return Ok(Some(Ended::Terminated(signal)));
            }
            Event::Host(frame) => return self.host(frame),
            Event::HostClosed => return Ok(Some(Ended::HostGone)),
        }
        Ok(None)
    }

    fn host(&mut self, frame: HostFrame) -> Result<Option<Ended>, ClientError> {
        match frame {
            HostFrame::Output(_) | HostFrame::Resync if !self.posture.draws() => {}
            HostFrame::Output(bytes) => self
                .outer
                .show(bytes.as_slice())
                .map_err(ClientError::Terminal)?,
            HostFrame::Resync => self
                .outer
                .show(b"\x1b[0m\x1b[2J\x1b[H")
                .map_err(ClientError::Terminal)?,
            HostFrame::Promoted => {
                self.posture = Posture::Owning;
                self.send(&Command::Resize(self.size));
            }
            HostFrame::Demoted { .. } => self.posture = Posture::demoted(self.role),
            HostFrame::Detached { by } => return Ok(Some(Ended::DetachedBy(by))),
            HostFrame::Exited(status) => return Ok(Some(Ended::Exited(status))),
            HostFrame::Snapshot(_)
            | HostFrame::SnapshotEnd
            | HostFrame::Clients(_)
            | HostFrame::Forbidden { .. } => {}
        }
        Ok(None)
    }

    fn typed(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        match self.posture.on_typing() {
            OnTyping::Forward => self.input(bytes),
            OnTyping::Claim => {
                self.send(&Command::Claim(self.size));
                self.posture = Posture::Owning;
            }
            OnTyping::ClaimAndForward => {
                self.send(&Command::Claim(self.size));
                self.input(bytes);
            }
            OnTyping::Ignore => {}
        }
    }

    fn input(&self, bytes: &[u8]) {
        for chunk in Payload::split(bytes) {
            self.uplink.typing(&Command::Input(chunk));
        }
    }

    fn send(&self, command: &Command) {
        self.uplink.command(command);
    }
}

#[cfg(test)]
mod tests {
    use super::typing::{HELD_KEY_WAIT, PASTE_WINDOW};
    use super::*;
    use crate::testing::size;

    fn window(take: Take) -> Role {
        Role::Window {
            take,
            size: size(1, 1),
            colours: None,
        }
    }

    #[test]
    fn a_watching_window_or_preview_waits_and_only_a_demoted_window_is_demoted() {
        let polite = Posture::at_welcome(window(Take::Politely), Standing::Watcher);
        assert_eq!(polite, Posture::WaitingWindow);
        assert_eq!(Posture::demoted(window(Take::Over)), Posture::Demoted);
        let preview = Role::Preview {
            size: size(1, 1),
            colours: None,
        };
        assert_eq!(
            Posture::at_welcome(preview, Standing::Watcher),
            Posture::WaitingPreview
        );
        assert_eq!(Posture::demoted(preview), Posture::Displaced);
        assert!(!Posture::Displaced.draws());
        assert!(Posture::WaitingPreview.draws());
        let watch = Role::Watch {
            purpose: Purpose::Window,
        };
        assert_eq!(
            Posture::at_welcome(watch, Standing::Watcher),
            Posture::Watching
        );
        assert_eq!(
            Posture::at_welcome(Role::Control, Standing::Control),
            Posture::Watching
        );
        assert_eq!(
            Posture::at_welcome(window(Take::Over), Standing::Owner),
            Posture::Owning
        );
    }

    #[test]
    fn what_typing_does_follows_from_where_the_client_sits() {
        for (posture, expected) in [
            (Posture::Owning, OnTyping::Forward),
            (Posture::Demoted, OnTyping::Claim),
            (Posture::Displaced, OnTyping::ClaimAndForward),
            (Posture::WaitingWindow, OnTyping::Ignore),
            (Posture::WaitingPreview, OnTyping::ClaimAndForward),
            (Posture::Watching, OnTyping::Ignore),
        ] {
            assert_eq!(posture.on_typing(), expected, "{posture:?}");
        }
    }

    const INSTANT: Duration = Duration::from_nanos(1);
    const SLOW_DRAW: Duration = Duration::from_secs(3600);

    /// A client that owns its session, with what it sends kept in `sent`. Its
    /// events are read from `t0`, which is far from the real time so that
    /// reading the real clock shows.
    struct Bench {
        client: Client,
        events: Events,
        queue: Receiver<Stamped>,
        sent: Receiver<Vec<u8>>,
        t0: Instant,
    }

    impl Bench {
        fn new() -> Self {
            let (stream, _) = UnixStream::pair().expect("a pair");
            let (events, queue) = events::channel();
            let (uplink, sent) = mpsc::channel();
            let role = window(Take::Over);
            Self {
                client: Client {
                    stream,
                    uplink: Uplink {
                        queue: uplink,
                        queued: Arc::default(),
                    },
                    role,
                    posture: Posture::at_welcome(role, Standing::Owner),
                    size: size(1, 1),
                    typing: Typing::new(Some(DetachKey::standard())),
                    outer: Arc::new(Outer::new(io::sink())),
                },
                events,
                queue,
                sent,
                t0: Instant::now() + SLOW_DRAW,
            }
        }

        fn typed(&self, after: Duration, bytes: &[u8]) {
            self.events
                .send_read_at(self.t0 + after, Event::Input(bytes.to_vec()));
        }

        fn heard(&self, after: Duration, frame: HostFrame) {
            self.events
                .send_read_at(self.t0 + after, Event::Host(frame));
        }

        fn step(&mut self, now: Duration) -> Option<Ended> {
            self.client
                .step(&self.queue, self.t0 + now)
                .expect("a terminal that takes everything")
        }

        fn sent(&self) -> Vec<u8> {
            self.sent.try_iter().flatten().collect()
        }
    }

    fn input(bytes: &[u8]) -> Vec<u8> {
        Payload::split(bytes)
            .flat_map(|chunk| Command::Input(chunk).encode())
            .collect()
    }

    #[test]
    fn a_detach_key_whose_halves_were_read_within_the_wait_detaches_after_a_slow_draw() {
        let mut bench = Bench::new();
        bench.typed(Duration::ZERO, b"\x1b[9");
        bench.heard(INSTANT, HostFrame::Resync);
        bench.typed(HELD_KEY_WAIT.saturating_sub(INSTANT), b"2;5u");
        assert_eq!(bench.step(Duration::ZERO), None);
        assert_eq!(bench.step(Duration::ZERO), None);
        assert_eq!(bench.step(SLOW_DRAW), Some(Ended::Detached));
        assert_eq!(bench.sent(), Command::Bye.encode());
    }

    #[test]
    fn a_paste_whose_start_was_read_within_the_wait_keeps_the_detach_key_as_text_after_a_slow_draw()
    {
        let mut bench = Bench::new();
        bench.typed(Duration::ZERO, b"\x1b[20");
        bench.heard(INSTANT, HostFrame::Resync);
        bench.typed(HELD_KEY_WAIT.saturating_sub(INSTANT), b"0~a\x1cb");
        assert_eq!(bench.step(Duration::ZERO), None);
        assert_eq!(bench.step(Duration::ZERO), None);
        assert_eq!(bench.step(SLOW_DRAW), None);
        assert_eq!(bench.sent(), input(b"\x1b[200~a\x1cb"));
    }

    #[test]
    fn halves_read_further_apart_than_the_wait_are_typed_in_order_and_do_not_detach() {
        let mut bench = Bench::new();
        bench.typed(Duration::ZERO, b"\x1b[9");
        bench.typed(HELD_KEY_WAIT, b"2;5u");
        assert_eq!(bench.step(SLOW_DRAW), None);
        assert_eq!(bench.step(SLOW_DRAW), None);
        assert_eq!(bench.sent(), [input(b"\x1b[9"), input(b"2;5u")].concat());
    }

    #[test]
    fn a_held_escape_is_typed_before_the_first_event_read_at_its_deadline_with_output_queued() {
        let mut bench = Bench::new();
        bench.typed(Duration::ZERO, b"\x1b");
        bench.heard(HELD_KEY_WAIT, HostFrame::Promoted);
        bench.heard(HELD_KEY_WAIT, HostFrame::Resync);
        bench.step(Duration::ZERO);
        assert_eq!(bench.sent(), b"");
        bench.step(Duration::ZERO);
        let resize = Command::Resize(size(1, 1)).encode();
        assert_eq!(bench.sent(), [input(b"\x1b"), resize].concat());
    }

    #[test]
    fn output_read_while_a_key_is_held_leaves_its_deadline_where_it_was() {
        let mut bench = Bench::new();
        bench.typed(Duration::ZERO, b"\x1b");
        bench.step(Duration::ZERO);
        let deadline = bench.t0 + HELD_KEY_WAIT;
        for read in 1..=3 {
            bench.heard(INSTANT * read, HostFrame::Resync);
            bench.step(SLOW_DRAW);
            assert_eq!(bench.client.typing.deadline(), Some(deadline));
        }
        assert_eq!(bench.sent(), b"");
        bench.step(HELD_KEY_WAIT);
        assert_eq!(bench.sent(), input(b"\x1b"));
    }

    #[test]
    fn a_paste_past_its_window_is_given_up_before_a_key_read_then() {
        let mut bench = Bench::new();
        bench.typed(Duration::ZERO, b"\x1b[200~never ended");
        bench.typed(PASTE_WINDOW, b"\x1c");
        assert_eq!(bench.step(Duration::ZERO), None);
        assert_eq!(bench.step(Duration::ZERO), Some(Ended::Detached));
    }
}
