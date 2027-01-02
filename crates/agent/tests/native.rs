//! The `Native` adapter against real hosts started by the built `agent`.
//! Every run has a scratch runtime and state directory under `/tmp`.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Mutex;

use agent_core::config::Osc52;
use agent_core::model::Running;
use agent_core::names::SessionName;
use agent_core::ports::{ClientControl, HostError, SessionHost};
use agent_core::sessions::{
    ClientId, Identity, Liveness, PaneCommand, Place, SessionInfo, SessionStatus, WhenDown, Window,
    WindowHandle, Word,
};
use agent_core::tenancy::DeletableSession;
use agent_host::{HostFrame, Role, Take};
use agent_native::Native;
use agent_session::testing::{Conn, WAIT, eventually, size};
use agent_session::{Creation, HostFiles, RuntimeDir};
use nix::unistd::Uid;

mod support;

const AGENT: &str = env!("CARGO_BIN_EXE_agent");

const ECHO: &str = "printf READY; while read line; do printf 'got:%s;' \"$line\"; done";

fn name(text: &str) -> SessionName {
    text.parse().expect("a session name")
}

struct Fixture {
    dir: tempfile::TempDir,
    native: Native,
    started: Mutex<Vec<SessionName>>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let started = self.started.lock().map(|s| s.clone()).unwrap_or_default();
        for session in started {
            if let Some(listed) = self.listed(&session) {
                let _ = self.native.kill(&Running::for_testing((&listed).into()));
            }
        }
    }
}

fn native_in(dir: &tempfile::TempDir, exe: PathBuf) -> Native {
    Native::new(
        dir.path().join("s/agent"),
        RuntimeDir::locate(Some(dir.path().join("r")), None, Uid::current()),
        exe,
        Osc52::Off,
        agent_core::config::Detach::default(),
        |_| false,
    )
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("n")
            .tempdir_in("/tmp")
            .expect("a temp dir");
        let native = native_in(&dir, PathBuf::from(AGENT));
        Self {
            dir,
            native,
            started: Mutex::new(Vec::new()),
        }
    }

    fn files(&self) -> HostFiles {
        HostFiles::under(&self.dir.path().join("s/agent"))
    }

    fn socket(&self, session: &SessionName) -> agent_session::SocketPath {
        RuntimeDir::locate(Some(self.dir.path().join("r")), None, Uid::current())
            .open(Creation::Existing)
            .expect("a runtime directory")
            .socket(session)
            .expect("a socket path")
    }

    fn pane(&self, script: &str) -> PaneCommand {
        agent_core::testing::pane("sh", &["-c", script], self.dir.path())
    }

    fn create(&self, session: &str, script: &str) {
        let session = name(session);
        self.started.lock().expect("lock").push(session.clone());
        let admitted = self
            .native
            .name_limit()
            .admit(session)
            .expect("within the limit");
        let created = self.native.create(&admitted, &self.pane(script));
        assert!(matches!(created, Ok(Word::Never)), "{created:?}");
    }

    fn listed(&self, session: &SessionName) -> Option<SessionInfo> {
        let listed = self.native.sessions().expect("lists");
        listed.into_iter().find(|listed| &listed.name == session)
    }

    fn try_kill(&self, session: &SessionName) -> Result<(), HostError> {
        let listed = self.listed(session).expect("listed");
        self.native.kill(&Running::for_testing((&listed).into()))
    }

    fn delete(&self, session: &SessionInfo) -> Result<(), HostError> {
        let session = DeletableSession::for_testing(session.into());
        self.native.reserve(&session)?.delete()
    }

    fn liveness(&self, session: &SessionName) -> Option<Liveness> {
        self.native
            .liveness(WAIT)
            .expect("lists")
            .into_iter()
            .find_map(|(listed, liveness)| (&listed == session).then_some(liveness))
    }

    /// What a look finds of `session`, which has to answer.
    fn windows_of(&self, session: &SessionName, own: Option<ClientId>) -> Vec<Window> {
        self.native
            .windows(own)
            .expect("looks")
            .into_iter()
            .find(|sighting| &sighting.session == session)
            .expect("a running session")
            .windows
            .expect("the session answers")
    }

    /// The same sessions seen by a program that looks for their sockets in
    /// another runtime directory, `at`.
    fn looking_in(&self, at: PathBuf) -> Native {
        Native::new(
            self.dir.path().join("s/agent"),
            RuntimeDir::locate(Some(at), None, Uid::current()),
            PathBuf::from(AGENT),
            Osc52::Off,
            agent_core::config::Detach::default(),
            |_| false,
        )
    }

    fn screen_shows(&self, session: &SessionName, text: &str) -> bool {
        eventually(WAIT, || {
            self.native
                .screen(
                    session,
                    agent_core::sessions::Extent::Visible,
                    agent_core::sessions::Rendering::Styled,
                )
                .is_ok_and(|screen| screen.contains(text))
        })
    }

    fn kill(&self, session: &SessionName) {
        self.try_kill(session).expect("kills");
    }
}

