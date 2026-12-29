//! The native session host as a [`SessionHost`]: records and locks in the
//! state directory say what exists and what runs, a host's socket answers
//! the rest.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use agent_core::complete::bounded;
use agent_core::config::{Detach, Osc52};
use agent_core::model::{ListedSession, Running};
use agent_core::names::{HostName, NameLimit, SessionName};
use agent_core::ports::{
    Attachment, ClientControl, ClientId, Extent, HostError, Identity, Liveness, Observation,
    PaneCommand, Rendering, Reserved, SessionHost, SessionInfo, SessionStatus, Sighting, WhenDown,
    Window, WindowHandle, Word,
};
use agent_core::process::{LaunchSpec, parallel_map};
use agent_core::sentence::Sentence;
use agent_core::tenancy::DeletableSession;
use agent_host::{ClientInfo, ClientRef, Purpose, Scrollback, Style};
use agent_places::Processes;
use agent_session::{
    Control, ControlError, Creation, HostFiles, HostRecord, LockError, RecordError, Reservation,
    RuntimeDir, Starter, Timing, handover_variable, probe,
};

/// The longest session name the native host takes before the socket path
/// budget of the runtime directory is looked at.
const NAME_CAP: NonZeroUsize = NonZeroUsize::new(48).expect("nonzero");

/// How much longer than the host's own limits `kill` waits for it to let go
/// of its lock.
const KILL_SLACK: Duration = Duration::from_secs(2);

const KILL_POLL: Duration = Duration::from_millis(25);

/// How long a look for windows waits on any host. The hosts are asked at
/// once, so it bounds the whole look.
const LOOK_WITHIN: Duration = Duration::from_secs(2);

/// How long a session that can't be reached is asked again. A host holds its
/// lock for a moment before its socket is up and after it is gone.
const LOOK_GRACE: Duration = Duration::from_millis(250);

const LOOK_POLL: Duration = Duration::from_millis(25);

pub struct Native {
    state: PathBuf,
    files: HostFiles,
    runtime: RuntimeDir,
    exe: PathBuf,
    osc52: Osc52,
    detach: Detach,
    is_tui: fn(&[String]) -> bool,
    colours: Option<agent_host::Colours>,
}

impl Native {
    /// `state` is the directory `FsStore` keeps, `<XDG_STATE_HOME>/<name>`.
    /// The host processes this starts find it again by that variable, so
    /// they read the same records.
    pub fn new(
        state: PathBuf,
        runtime: RuntimeDir,
        exe: PathBuf,
        osc52: Osc52,
        detach: Detach,
        is_tui: fn(&[String]) -> bool,
    ) -> Self {
        Self {
            files: HostFiles::under(&state),
            state,
            runtime,
            exe,
            osc52,
            detach,
            is_tui,
            colours: None,
        }
    }

    /// Colours the host answers with before a client has said its own.
    #[must_use]
    pub fn with_colours(mut self, colours: Option<agent_host::Colours>) -> Self {
        self.colours = colours;
        self
    }

    fn socket(&self, name: &SessionName) -> Result<agent_session::SocketPath, HostError> {
        let runtime = self
            .runtime
            .open(Creation::Existing)
            .map_err(failed(Sentence::ending(
                "opening the runtime directory for ",
                name,
            )))?;
        runtime
            .socket(name)
            .map_err(failed(Sentence::ending("finding the socket of ", name)))
    }

    fn control(&self, name: &SessionName) -> Result<Control, HostError> {
        Control::connect(&self.socket(name)?).map_err(failed(Sentence::ending("reaching ", name)))
    }

    fn live(&self) -> Result<Vec<SessionName>, HostError> {
        Ok(recorded(self.files.dir())?
            .into_iter()
            .filter_map(|(name, liveness)| (liveness == Liveness::Live).then_some(name))
            .collect())
    }

    fn clients_of(&self, name: &SessionName) -> Result<Vec<ClientInfo>, HostError> {
        let mut control = Control::connect_within(&self.socket(name)?, LOOK_WITHIN)
            .map_err(failed(Sentence::ending("reaching ", name)))?;
        let list = control
            .clients()
            .map_err(failed(Sentence::ending("listing the clients of ", name)))?;
        Ok(list.as_slice().to_vec())
    }

