use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use agent_core::names::SessionName;
use agent_core::sessions::LaunchId;
use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg};
use serde::{Deserialize, Serialize};

use crate::paths::HostFiles;

/// The command a session's pane runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostCommand {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
}

/// What a host leaves for its session: the command, so one that exited can be
/// started again from it, and which start it was. Older builds read it as the
/// command alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostRecord {
    #[serde(flatten)]
    pub command: HostCommand,
    /// `None` in a record an older build wrote. One that starts the session
    /// again from this record leaves it as it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<LaunchId>,
}

impl HostRecord {
    /// The record of a host starting now, which is unlike any other's.
    pub(crate) fn started(command: HostCommand) -> Self {
        Self {
            command,
            launch: Some(LaunchId::new(uuid::Uuid::new_v4().simple().to_string())),
        }
    }

    /// The record as last written, read without the lock, which a host
    /// holds for its life.
    pub fn read(path: &Path) -> Result<Self, RecordError> {
        let text = std::fs::read(path)?;
        if text.is_empty() {
            return Err(RecordError::Empty);
        }
        Ok(serde_json::from_slice(&text)?)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LockError {
    #[error("another host already runs this session")]
    Held,
    #[error("the session is being removed")]
    Reserved,
    #[error("there is no record of this session")]
    Missing,
    #[error("{path}: {source}")]
    Io { path: PathBuf, source: io::Error },
}

#[derive(Debug, thiserror::Error)]
pub enum RecordError {
    #[error("the record can't be read: {0}")]
    Io(#[from] io::Error),
    #[error("the record isn't valid: {0}")]
    Invalid(#[from] serde_json::Error),
    #[error("the record is empty")]
    Empty,
}

/// The exclusive `flock` a host holds on its record file for its whole life.
/// A [`Reservation`] turns its own into a shared one, which keeps hosts out
/// and lets a [`probe`] in.
/// The kernel drops it when the process dies, so a crashed host never looks
/// alive and two hosts can't run one session. The file is opened close on
/// exec, so the program the host runs doesn't inherit the lock.
pub(crate) struct HostLock {
    file: Flock<File>,
    created: bool,
}

/// Whether taking the lock may make the record file. Only a start that
/// brings its own command does, so a start that has nothing to run can't
/// leave a file that looks like a session that exited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Presence {
    CreateIfMissing,
    MustExist,
}

/// How many times taking the lock pauses to wait out a [`probe`], which holds
/// it shared for an instant. A live host holds it exclusively for its life, so
/// a real conflict is reported once these are spent.
const PROBE_PAUSES: u32 = 50;

const RETRY_EVERY: Duration = Duration::from_millis(5);

impl HostLock {
    pub(crate) fn acquire(path: &Path, presence: Presence) -> Result<Self, LockError> {
        Self::acquire_pausing(path, presence, || std::thread::sleep(RETRY_EVERY))
    }

    /// Calls `pause` between tries, [`PROBE_PAUSES`] times at most.
    fn acquire_pausing(
        path: &Path,
        presence: Presence,
        mut pause: impl FnMut(),
    ) -> Result<Self, LockError> {
        let io = |source| LockError::Io {
            path: path.to_path_buf(),
            source,
        };
        let mut options = OpenOptions::new();
        options.read(true).write(true).mode(0o600);
        let (file, created) = match presence {
            Presence::MustExist => match options.open(path) {
                Ok(file) => (file, false),
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(LockError::Missing),
                Err(e) => return Err(io(e)),
            },
            Presence::CreateIfMissing => match options.clone().create_new(true).open(path) {
                Ok(file) => (file, true),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    (options.open(path).map_err(io)?, false)
                }
                Err(e) => return Err(io(e)),
            },
        };
        let mut pauses = 0..PROBE_PAUSES;
        let mut file = file;
        loop {
            match Flock::lock(file, FlockArg::LockExclusiveNonblock) {
                // Whoever held it can have deleted the file, and a lock on
                // that keeps nobody out.
                Ok(file) if file.metadata().map_err(io)?.nlink() == 0 => {
                    return Self::acquire_pausing(path, presence, pause);
                }
                Ok(file) => return Ok(Self { file, created }),
                Err((back, Errno::EWOULDBLOCK)) if pauses.next().is_some() => {
                    file = back;
                    pause();
                }
                Err((back, errno)) => {
                    if created {
                        let _ = std::fs::remove_file(path);
                    }
                    return match errno {
                        Errno::EWOULDBLOCK => Err(kept_by(back)),
                        errno => Err(io(errno.into())),
                    };
                }
            }
        }
    }

    /// Whether taking the lock made the record file.
    pub(crate) fn created(&self) -> bool {
        self.created
    }

    /// Rewrites the record in place. A new file renamed over it would be a
    /// different inode than the one that is locked. Readers don't take the
    /// lock, so it is valid after each step.
    pub(crate) fn store(&mut self, record: &HostRecord) -> io::Result<()> {
        let json = serde_json::to_vec_pretty(record).map_err(io::Error::other)?;
        let file: &mut File = &mut self.file;
        file.seek(SeekFrom::Start(0))?;
        let mut before = Vec::new();
        file.read_to_end(&mut before)?;
        let written = overwrite(file, &before, &json);
        let left = if written.is_ok() { &json } else { &before };
        file.set_len(left.len() as u64)?;
        written
    }

    /// `None` for a record file that was never written.
    pub(crate) fn load(&mut self) -> Result<Option<HostRecord>, RecordError> {
        let file: &mut File = &mut self.file;
        file.seek(SeekFrom::Start(0))?;
        let mut text = Vec::new();
        file.read_to_end(&mut text)?;
        if text.is_empty() {
            return Ok(None);
        }
        Ok(Some(serde_json::from_slice(&text)?))
    }
}

/// Who has the lock that can't be taken on `file`. A host never shares its own.
fn kept_by(file: File) -> LockError {
    match Flock::lock(file, FlockArg::LockSharedNonblock) {
        Ok(_released_on_drop) => LockError::Reserved,
        Err(_) => LockError::Held,
    }
}

/// Writes `json` over `before`, padded so that nothing of a longer one shows
/// after it. When that fails, `before` is put back if it can be.
fn overwrite(file: &mut (impl Write + Seek), before: &[u8], json: &[u8]) -> io::Result<()> {
    let mut padded = json.to_vec();
    padded.resize(json.len().max(before.len()), b' ');
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&padded).inspect_err(|_| {
        let _ = file
            .seek(SeekFrom::Start(0))
            .and_then(|_| file.write_all(before));
    })
}

/// A dead session's record and log, held by a shared lock on the record so
/// that no host starts the session until this is dropped. Builds of any age
/// read it as dead, and the kernel lets go of it if this process dies.
pub struct Reservation {
    lock: HostLock,
    record: PathBuf,
    log: PathBuf,
}

impl Reservation {
    /// The record may have changed by the time this returns, so it is
    /// compared after it. `flock(2)` can let go of a lock while turning it
    /// into a shared one. A host that gets in then makes this fail, and the
    /// lock on the directory keeps out another reservation.
    pub fn on(files: &HostFiles, name: &SessionName) -> Result<Self, LockError> {
        let (record, log) = (files.record(name), files.log(name));
        let io = |source: io::Error| match source.kind() {
            io::ErrorKind::NotFound => LockError::Missing,
            _ => LockError::Io {
                path: files.dir().to_path_buf(),
                source,
            },
        };
        let dir = File::open(files.dir()).map_err(io)?;
        let _one_at_a_time =
            Flock::lock(dir, FlockArg::LockExclusive).map_err(|(_, errno)| io(errno.into()))?;
        let lock = HostLock::acquire(&record, Presence::MustExist)?;
        match lock.file.relock(FlockArg::LockSharedNonblock) {
            Ok(()) => Ok(Self { lock, record, log }),
            Err(Errno::EWOULDBLOCK) => Err(LockError::Held),
            Err(errno) => Err(io(errno.into())),
        }
    }