#[test]
fn a_created_session_lists_live_where_it_runs_and_shows_what_it_printed() {
    let f = Fixture::new();
    f.create("fresh", ECHO);
    let fresh = name("fresh");
    assert_eq!(f.liveness(&fresh), Some(Liveness::Live));
    let listed = f.native.sessions().expect("lists");
    assert_eq!(listed.len(), 1);
    assert_eq!(
        listed[0].status,
        SessionStatus::Live {
            cwd: Some(f.dir.path().to_path_buf())
        }
    );
    assert!(f.screen_shows(&fresh, "READY"));
}

#[test]
fn typing_into_a_session_reaches_its_program() {
    let f = Fixture::new();
    f.create("typed", ECHO);
    let typed = name("typed");
    assert!(f.screen_shows(&typed, "READY"));
    f.native.write(&typed, b"hello\n").expect("writes");
    assert!(f.screen_shows(&typed, "got:hello;"));
    let big = "x".repeat(agent_host::MAX_PAYLOAD);
    f.native
        .write(&typed, format!("{big}\n").as_bytes())
        .expect("writes more than a frame holds");
}

#[test]
fn a_thirty_byte_name_creates_lists_and_runs() {
    let f = Fixture::new();
    let long = "a-native-session-name-of-thirty";
    f.create(long, ECHO);
    let listed = f.native.sessions().expect("lists");
    assert_eq!(listed[0].name.as_str(), long);
    assert!(f.screen_shows(&name(long), "READY"));
}

#[test]
fn only_windows_are_listed_and_closing_one_tells_it_and_leaves_a_preview_of_its_process_alone() {
    let f = Fixture::new();
    f.create("shown", ECHO);
    let shown = name("shown");
    assert!(f.screen_shows(&shown, "READY"));
    let socket = f.socket(&shown);
    let mut window = Conn::open(
        &socket,
        Role::Window {
            take: Take::Over,
            size: size(24, 80),
            colours: None,
        },
    )
    .expect("a window");
    let mut preview = Conn::open(
        &socket,
        Role::Preview {
            size: size(24, 80),
            colours: None,
        },
    )
    .expect("a preview");
    let _phone = Conn::open(
        &socket,
        Role::Watch {
            purpose: agent_host::Purpose::Watch,
        },
    )
    .expect("a watcher");
    let windows = f.windows_of(&shown, None);
    assert_eq!(windows.len(), 1, "a watcher is no window: {windows:?}");
    assert_eq!(windows[0].session, shown);
    assert_eq!(windows[0].client.get(), std::process::id());
    assert!(
        f.windows_of(&shown, Some(ClientId::new(std::process::id())))
            .is_empty(),
        "the caller's own client is not another window"
    );
    f.native.detach(&windows).expect("detaches");
    assert!(
        window
            .wait_event(WAIT, |frame| matches!(frame, HostFrame::Detached { .. }))
            .is_some()
    );
    preview.clients();
    assert!(
        !preview
            .events
            .iter()
            .any(|event| matches!(event, HostFrame::Detached { .. })),
        "a preview of the same process is not the window that was closed"
    );
}

#[test]
fn detaching_a_window_of_a_host_that_has_gone_is_not_an_error() {
    let f = Fixture::new();
    f.create("quiet", ECHO);
    let quiet = name("quiet");
    let window = Window {
        client: ClientId::new(1),
        session: quiet.clone(),
        place: Place::Detached,
        handle: WindowHandle::new(1),
    };
    f.kill(&quiet);
    f.native
        .detach(&[window])
        .expect("the window went with its host");
}