    fn attach_command(&self, name: &SessionName, flags: &[&str]) -> LaunchSpec {
        LaunchSpec::new(&self.exe)
            .args(["session", "attach", name.as_str()])
            .args(flags.iter().copied())
    }

    /// Returns once `meant` doesn't run, even if another start of it does.
    fn wait_until_dead(&self, meant: &ListedSession) -> Result<(), HostError> {
        let name = &meant.name;
        let record = self.files.record(name);
        let within = Timing::default().longest_kill() + KILL_SLACK;
        let deadline = Instant::now() + within;
        loop {
            match probe(&record).map_err(failed(Sentence::ending("probing ", name)))? {
                agent_session::Liveness::Live => {
                    let now = listed(name, HostRecord::read(&record));
                    if now.identity != Identity::Unreadable && now != *meant {
                        return Ok(());
                    }
                }
                agent_session::Liveness::Dead | agent_session::Liveness::Unrecorded => {
                    return Ok(());
                }
            }
            if Instant::now() >= deadline {
                return Err(HostError::Io {
                    context: Sentence::ending("stopping ", name),
                    source: io::Error::other(format!("still running after {within:?}")),
                });
            }
            std::thread::sleep(KILL_POLL);
        }
    }

    /// Stops `meant`, and no other start that is running. One whose record
    /// can't be read isn't known to be it.
    fn stop(&self, meant: &ListedSession) -> Result<(), HostError> {
        let name = &meant.name;
        let record = self.files.record(name);
        if probe(&record).map_err(failed(Sentence::ending("probing ", name)))?
            != agent_session::Liveness::Live
        {
            return Ok(());
        }
        match self.control(name) {
            Ok(mut control) => {
                // A host writes its record before it listens, so the record
                // is of the host that was reached or of one after it.
                let now = HostRecord::read(&record)
                    .map_err(failed(Sentence::ending("stopping ", name)))?;
                if listed(name, Ok(now)) != *meant {
                    return Err(HostError::Replaced(name.clone()));
                }
                control
                    .kill()
                    .map_err(failed(Sentence::ending("stopping ", name)))?;
            }
            Err(error) => {
                if self.ended(name) {
                    return Ok(());
                }
                return Err(error);
            }
        }
        self.wait_until_dead(meant)
    }

    fn ended(&self, name: &SessionName) -> bool {
        probe(&self.files.record(name)).is_ok_and(|now| now != agent_session::Liveness::Live)
    }

    /// What a look finds of `name`, or `None` when it has ended.
    fn sighting(
        &self,
        name: &SessionName,
        processes: &Processes,
        own: Option<ClientId>,
    ) -> Option<Sighting> {
        let deadline = Instant::now() + LOOK_GRACE;
        loop {
            let windows = self.windows_of(name, processes, own);
            if windows.is_err() {
                if self.ended(name) {
                    return None;
                }
                if Instant::now() < deadline {
                    std::thread::sleep(LOOK_POLL);
                    continue;
                }
            }
            return Some(Sighting {
                session: name.clone(),
                windows,
            });
        }
    }

