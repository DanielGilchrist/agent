use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use agent_core::command;
use agent_core::ports::Handover;
use agent_core::sessions::{Began, Reason};
use nix::errno::Errno;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use tempfile::NamedTempFile;

use crate::paths::Runtime;
use crate::record::{Liveness, probe};

/// The name is no longer than `a.sock`, so it fits `sockaddr_un` wherever a
/// session's socket does, and doesn't end like one.
const PREFIX: &str = ".";
const RANDOM: usize = 5;

/// How often the session's host is looked at while waiting for it.
const HOST_CHECK: Duration = Duration::from_millis(50);

/// Longer than any starter listens, so an older socket is one whose starter was
/// killed.
const LEFT_BEHIND: Duration = Duration::from_secs(60);

const HANDING_OVER: u8 = b'H';
const FAILED: u8 = b'E';

/// `AGENT_HANDOVER`, or its equivalent for an install under another name. It
/// holds the socket a [`Starter`] listens on.
pub fn handover_variable() -> String {
    command::variable("HANDOVER")
}

/// The side that starts a session. The program in it connects as it begins,
/// says what it is about to do, and closes the connection by being replaced,
/// so the end of the connection is the exec itself.
#[derive(Debug)]
pub struct Starter {
    socket: NamedTempFile<UnixListener>,
    /// Locked by the session's host for as long as it runs.
    record: PathBuf,
}

/// Why nothing was heard.
enum Unheard {
    HostEnded,
    /// The time ran out, or the socket couldn't be read.
    Lost,
}

impl From<io::Error> for Unheard {
    fn from(_: io::Error) -> Self {
        Self::Lost
    }
}

impl Starter {
    /// `record` is the record of the session about to be started. Its host has
    /// to hold it by the time this is waited on.
    pub fn listen(runtime: &Runtime, record: PathBuf) -> io::Result<Self> {
        remove_left_behind(runtime.path(), SystemTime::now());
        let socket = tempfile::Builder::new()
            .prefix(PREFIX)
            .rand_bytes(RANDOM)
            .make_in(runtime.path(), |path| UnixListener::bind(path))?;
        socket.as_file().set_nonblocking(true)?;
        Ok(Self { socket, record })
    }

    pub fn path(&self) -> &Path {
        self.socket.path()
    }