#[test]
fn a_killed_session_lists_exited_and_resurrects_from_its_record() {
    let f = Fixture::new();
    f.create("again", ECHO);
    let again = name("again");
    assert!(f.screen_shows(&again, "READY"));
    f.kill(&again);
    assert_eq!(f.liveness(&again), Some(Liveness::Exited));
    assert!(
        f.native
            .screen(
                &again,
                agent_core::sessions::Extent::Visible,
                agent_core::sessions::Rendering::Styled
            )
            .is_err()
    );
    f.kill(&again);
    let listed = f.native.sessions().expect("lists");
    assert_eq!(
        listed[0].status,
        SessionStatus::Exited {
            cwd: Some(f.dir.path().to_path_buf())
        }
    );
    let started = f.native.start_detached(&again).expect("resurrects");
    assert!(
        matches!(started, Word::Never),
        "a program of another kind says nothing"
    );
    assert_eq!(f.liveness(&again), Some(Liveness::Live));
    assert!(f.screen_shows(&again, "READY"));
    let left_alone = f.native.start_detached(&again);
    assert!(matches!(left_alone, Ok(Word::Never)), "{left_alone:?}");
}

#[test]
fn a_start_that_another_one_beat_finds_the_session_live() {
    let f = Fixture::new();
    f.create("fix", ECHO);
    let fix = name("fix");
    f.kill(&fix);
    let beaten = f.dir.path().join("beaten");
    let script = format!("#!/bin/sh\n'{AGENT}' \"$@\" && exec '{AGENT}' \"$@\"\n");
    let written = f.dir.path().join("written");
    std::fs::write(&written, script).expect("writes");
    std::fs::set_permissions(&written, std::fs::Permissions::from_mode(0o755)).expect("chmods");
    support::install(&written, &beaten);
    let started = native_in(&f.dir, beaten).start_detached(&fix);
    assert!(matches!(started, Ok(Word::Never)), "{started:?}");
}

#[test]
fn attaching_starts_a_session_that_is_not_running_only_when_asked_to() {
    let f = Fixture::new();
    let argv = |when_down| -> Vec<String> {
        f.native
            .attach(
                &name("any"),
                agent_core::sessions::Attachment::Window,
                when_down,
            )
            .argv()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    };
    let asked = argv(WhenDown::Fail);
    assert!(!asked.contains(&"--start".to_owned()), "{asked:?}");
    let argv = argv(WhenDown::Start);
    assert_eq!(&argv[1..4], ["session", "attach", "any"]);
    assert!(argv.contains(&"--start".to_owned()), "{argv:?}");
}

#[test]
fn a_window_attaches_with_the_detach_key_and_a_preview_without_one() {
    let f = Fixture::new();
    let argv = |how| -> Vec<String> {
        f.native
            .attach(&name("any"), how, WhenDown::Fail)
            .argv()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    };
    let window = argv(agent_core::sessions::Attachment::Window);
    assert!(
        window.join(" ").contains("--detach-key ctrl-\\"),
        "{window:?}"
    );
    assert!(!window.contains(&"--as".to_owned()), "{window:?}");
    let preview = argv(agent_core::sessions::Attachment::Preview);
    assert!(
        preview.join(" ").contains("--as preview --detach-key none"),
        "{preview:?}"
    );
}

#[test]
fn a_session_with_no_record_cannot_be_started() {
    let f = Fixture::new();
    assert!(f.native.start_detached(&name("never")).is_err());
    assert_eq!(f.native.sessions().expect("lists"), Vec::new());
}

#[test]
fn a_record_whose_host_is_gone_is_an_exited_session_and_other_files_are_not_sessions() {
    let f = Fixture::new();
    let files = f.files();
    files.create_dir().expect("a host directory");
    let stale = r#"{"program":"true","args":[],"cwd":"/old/place"}"#;
    std::fs::write(files.record(&name("stale")), stale).expect("writes");
    std::fs::write(files.dir().join("stale.log"), "x").expect("writes");
    std::fs::write(files.dir().join("not a name.json"), "{}").expect("writes");
    let listed = f.native.sessions().expect("lists");
    assert_eq!(listed.len(), 1);
    assert_eq!(
        listed[0].status,
        SessionStatus::Exited {
            cwd: Some("/old/place".into())
        }
    );
    let stale = f.listed(&name("stale")).expect("listed");
    f.delete(&stale).expect("deletes");
    assert_eq!(f.native.sessions().expect("lists"), Vec::new());
    assert!(!files.log(&name("stale")).exists());
}