    fn host_command(&self, args: &[OsString]) -> Command {
        let mut command = Command::new(&self.exe);
        command
            .args(["session", "host"])
            .args(args)
            .env(agent_session::runtime_variable(), self.runtime.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        if let Some(base) = self.state.parent() {
            command.env("XDG_STATE_HOME", base);
        }
        if let Some(colours) = self.colours {
            command.env(
                agent_core::command::variable("FOREGROUND"),
                agent_session::colour_hex(colours.foreground),
            );
            command.env(
                agent_core::command::variable("BACKGROUND"),
                agent_session::colour_hex(colours.background),
            );
            if let Some(palette) = &colours.palette {
                command.env(
                    agent_core::command::variable("PALETTE"),
                    agent_session::palette_hex(palette),
                );
            }
        }
        command
    }

    /// `program` is what the session runs. Only this one says how it got on, so
    /// nothing is heard of a session that runs anything else.
    fn spawn(
        &self,
        name: &SessionName,
        program: &OsStr,
        command: Vec<OsString>,
    ) -> Result<Word, HostError> {
        let runtime = self
            .runtime
            .open(Creation::Create)
            .map_err(failed(Sentence::ending(
                "opening the runtime directory for ",
                name,
            )))?;
        runtime
            .socket(name)
            .map_err(failed(Sentence::ending("finding the socket of ", name)))?;
        self.files
            .create_dir()
            .map_err(failed("creating the host directory"))?;
        let mut args: Vec<OsString> = vec![name.as_str().into(), "--spawn".into()];
        args.extend(["--osc52".into(), self.osc52.word().into()]);
        args.extend(command);
        let starter = (program == self.exe)
            .then(|| Starter::listen(&runtime, self.files.record(name)).ok())
            .flatten();
        let mut host = self.host_command(&args);
        match &starter {
            Some(starter) => host.env(handover_variable(), starter.path()),
            None => host.env_remove(handover_variable()),
        };
        let output = host
            .output()
            .map_err(failed(Sentence::ending("starting the host of ", name)))?;
        if output.status.success() {
            return Ok(match starter {
                Some(starter) => Word::Awaited(Box::new(starter)),
                None => Word::Never,
            });
        }
        let said = String::from_utf8_lossy(&output.stderr);
        let error = HostError::Io {
            context: Sentence::ending("starting the host of ", name),
            source: io::Error::other(said.trim().to_owned()),
        };
        Err(match probe(&self.files.record(name)) {
            Ok(agent_session::Liveness::Live) => HostError::Live(name.clone()),
            _ => error,
        })
    }

    fn windows_of(
        &self,
        name: &SessionName,
        processes: &Processes,
        own: Option<ClientId>,
    ) -> Result<Vec<Window>, HostError> {
        Ok(self
            .clients_of(name)?
            .into_iter()
            .filter(|client| client.purpose == Some(Purpose::Window))
            .filter_map(|client| {
                let pid = client.pid.get();
                let lineage = processes.lineage(pid);
                let ours = own.is_some_and(|own| lineage.contains(&own.get()));
                (!ours && !processes.under_tui(&lineage, self.is_tui)).then(|| Window {
                    client: ClientId::new(pid),
                    session: name.clone(),
                    place: processes.place_of(pid),
                    handle: WindowHandle::new(client.client.get()),
                })
            })
            .collect())
    }
}

/// Every session with a record in `dir`, by whether a host holds its lock.
fn recorded(dir: &Path) -> Result<Vec<(SessionName, Liveness)>, HostError> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(failed(format!("listing {}", dir.display()))(e)),
    };
    let mut found = Vec::new();
    for entry in entries {
        let path = entry
            .map_err(failed(format!("listing {}", dir.display())))?
            .path();
        let Some(name) = record_name(&path) else {
            continue;
        };
        let liveness = match probe(&path).map_err(failed(Sentence::ending("probing ", &name)))? {
            agent_session::Liveness::Live => Liveness::Live,
            agent_session::Liveness::Dead => Liveness::Exited,
            agent_session::Liveness::Unrecorded => continue,
        };
        found.push((name, liveness));
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(found)
}

fn failed<E: std::fmt::Display>(context: impl Into<Sentence>) -> impl FnOnce(E) -> HostError {
    let context = context.into();
    move |error| HostError::Io {
        context,
        source: io::Error::other(error.to_string()),
    }
}

/// The session `name` as its record says, which is how one is listed and
/// known again.
fn listed(name: &SessionName, record: Result<HostRecord, RecordError>) -> ListedSession {
    let (cwd, identity) = match record {
        Ok(record) => (
            Some(record.command.cwd),
            record
                .launch
                .map_or(Identity::Unidentified, Identity::Start),
        ),
        Err(_) => (None, Identity::Unreadable),
    };
    ListedSession {
        name: name.clone(),
        cwd,
        identity,
    }
}

struct Held {
    name: SessionName,
    reservation: Reservation,
}

impl Reserved for Held {
    fn delete(self: Box<Self>) -> Result<(), HostError> {
        let deleted = self.reservation.delete();
        deleted.map_err(failed(Sentence::ending("forgetting ", &self.name)))
    }
}