    pub fn record(&mut self) -> Result<HostRecord, RecordError> {
        self.lock.load()?.ok_or(RecordError::Empty)
    }

    /// The record goes last, since it holds the lock and lists the session.
    pub fn delete(self) -> io::Result<()> {
        for path in [&self.log, &self.record] {
            match std::fs::remove_file(path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Liveness {
    Live,
    Dead,
    /// No record, so no host was ever started under this name.
    Unrecorded,
}

/// Whether a host holds the record's lock, by taking it shared without
/// waiting and giving it straight back. A reserved session is dead.
pub fn probe(record: &Path) -> io::Result<Liveness> {
    let file = match OpenOptions::new().read(true).open(record) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Liveness::Unrecorded),
        Err(e) => return Err(e),
    };
    match Flock::lock(file, FlockArg::LockSharedNonblock) {
        Ok(_released_on_drop) => Ok(Liveness::Dead),
        Err((_, Errno::EWOULDBLOCK)) => Ok(Liveness::Live),
        Err((_, errno)) => Err(errno.into()),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn record() -> HostRecord {
        HostRecord {
            command: command(),
            launch: Some(LaunchId::new("one")),
        }
    }

    fn session_in(state: &Path) -> (HostFiles, SessionName) {
        let files = HostFiles::under(state);
        files.create_dir().expect("the host directory");
        (files, "s".parse().expect("a name"))
    }

    fn command() -> HostCommand {
        HostCommand {
            program: "sh".into(),
            args: vec!["-c".into(), "true".into()],
            cwd: "/tmp".into(),
        }
    }

    #[test]
    fn a_held_lock_is_live_and_a_released_one_is_dead() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("s.json");
        assert_eq!(probe(&path).expect("probes"), Liveness::Unrecorded);
        let lock = HostLock::acquire(&path, Presence::CreateIfMissing).expect("locks");
        assert_eq!(probe(&path).expect("probes"), Liveness::Live);
        drop(lock);
        assert_eq!(probe(&path).expect("probes"), Liveness::Dead);
    }

    #[test]
    fn a_probe_in_progress_does_not_make_a_start_look_like_a_second_host() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("s.json");
        drop(HostLock::acquire(&path, Presence::CreateIfMissing).expect("locks"));
        let probing = OpenOptions::new().read(true).open(&path).expect("opens");
        let shared = Flock::lock(probing, FlockArg::LockSharedNonblock).expect("shared");
        let mut shared = Some(shared);
        let started = HostLock::acquire_pausing(&path, Presence::MustExist, || drop(shared.take()));
        assert!(started.is_ok(), "a momentary probe is waited out");
        assert!(shared.is_none(), "the start met the probe");
    }

    #[test]
    fn a_lock_that_stays_held_is_reported_once_every_pause_is_spent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("s.json");
        let _live = HostLock::acquire(&path, Presence::CreateIfMissing).expect("locks");
        let mut paused = 0;
        let second = HostLock::acquire_pausing(&path, Presence::MustExist, || paused += 1);
        assert!(matches!(second, Err(LockError::Held)));
        assert_eq!(paused, PROBE_PAUSES);
    }