    /// The host is looked at before the socket is, so a program that connected
    /// before its host ended is still heard.
    fn accept(&self, until: Instant) -> Result<UnixStream, Unheard> {
        loop {
            let ended = host_ended(&self.record);
            let look = if ended {
                Instant::now()
            } else {
                until.min(Instant::now() + HOST_CHECK)
            };
            match readable(self.socket.as_file(), look) {
                Ok(()) => match self.socket.as_file().accept() {
                    Ok((stream, _)) => return Ok(stream),
                    Err(e) if passing(&e) => {}
                    Err(e) => return Err(e.into()),
                },
                Err(e) if e.kind() == io::ErrorKind::TimedOut => {
                    if ended {
                        return Err(Unheard::HostEnded);
                    }
                    if look == until {
                        return Err(Unheard::Lost);
                    }
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

    fn hear(self, until: Instant) -> Result<Vec<u8>, Unheard> {
        let mut stream = self.accept(until)?;
        stream.set_nonblocking(true)?;
        let mut heard = Vec::new();
        let mut chunk = [0; 1024];
        loop {
            match read(&mut stream, &mut chunk, until)? {
                0 => return Ok(heard),
                n => heard.extend_from_slice(&chunk[..n]),
            }
        }
    }

    /// A host outlives its program for a moment. A failure is told once it has
    /// ended too, so whoever hears of it can start the session again. Calls
    /// `pause` between looks at it.
    fn wait_pausing(self, within: Duration, mut pause: impl FnMut()) -> Began {
        let until = Instant::now() + within;
        let record = self.record.clone();
        let began = match self.hear(until) {
            Ok(heard) => began(&heard),
            Err(Unheard::HostEnded) => Began::Failed(Reason::said("")),
            Err(Unheard::Lost) => Began::Unknown,
        };
        if matches!(began, Began::Failed(_)) {
            while !host_ended(&record) && Instant::now() < until {
                pause();
            }
        }
        began
    }
}

impl Handover for Starter {
    fn wait(self: Box<Self>, within: Duration) -> Began {
        self.wait_pausing(within, || thread::sleep(HOST_CHECK))
    }
}

fn host_ended(record: &Path) -> bool {
    matches!(probe(record), Ok(Liveness::Dead | Liveness::Unrecorded))
}

fn began(heard: &[u8]) -> Began {
    match heard {
        [HANDING_OVER] => Began::HandedOver,
        [HANDING_OVER, FAILED, reason @ ..] | [FAILED, reason @ ..] => {
            Began::Failed(Reason::said(&String::from_utf8_lossy(reason)))
        }
        _ => Began::Failed(Reason::said("")),
    }
}

/// Removes the sockets of starters that were killed. A session's socket has a
/// dot where a starter's has only letters and digits.
fn remove_left_behind(dir: &Path, now: SystemTime) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let a_starters = entry.file_name().to_str().is_some_and(|name| {
            name.strip_prefix(PREFIX).is_some_and(|random| {
                random.len() == RANDOM && random.bytes().all(|b| b.is_ascii_alphanumeric())
            })
        });
        let old_socket = entry.metadata().is_ok_and(|meta| {
            meta.file_type().is_socket()
                && meta
                    .modified()
                    .is_ok_and(|at| now.duration_since(at).is_ok_and(|age| age > LEFT_BEHIND))
        });
        if a_starters && old_socket {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn read(stream: &mut UnixStream, into: &mut [u8], until: Instant) -> io::Result<usize> {
    loop {
        readable(stream, until)?;
        match stream.read(into) {
            Err(e) if passing(&e) => {}
            read => return read,
        }
    }
}

fn passing(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted | io::ErrorKind::ConnectionAborted
    )
}

fn readable(file: &impl AsFd, until: Instant) -> io::Result<()> {
    loop {
        let left = until.saturating_duration_since(Instant::now());
        let timeout = PollTimeout::try_from(left).unwrap_or(PollTimeout::MAX);
        match poll(&mut [PollFd::new(file.as_fd(), PollFlags::POLLIN)], timeout) {
            Ok(0) if left.is_zero() => return Err(io::ErrorKind::TimedOut.into()),
            Ok(0) | Err(Errno::EINTR) => {}
            Ok(_) => return Ok(()),
            Err(e) => return Err(e.into()),
        }
    }
}

/// The side of the program in the session, which is about to be replaced by
/// another. Nothing it does fails or waits: whoever started it may have
/// stopped listening, or never have listened.
pub struct Started(Option<UnixStream>);

impl Started {
    pub fn from_env() -> Self {
        Self::by(std::env::var_os(handover_variable()).map(PathBuf::from))
    }

    fn by(starter: Option<PathBuf>) -> Self {
        Self(starter.and_then(|path| {
            let stream = UnixStream::connect(path).ok()?;
            stream.set_nonblocking(true).ok()?;
            Some(stream)
        }))
    }

    /// Said right before the exec. Until then an ended connection means the
    /// program died.
    pub fn handing_over(&mut self) {
        self.say(&[HANDING_OVER]);
    }

    pub fn failed(&mut self, reason: &str) {
        self.say(&[&[FAILED], reason.as_bytes()].concat());
    }

    fn say(&mut self, words: &[u8]) {
        if let Some(stream) = &mut self.0 {
            let _ = stream.write_all(words);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::Shutdown;

    use super::*;
    use crate::record::{HostLock, Presence};
    use crate::testing::{NEVER, Sandbox, WAIT, session};

    struct Session {
        sandbox: Sandbox,
        host: HostLock,
    }

    impl Session {
        fn new() -> Self {
            let sandbox = Sandbox::new();
            sandbox.files.create_dir().expect("creates");
            let record = sandbox.files.record(&session("fix"));
            let host = HostLock::acquire(&record, Presence::CreateIfMissing).expect("locks");
            Self { sandbox, host }
        }

        fn starter(&self) -> Starter {
            let record = self.sandbox.files.record(&session("fix"));
            Starter::listen(&self.sandbox.runtime, record).expect("listens")
        }

        fn started(&self) -> (Starter, Started) {
            let starter = self.starter();
            let started = Started::by(Some(starter.path().to_path_buf()));
            (starter, started)
        }
    }

    fn hear(starter: Starter, within: Duration) -> Began {
        Box::new(starter).wait(within)
    }

    fn failed(reason: &str) -> Began {
        Began::Failed(Reason::said(reason))
    }

    /// Ends the connection as an exec does. Closing it isn't enough: a child
    /// another test is starting may hold a copy.
    fn ends(started: &Started) {
        let stream = started.0.as_ref().expect("is connected");
        stream.shutdown(Shutdown::Both).expect("ends");
    }

    #[test]
    fn a_connection_that_closes_after_the_handover_was_announced_is_one() {
        let session = Session::new();
        let (starter, mut started) = session.started();
        started.handing_over();
        ends(&started);
        assert_eq!(hear(starter, NEVER), Began::HandedOver);
    }

    #[test]
    fn an_announced_handover_is_not_one_while_the_connection_is_open() {
        let session = Session::new();
        let (starter, mut started) = session.started();
        started.handing_over();
        assert_eq!(hear(starter, Duration::ZERO), Began::Unknown);
    }

    /// What is heard once the program has said its part and its host ended.
    fn told(say: impl FnOnce(&mut Started)) -> Began {
        let session = Session::new();
        let (starter, mut started) = session.started();
        say(&mut started);
        ends(&started);
        drop(session.host);
        hear(starter, NEVER)
    }

    #[test]
    fn a_failure_brings_its_reason_whether_or_not_the_handover_was_announced() {
        let before = told(|started| started.failed("no such\nconversation"));
        assert_eq!(before, failed("no such\nconversation"));
        let at = told(|started| {
            started.handing_over();
            started.failed("not found");
        });
        assert_eq!(at, failed("not found"));
    }

    #[test]
    fn a_failure_is_told_only_once_the_host_has_ended() {
        let session = Session::new();
        let (starter, mut started) = session.started();
        started.failed("not found");
        ends(&started);
        let mut host = Some(session.host);
        let told = starter.wait_pausing(NEVER, || drop(host.take()));
        assert_eq!(told, failed("not found"));
        assert!(host.is_none(), "it was told while the host still ran");
    }

    #[test]
    fn a_program_that_ends_without_a_word_or_a_reason_died() {
        assert_eq!(told(|_| ()), failed(""));
        assert_eq!(told(|started| started.failed("")), failed(""));
    }

    #[test]
    fn a_program_that_never_connects_is_waited_for_only_so_long() {
        let session = Session::new();
        assert_eq!(hear(session.starter(), Duration::ZERO), Began::Unknown);
    }

    #[test]
    fn a_host_that_ends_before_its_program_connects_ends_the_wait() {
        let session = Session::new();
        let starter = session.starter();
        drop(session.host);
        assert_eq!(hear(starter, WAIT), failed(""));
    }

    #[test]
    fn the_socket_is_gone_once_its_program_has_connected() {
        let session = Session::new();
        let (starter, _started) = session.started();
        let path = starter.path().to_path_buf();
        assert_eq!(hear(starter, Duration::ZERO), Began::Unknown);
        assert!(!path.exists());
    }

    #[test]
    fn a_program_whose_starter_is_gone_carries_on_and_no_socket_is_left() {
        let session = Session::new();
        let (starter, mut started) = session.started();
        let path = starter.path().to_path_buf();
        drop(starter);
        assert!(!path.exists());
        started.handing_over();
        started.failed("nobody listens");
        Started::by(Some(path)).handing_over();
        Started::by(None).handing_over();
    }

    #[test]
    fn only_an_old_starters_socket_is_removed() {
        let session = Session::new();
        let dir = session.sandbox.runtime.path().to_path_buf();
        let starters = dir.join(".Kill3");
        let others =
            ["a.sock", "..sock", ".a.sock", "abcdef", ".longer"].map(|name| dir.join(name));
        for path in others.iter().chain([&starters]) {
            UnixListener::bind(path).expect("binds");
        }
        let file = dir.join(".file1");
        std::fs::write(&file, "").expect("writes");
        let now = SystemTime::now();
        remove_left_behind(&dir, now);
        assert!(starters.exists(), "its starter may still be listening");
        remove_left_behind(&dir, now + LEFT_BEHIND * 2);
        assert!(!starters.exists());
        for left in others.iter().chain([&file]) {
            assert!(left.exists(), "{}", left.display());
        }
    }

    #[test]
    fn the_socket_fits_where_the_shortest_session_socket_does() {
        let session = Session::new();
        let starter = session.starter();
        let shortest = session.sandbox.socket(&crate::testing::session("a"));
        assert!(starter.path().as_os_str().len() <= shortest.as_path().as_os_str().len());
        assert_ne!(starter.path().extension(), shortest.as_path().extension());
    }
}