fn record_name(path: &Path) -> Option<SessionName> {
    if path.extension()? != "json" {
        return None;
    }
    path.file_stem()?.to_str()?.parse().ok()
}

impl SessionHost for Native {
    /// The cap of 48, or what the runtime directory's socket path leaves.
    fn name_limit(&self) -> NameLimit {
        NameLimit::new(NAME_CAP.min(self.runtime.name_budget()))
    }

    fn sessions(&self) -> Result<Vec<SessionInfo>, HostError> {
        recorded(self.files.dir())?
            .into_iter()
            .map(|(name, liveness)| {
                let record = self.files.record(&name);
                let ListedSession {
                    name,
                    cwd,
                    identity,
                } = listed(&name, HostRecord::read(&record));
                let status = match liveness {
                    Liveness::Live => SessionStatus::Live { cwd },
                    Liveness::Exited => SessionStatus::Exited { cwd },
                };
                Ok(SessionInfo {
                    name,
                    status,
                    identity,
                })
            })
            .collect()
    }

    /// The records can be on a mount that hangs, so they are read on a
    /// thread that is left behind when it doesn't answer.
    fn liveness(&self, within: Duration) -> Result<Vec<(SessionName, Liveness)>, HostError> {
        let dir = self.files.dir().to_path_buf();
        bounded("reading the session records", within, move || {
            recorded(&dir)
        })
        .map_err(failed("asking which sessions are live"))?
    }

    fn attach(&self, name: &SessionName, how: Attachment, when_down: WhenDown) -> LaunchSpec {
        let spec = match when_down {
            WhenDown::Fail => self.attach_command(name, &[]),
            WhenDown::Start => {
                self.attach_command(name, &["--start", "--osc52", self.osc52.word()])
            }
        };
        match how {
            Attachment::Window => {
                let detach = self.detach.to_string();
                spec.args(["--detach-key", detach.as_str()])
            }
            Attachment::Preview => spec.args(["--as", "preview", "--detach-key", "none"]),
        }
    }

    fn observe(&self, name: &SessionName) -> Result<Observation, HostError> {
        let size = self.control(name)?.size();
        let spec = self
            .attach_command(name, &["--as", "peek", "--detach-key", "none"])
            .args(["--size".to_owned(), format!("{}x{}", size.cols, size.rows)]);
        Ok(Observation { spec, size })
    }

    fn create(&self, name: &HostName, pane: &PaneCommand) -> Result<Word, HostError> {
        let mut command = vec!["--cwd".into(), pane.cwd().into(), "--".into()];
        command.push(pane.program().into());
        command.extend(pane.args().iter().map(OsString::from));
        self.spawn(name.session(), pane.program(), command)
    }

    fn start_detached(&self, name: &SessionName) -> Result<Word, HostError> {
        let path = self.files.record(name);
        let missing = || HostError::Io {
            context: Sentence::naming("starting ", name, " detached"),
            source: io::Error::new(
                io::ErrorKind::NotFound,
                format!("no record at {}", path.display()),
            ),
        };
        match probe(&path).map_err(failed(Sentence::ending("probing ", name)))? {
            agent_session::Liveness::Live => Ok(Word::Never),
            agent_session::Liveness::Dead => {
                let record = HostRecord::read(&path).map_err(failed(Sentence::naming(
                    "starting ",
                    name,
                    " detached",
                )))?;
                match self.spawn(name, record.command.program.as_ref(), Vec::new()) {
                    Err(HostError::Live(_)) => Ok(Word::Never),
                    spawned => spawned,
                }
            }
            agent_session::Liveness::Unrecorded => Err(missing()),
        }
    }

    fn kill(&self, session: &Running) -> Result<(), HostError> {
        self.stop(session.listed())
    }