    #[test]
    fn a_reserved_record_reads_dead_and_cant_be_locked_until_it_is_let_go() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (files, name) = session_in(dir.path());
        let (path, log) = (files.record(&name), files.log(&name));
        std::fs::write(&log, b"log").expect("writes");
        let reserve = || Reservation::on(&files, &name);
        assert!(matches!(reserve(), Err(LockError::Missing)));
        let mut live = HostLock::acquire(&path, Presence::CreateIfMissing).expect("locks");
        live.store(&record()).expect("stores");
        assert!(matches!(reserve(), Err(LockError::Held)));
        drop(live);
        let mut held = reserve().expect("reserves");
        assert_eq!(held.record().expect("reads"), record());
        assert_eq!(probe(&path).expect("probes"), Liveness::Dead);
        assert!(matches!(reserve(), Err(LockError::Reserved)));
        let start = || HostLock::acquire(&path, Presence::MustExist);
        assert!(matches!(start(), Err(LockError::Reserved)));
        assert_eq!(HostRecord::read(&path).expect("reads"), record());
        drop(held);
        assert!(start().is_ok() && log.exists());
        reserve().expect("reserves").delete().expect("deletes");
        assert!(!path.exists() && !log.exists());
    }

    #[test]
    fn a_session_whose_log_cant_be_deleted_keeps_its_record() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (files, name) = session_in(dir.path());
        let path = files.record(&name);
        drop(HostLock::acquire(&path, Presence::CreateIfMissing).expect("locks"));
        std::fs::create_dir(files.log(&name)).expect("creates");
        let held = Reservation::on(&files, &name).expect("reserves");
        assert!(held.delete().is_err());
        assert!(path.exists());
    }

    #[test]
    fn a_start_that_waited_out_a_deleted_record_locks_the_one_at_the_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (files, name) = session_in(dir.path());
        let path = files.record(&name);
        for presence in [Presence::MustExist, Presence::CreateIfMissing] {
            drop(HostLock::acquire(&path, Presence::CreateIfMissing).expect("locks"));
            let mut held = Reservation::on(&files, &name).ok();
            let started = HostLock::acquire_pausing(&path, presence, || {
                if let Some(held) = held.take() {
                    held.delete().expect("deletes");
                }
            });
            match presence {
                Presence::MustExist => assert!(matches!(started, Err(LockError::Missing))),
                Presence::CreateIfMissing => {
                    let _started = started.expect("locks");
                    assert_eq!(probe(&path).expect("probes"), Liveness::Live);
                }
            }
        }
    }

    /// Fails once `room` bytes were written, until it is written from the
    /// start again.
    struct Full {
        file: Cursor<Vec<u8>>,
        room: Option<usize>,
    }

    impl Write for Full {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let wanted = bytes.len();
            let fits = self.room.map_or(wanted, |room| room.min(wanted));
            if fits == 0 {
                self.room = None;
                return Err(io::Error::other("full"));
            }
            self.room = self.room.map(|room| room - fits);
            self.file.write(&bytes[..fits])
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Seek for Full {
        fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
            self.file.seek(to)
        }
    }

    #[test]
    fn a_record_is_whole_before_it_is_cut_short_and_kept_when_its_rewrite_fails() {
        let long = serde_json::to_vec_pretty(&record()).expect("json");
        let mut short = record();
        short.command.args.clear();
        let short = serde_json::to_vec_pretty(&short).expect("json");
        for (before, new) in [(&long, &short), (&short, &long)] {
            let mut file = Full {
                file: Cursor::new(before.clone()),
                room: None,
            };
            overwrite(&mut file, before, new).expect("writes");
            let read: HostRecord = serde_json::from_slice(file.file.get_ref()).expect("valid");
            assert_eq!(serde_json::to_vec_pretty(&read).expect("json"), *new);

            let mut file = Full {
                file: Cursor::new(before.clone()),
                room: Some(new.len() - 1),
            };
            overwrite(&mut file, before, new).expect_err("no room");
            assert!(file.file.get_ref().starts_with(before));
        }
    }

    #[test]
    fn every_start_is_told_apart_and_leaves_a_record_older_builds_read() {
        #[derive(Deserialize)]
        struct Older {
            program: String,
            args: Vec<String>,
            cwd: PathBuf,
        }
        let first = HostRecord::started(command());
        assert_ne!(first.launch, HostRecord::started(command()).launch);
        let json = serde_json::to_vec_pretty(&first).expect("writes");
        let older: Older = serde_json::from_slice(&json).expect("an older build reads it");
        let read = HostCommand {
            program: older.program,
            args: older.args,
            cwd: older.cwd,
        };
        assert_eq!(read, command());
        let newer: HostRecord = serde_json::from_slice(&json).expect("reads");
        assert_eq!(newer, first);
        let before = r#"{"program":"sh","args":["-c","true"],"cwd":"/tmp"}"#;
        let before: HostRecord = serde_json::from_str(before).expect("an older record is read");
        assert_eq!((before.command, before.launch), (command(), None));
    }

    #[test]
    fn a_second_host_for_one_record_is_refused_while_the_first_lives() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("s.json");
        let _first = HostLock::acquire(&path, Presence::CreateIfMissing).expect("locks");
        assert!(matches!(
            HostLock::acquire(&path, Presence::CreateIfMissing),
            Err(LockError::Held)
        ));
    }

    #[test]
    fn the_probe_does_not_keep_the_lock_it_took() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("s.json");
        drop(HostLock::acquire(&path, Presence::CreateIfMissing).expect("locks"));
        assert_eq!(probe(&path).expect("probes"), Liveness::Dead);
        assert!(HostLock::acquire(&path, Presence::CreateIfMissing).is_ok());
    }

    #[test]
    fn a_record_is_written_in_place_and_read_back() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("s.json");
        let mut lock = HostLock::acquire(&path, Presence::CreateIfMissing).expect("locks");
        assert_eq!(lock.load().expect("loads"), None);
        lock.store(&record()).expect("stores");
        let longer = HostRecord {
            command: HostCommand {
                args: vec!["a much longer argument than before".into()],
                ..command()
            },
            ..record()
        };
        lock.store(&longer).expect("stores");
        lock.store(&record()).expect("stores");
        assert_eq!(lock.load().expect("loads"), Some(record()));
        drop(lock);
        let on_disk: HostRecord =
            serde_json::from_slice(&std::fs::read(&path).expect("reads")).expect("valid json");
        assert_eq!(on_disk, record());
    }
}

#[cfg(test)]
mod presence_tests {
    use super::*;

    #[test]
    fn a_start_with_nothing_to_run_makes_no_record() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("s.json");
        assert!(matches!(
            HostLock::acquire(&path, Presence::MustExist),
            Err(LockError::Missing)
        ));
        assert!(!path.exists());
        assert_eq!(probe(&path).expect("probes"), Liveness::Unrecorded);
    }

    #[test]
    fn a_start_refused_because_a_host_runs_leaves_its_record_alone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("s.json");
        let first = HostLock::acquire(&path, Presence::CreateIfMissing).expect("locks");
        assert!(first.created());
        assert!(matches!(
            HostLock::acquire(&path, Presence::CreateIfMissing),
            Err(LockError::Held)
        ));
        assert!(path.exists(), "the live host's record stays");
    }
}