#[test]
fn a_running_session_that_cannot_be_asked_says_so_and_the_others_still_answer() {
    let f = Fixture::new();
    f.create("lost", ECHO);
    f.create("shown", ECHO);
    let (lost, shown) = (name("lost"), name("shown"));
    let socket = f.socket(&shown);
    let _window = Conn::open(
        &socket,
        Role::Window {
            take: Take::Over,
            size: size(24, 80),
            colours: None,
        },
    )
    .expect("a window");
    let elsewhere = f.dir.path().join("e");
    let native = f.looking_in(elsewhere.clone());
    RuntimeDir::locate(Some(elsewhere.clone()), None, Uid::current())
        .open(Creation::Create)
        .expect("a runtime directory");
    std::os::unix::fs::symlink(
        f.dir.path().join("r/shown.sock"),
        elsewhere.join("shown.sock"),
    )
    .expect("links the socket");

    let sightings = native.windows(None).expect("looks");
    let of = |session: &SessionName| {
        &sightings
            .iter()
            .find(|sighting| &sighting.session == session)
            .expect("every running session")
            .windows
    };
    assert!(of(&lost).is_err(), "{:?}", of(&lost));
    assert_eq!(of(&shown).as_ref().expect("answers").len(), 1);
}

#[test]
fn a_session_with_no_state_directory_has_no_sessions() {
    let f = Fixture::new();
    assert_eq!(f.native.sessions().expect("lists"), Vec::new());
    assert_eq!(f.native.liveness(WAIT).expect("lists"), Vec::new());
    assert!(f.native.windows(None).expect("lists").is_empty());
}

#[test]
fn a_killed_session_is_listed_until_it_is_deleted() {
    let f = Fixture::new();
    f.create("gone", ECHO);
    let gone = name("gone");
    assert!(f.screen_shows(&gone, "READY"));
    f.kill(&gone);
    f.delete(&f.listed(&gone).expect("listed"))
        .expect("deletes");
    assert_eq!(f.liveness(&gone), None);
    assert!(!f.files().record(&gone).exists());
}

#[test]
fn creating_over_a_dead_session_replaces_its_command_and_over_a_live_one_fails() {
    let f = Fixture::new();
    f.create("swap", ECHO);
    let swap = name("swap");
    assert!(f.screen_shows(&swap, "READY"));
    let admitted = f.native.name_limit().admit(swap.clone()).expect("admitted");
    let over_live = f.native.create(&admitted, &f.pane(ECHO));
    assert!(
        matches!(over_live, Err(HostError::Live(_))),
        "{over_live:?}"
    );
    f.kill(&swap);
    let replaced = f.native.create(&admitted, &f.pane("printf SECOND; read x"));
    assert!(replaced.is_ok(), "{replaced:?}");
    assert!(f.screen_shows(&swap, "SECOND"));
}

#[test]
fn watching_a_session_is_a_peek_at_the_size_it_has() {
    let f = Fixture::new();
    f.create("peeked", ECHO);
    let peeked = name("peeked");
    let observation = f.native.observe(&peeked).expect("observes");
    assert_eq!(
        (observation.size.cols.get(), observation.size.rows.get()),
        (80, 24)
    );
    let argv: Vec<String> = observation
        .spec
        .argv()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert!(
        argv.windows(2).any(|pair| pair == ["--as", "peek"]),
        "{argv:?}"
    );
    assert!(argv.contains(&"none".to_owned()));
    assert!(argv.windows(2).any(|pair| pair == ["--size", "80x24"]));
    f.kill(&peeked);
    assert!(f.native.observe(&peeked).is_err());
}

#[test]
fn the_name_limit_is_forty_eight_or_what_the_runtime_directory_leaves() {
    let limit = |dir: &str| {
        Native::new(
            "/state/agent".into(),
            RuntimeDir::locate(Some(dir.into()), None, Uid::current()),
            PathBuf::from(AGENT),
            Osc52::Off,
            agent_core::config::Detach::default(),
            |_| false,
        )
        .name_limit()
        .bytes()
    };
    assert_eq!(limit("/tmp/agent-501"), 48);
    let long = format!("/tmp/{}", "d".repeat(70));
    let budget = limit(&long);
    assert!(budget < 48, "{budget}");
    let fits = |name: usize| {
        let socket = format!("{long}/{}.sock", "n".repeat(name));
        std::os::unix::net::SocketAddr::from_pathname(socket).is_ok()
    };
    assert!(fits(budget), "{budget}");
    assert!(!fits(budget + 1), "{budget}");
}