    fn reserve(&self, session: &DeletableSession) -> Result<Box<dyn Reserved + '_>, HostError> {
        let meant = session.listed();
        let name = &meant.name;
        let held = Reservation::on(&self.files, name);
        let mut reservation = held.map_err(|error| match error {
            LockError::Held | LockError::Reserved | LockError::Missing => {
                HostError::Replaced(name.clone())
            }
            error @ LockError::Io { .. } => failed(Sentence::ending("forgetting ", name))(error),
        })?;
        if listed(name, reservation.record()) != *meant {
            return Err(HostError::Replaced(name.clone()));
        }
        Ok(Box::new(Held {
            name: name.clone(),
            reservation,
        }))
    }

    fn write(&self, name: &SessionName, bytes: &[u8]) -> Result<(), HostError> {
        self.control(name)?
            .inject(bytes)
            .map_err(failed(Sentence::ending("typing into ", name)))
    }

    fn screen(
        &self,
        name: &SessionName,
        extent: Extent,
        rendering: Rendering,
    ) -> Result<String, HostError> {
        let text = self
            .control(name)?
            .snapshot(
                match extent {
                    Extent::Visible => Scrollback::Screen,
                    Extent::Scrollback => Scrollback::Full,
                },
                match rendering {
                    Rendering::Styled => Style::Styled,
                    Rendering::Plain => Style::Plain,
                },
            )
            .map_err(failed(Sentence::ending("reading the screen of ", name)))?;
        Ok(String::from_utf8_lossy(&text).into_owned())
    }

    fn clients(&self) -> Option<&dyn ClientControl> {
        Some(self)
    }

    fn own_session(&self, var: &dyn Fn(&str) -> Option<String>) -> Option<SessionName> {
        agent_session::own_session(var)
    }

    fn nesting_env(&self) -> Vec<String> {
        vec![agent_session::session_variable()]
    }
}

impl ClientControl for Native {
    fn windows(&self, own: Option<ClientId>) -> Result<Vec<Sighting>, HostError> {
        let live = self.live()?;
        if live.is_empty() {
            return Ok(Vec::new());
        }
        let processes = Processes::scan_shared();
        Ok(
            parallel_map(&live, |name| self.sighting(name, &processes, own))
                .into_iter()
                .flatten()
                .collect(),
        )
    }

    fn detach(&self, windows: &[Window]) -> Result<(), HostError> {
        let mut by_session: BTreeMap<&SessionName, Vec<(ClientId, ClientRef)>> = BTreeMap::new();
        for window in windows {
            by_session
                .entry(&window.session)
                .or_default()
                .push((window.client, ClientRef::new(window.handle.key())));
        }
        for (session, clients) in by_session {
            let Some(&(first, _)) = clients.first() else {
                continue;
            };
            let control = match self.control(session) {
                Ok(control) => control,
                Err(error) => {
                    if self.ended(session) {
                        continue;
                    }
                    return Err(error);
                }
            };
            let refs: Vec<ClientRef> = clients.iter().map(|(_, client)| *client).collect();
            control
                .detach(&refs)
                .map_err(|error: ControlError| HostError::Detach {
                    client: first,
                    reason: error.to_string(),
                })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_killed_session_whose_record_cant_be_read_for_now_is_still_waited_for() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let native = native(dir.path());
        let meant = ListedSession {
            name: "slow".parse().expect("a name"),
            cwd: Some("/".into()),
            identity: Identity::Unidentified,
        };
        let record = native.files.record(&meant.name);
        let running = std::fs::File::create(&record).expect("creates");
        running.lock().expect("locks");
        let (done, ended) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| done.send(native.wait_until_dead(&meant)));
            ended
                .recv_timeout(KILL_POLL * 5)
                .expect_err("it still runs");
            drop(running);
            ended.recv().expect("an answer").expect("it ended");
        });
    }

    #[test]
    fn a_session_that_ended_during_a_look_is_left_out_and_not_a_failure() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let native = native(dir.path());
        let ended: SessionName = "ended".parse().expect("a name");
        let record = r#"{"program":"sh","args":[],"cwd":"/"}"#;
        std::fs::write(native.files.record(&ended), record).expect("writes");
        let sighting = native.sighting(&ended, &Processes::scan_shared(), None);
        assert!(sighting.is_none(), "{sighting:?}");
    }

    fn native(dir: &Path) -> Native {
        let native = Native::new(
            dir.join("agent"),
            RuntimeDir::locate(Some(dir.join("run")), None, nix::unistd::Uid::current()),
            PathBuf::from("agent"),
            Osc52::Off,
            Detach::default(),
            |_| false,
        );
        native.files.create_dir().expect("the host directory");
        native
    }
}