#[test]
fn the_attach_command_starts_an_exited_session_from_its_record() {
    let f = Fixture::new();
    f.create("revive", ECHO);
    let revive = name("revive");
    f.kill(&revive);
    assert_eq!(f.liveness(&revive), Some(Liveness::Exited));
    let spec = f.native.attach(
        &revive,
        agent_core::sessions::Attachment::Preview,
        WhenDown::Start,
    );
    let mut argv = spec.argv();
    let program = argv.next().expect("a program");
    let mut attach = std::process::Command::new(program);
    attach
        .args(argv)
        .env("AGENT_RUNTIME_DIR", f.dir.path().join("r"))
        .env("XDG_STATE_HOME", f.dir.path().join("s"))
        .env("HOME", f.dir.path().join("h"))
        .env("XDG_CONFIG_HOME", f.dir.path().join("c"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut child = attach.spawn().expect("starts the client");
    let live = eventually(WAIT, || f.liveness(&revive) == Some(Liveness::Live));
    let _ = child.kill();
    let _ = child.wait();
    assert!(live, "the client started the host");
    assert!(f.screen_shows(&revive, "READY"));
}

#[test]
fn a_panes_environment_loses_the_session_name_a_native_host_sets() {
    let f = Fixture::new();
    assert_eq!(f.native.nesting_env(), ["AGENT_SESSION"]);
}

#[test]
fn another_start_of_a_session_is_left_alone() {
    let f = Fixture::new();
    f.create("quick", ECHO);
    agent_core::testing::another_start_is_left_alone(&f.native, &name("quick"));
}

#[test]
fn a_running_session_whose_record_names_no_start_is_stopped_and_deleted_as_before() {
    let f = Fixture::new();
    f.create("older", ECHO);
    let older = name("older");
    let record = f.files().record(&older);
    let cwd = f.dir.path().display();
    let written = format!(r#"{{"program":"sh","args":["-c","read x"],"cwd":"{cwd}"}}"#);
    std::fs::write(&record, written).expect("writes");
    let listed = f.listed(&older).expect("listed");
    assert_eq!(listed.identity, Identity::Unidentified);
    f.kill(&older);
    assert_eq!(f.liveness(&older), Some(Liveness::Exited));
    f.delete(&listed).expect("deletes");
    assert_eq!(f.liveness(&older), None);
}

#[test]
fn a_session_whose_record_cant_be_read_is_never_killed_and_goes_only_when_shown_as_such() {
    let f = Fixture::new();
    f.create("torn", ECHO);
    let torn = name("torn");
    let shown = f.listed(&torn).expect("listed");
    let record = f.files().record(&torn);
    let whole = std::fs::read(&record).expect("reads");
    for unreadable in [&b"{"[..], b""] {
        std::fs::write(&record, unreadable).expect("writes");
        let now = f.listed(&torn).expect("listed");
        assert_eq!(now.identity, Identity::Unreadable);
        assert!(matches!(f.try_kill(&torn), Err(HostError::Io { .. })));
        assert_eq!(f.liveness(&torn), Some(Liveness::Live));
    }
    std::fs::write(&record, whole).expect("writes");
    f.kill(&torn);
    std::fs::write(&record, b"{").expect("writes");
    assert!(matches!(f.delete(&shown), Err(HostError::Replaced(_))));
    f.delete(&f.listed(&torn).expect("listed"))
        .expect("deletes");
    assert_eq!(f.liveness(&torn), None);
}

#[test]
fn a_start_of_a_session_being_removed_says_so_and_leaves_its_log_alone() {
    let f = Fixture::new();
    f.create("doomed", ECHO);
    let doomed = name("doomed");
    f.kill(&doomed);
    let log = f.files().log(&doomed);
    std::fs::write(&log, "kept").expect("writes");
    let listed = f.listed(&doomed).expect("listed");
    let session = DeletableSession::for_testing((&listed).into());
    let reserved = f.native.reserve(&session).expect("nothing runs it");
    assert_eq!(f.listed(&doomed), Some(listed));
    let admitted = f.native.name_limit().admit(doomed.clone()).expect("fits");
    for refused in [
        f.native.start_detached(&doomed),
        f.native.create(&admitted, &f.pane(ECHO)),
    ] {
        let why = refused.expect_err("it is being removed").to_string();
        assert!(why.contains("the session is being removed"), "{why}");
    }
    assert_eq!(std::fs::read_to_string(&log).expect("reads"), "kept");
    drop(reserved);
    let started = f.native.start_detached(&doomed);
    assert!(started.is_ok(), "{started:?}");
}
