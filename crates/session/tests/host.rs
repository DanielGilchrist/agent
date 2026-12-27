use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use agent_host::{
    ClientInfo, Command, ExitStatus, Greeting, HelloRefusal, HostFrame, Payload, Purpose, Role,
    Scrollback, Standing, Style, Take, Version,
};
use agent_session::testing::{
    Conn, Dialled, Heard, NEVER, OpenError, RunningHost, Sandbox, WAIT, alive, eventually,
    obtained, screen_differences, session, size,
};
use agent_session::{HostError, Launch, Liveness, LockError, Timing, probe};
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;

const IDLES: &str = "read x";

fn window(take: Take, rows: u16, cols: u16) -> Role {
    Role::Window {
        take,
        size: size(rows, cols),
        colours: None,
    }
}

fn preview(rows: u16, cols: u16) -> Role {
    Role::Preview {
        size: size(rows, cols),
        colours: None,
    }
}

fn watch() -> Role {
    Role::Watch {
        purpose: Purpose::Window,
    }
}

fn open(host: &RunningHost, role: Role) -> Conn {
    Conn::open(&host.socket, role).expect("the host welcomes it")
}

/// A host whose program is in the middle of a synchronized update, with
/// `half` drawn, and goes on with `rest`.
fn mid_update(sandbox: &Sandbox, name: &str, hold: Duration, rest: &str) -> RunningHost {
    let go = sandbox.gate(name);
    let script = format!(
        r"stty raw -echo; {}; printf '\033[?2026hhalf'; {rest}",
        go.wait()
    );
    let mut config = sandbox.config(&session(name), &script);
    config.timing.update_hold = hold;
    let host = sandbox.start(config);
    let mut before = open(&host, watch());
    go.open();
    assert!(before.wait_screen(WAIT, |text| text.contains("half")));
    host
}

#[test]
fn a_client_that_attaches_mid_stream_replays_to_the_same_screen_cell_for_cell() {
    let sandbox = Sandbox::new();
    let gate = sandbox.gate("finish");
    let script = format!(
        r"
        draw() {{
            while [ $i -lt $1 ]; do
                printf '\033[%d;%dH\033[3%dm\033[1mframe %d\033[0m' $((i % 20 + 1)) $((i % 30 + 1)) $((i % 7 + 1)) $i
                i=$((i + 1))
            done
        }}
        printf '\033[?1049h\033[2J'
        i=0
        draw 400
        {gate}
        draw 440
        printf '\033[1;1H\033[4mREADY\033[0m'
        read x
        ",
        gate = gate.wait()
    );
    let host = sandbox.host("replay", &script);
    let mut early = open(&host, watch());
    assert!(early.wait_screen(WAIT, |text| text.contains("frame")));
    let mut late = open(&host, watch());
    assert!(
        !late.mirror.screen().contents().contains("READY"),
        "the late client should have attached mid stream"
    );
    gate.open();
    assert!(early.wait_screen(WAIT, |text| text.contains("READY")));
    assert!(late.wait_screen(WAIT, |text| text.contains("READY")));
    assert_eq!(
        screen_differences(early.mirror.screen(), late.mirror.screen()),
        Vec::<String>::new()
    );
}

#[test]
fn a_client_that_attaches_during_an_alternate_screen_program_sees_the_main_screen_after_it_quits() {
    let sandbox = Sandbox::new();
    let leave = sandbox.gate("leave");
    let script = format!(
        r"
        printf 'main line one\r\nmain line two\r\n'
        printf '\033[?1049h\033[2J\033[Halt screen'
        {leave}
        printf '\033[?1049l'
        printf 'after\r\nREADY'
        read x
        ",
        leave = leave.wait()
    );
    let host = sandbox.host("mainscreen", &script);
    let mut early = open(&host, watch());
    assert!(early.wait_screen(WAIT, |text| text.contains("alt screen")));
    let mut late = open(&host, watch());
    assert!(late.wait_screen(WAIT, |text| text.contains("alt screen")));
    assert!(late.mirror.screen().alternate_screen());
    leave.open();
    assert!(early.wait_screen(WAIT, |text| text.contains("READY")));
    assert!(late.wait_screen(WAIT, |text| text.contains("READY")));
    assert!(late.mirror.screen().contents().contains("main line two"));
    assert_eq!(
        screen_differences(early.mirror.screen(), late.mirror.screen()),
        Vec::<String>::new()
    );
}

#[test]
fn the_first_window_owns_and_a_window_takes_ownership_from_a_preview() {
    let sandbox = Sandbox::new();
    let host = sandbox.host("seats", IDLES);
    let mut preview = open(&host, preview(20, 60));
    assert_eq!(preview.welcome.standing, Standing::Owner);
    let window = open(&host, window(Take::Politely, 30, 100));
    assert_eq!(window.welcome.standing, Standing::Owner);
    assert_eq!(window.welcome.size, size(30, 100));
    let Some(HostFrame::Demoted { by }) = preview.next_event(WAIT) else {
        panic!("the preview should be told");
    };
    assert_eq!(by.purpose, Some(Purpose::Window));
    assert_eq!(by.standing, Standing::Owner);
    assert_eq!(by.client, window.welcome.you);
}

#[test]
fn a_preview_does_not_displace_a_window_and_a_polite_window_waits() {
    let sandbox = Sandbox::new();
    let host = sandbox.host("polite", IDLES);
    let first = open(&host, window(Take::Over, 30, 100));
    let preview = open(&host, preview(20, 60));
    let polite = open(&host, window(Take::Politely, 25, 90));
    assert_eq!(first.welcome.standing, Standing::Owner);
    assert_eq!(preview.welcome.standing, Standing::Watcher);
    assert_eq!(polite.welcome.standing, Standing::Watcher);
    assert_eq!(polite.welcome.size, size(30, 100));
}

#[test]
fn a_window_taking_over_demotes_the_owner_who_claims_back_with_a_keypress_equivalent() {
    let sandbox = Sandbox::new();
    let host = sandbox.host("takeover", IDLES);
    let mut first = open(&host, window(Take::Over, 30, 100));
    let mut second = open(&host, window(Take::Over, 40, 120));
    assert_eq!(second.welcome.standing, Standing::Owner);
    let Some(HostFrame::Demoted { by }) = first.next_event(WAIT) else {
        panic!("the old owner should be told");
    };
    assert_eq!(by.client, second.welcome.you);
    first.send(&Command::Claim(size(30, 100)));
    assert_eq!(first.next_event(WAIT), Some(HostFrame::Promoted));
    let Some(HostFrame::Demoted { by }) = second.next_event(WAIT) else {
        panic!("the one that took over should be told");
    };
    assert_eq!(by.client, first.welcome.you);
}

#[test]
fn a_preview_claiming_from_a_preview_is_promoted_and_redrawn() {
    let sandbox = Sandbox::new();
    let host = sandbox.host("previewrepaint", "echo READY; read x");
    let mut first = open(&host, preview(20, 60));
    assert_eq!(first.welcome.standing, Standing::Owner);
    let mut second = open(&host, preview(20, 60));
    assert_eq!(second.welcome.standing, Standing::Watcher);
    assert!(second.wait_screen(WAIT, |text| text.contains("READY")));
    let before = second.output_bytes;
    second.send(&Command::Claim(size(20, 60)));
    assert_eq!(second.next_event(WAIT), Some(HostFrame::Promoted));
    assert!(
        second.wait_output(WAIT, |output| output.len() > before),
        "the claimant is sent the screen again though the program printed nothing"
    );
    let Some(HostFrame::Demoted { by }) =
        first.wait_event(WAIT, |frame| matches!(frame, HostFrame::Demoted { .. }))
    else {
        panic!("the preview that owned should be told");
    };
    assert_eq!(by.client, second.welcome.you);
}

#[test]
fn a_preview_cannot_claim_from_a_window() {
    let sandbox = Sandbox::new();
    let host = sandbox.host("previewclaim", IDLES);
    let _window = open(&host, window(Take::Over, 30, 100));
    let mut preview = open(&host, preview(20, 60));
    preview.send(&Command::Claim(size(20, 60)));
    assert_eq!(
        preview.next_event(WAIT),
        Some(HostFrame::Forbidden {
            command: agent_host::CommandKind::Claim
        })
    );
}

#[test]
fn when_the_owner_leaves_a_waiting_preview_is_promoted_and_sizes_the_session() {
    let sandbox = Sandbox::new();
    let script = r"trap 'echo SIZE $(stty size)' WINCH; echo READY; while :; do sleep 0.05; done";
    let host = sandbox.host("promote", script);
    let mut ready = open(&host, watch());
    assert!(ready.wait_screen(WAIT, |text| text.contains("READY")));
    let mut owner = open(&host, window(Take::Over, 30, 100));
    let mut preview = open(&host, preview(20, 60));
    assert!(owner.wait_screen(WAIT, |text| text.contains("SIZE 30 100")));
    owner.send(&Command::Bye);
    assert_eq!(preview.next_event(WAIT), Some(HostFrame::Promoted));
    assert!(preview.wait_screen(WAIT, |text| text.contains("SIZE 20 60")));
}

#[test]
fn a_watcher_cannot_resize_or_type_and_the_owner_can() {
    let sandbox = Sandbox::new();
    let script = r"trap 'echo SIZE $(stty size)' WINCH; echo READY; while :; do sleep 0.05; done";
    let host = sandbox.host("watcher", script);
    let mut ready = open(&host, watch());
    assert!(ready.wait_screen(WAIT, |text| text.contains("READY")));
    let mut owner = open(&host, window(Take::Over, 30, 100));
    let mut watcher = open(&host, watch());
    assert!(owner.wait_screen(WAIT, |text| text.contains("SIZE 30 100")));
    watcher.send(&Command::Resize(size(10, 10)));
    watcher.send(&Command::Input(
        Payload::new(b"typed".to_vec()).expect("fits"),
    ));
    assert_eq!(
        watcher.next_event(WAIT),
        Some(HostFrame::Forbidden {
            command: agent_host::CommandKind::Resize
        })
    );
    assert_eq!(
        watcher.next_event(WAIT),
        Some(HostFrame::Forbidden {
            command: agent_host::CommandKind::Input
        })
    );
    assert_eq!(open(&host, watch()).welcome.size, size(30, 100));
    owner.send(&Command::Resize(size(31, 101)));
    assert!(watcher.wait_screen(WAIT, |text| text.contains("SIZE 31 101")));
    assert!(!watcher.mirror.screen().contents().contains("SIZE 10 10"));
}

#[test]
fn only_the_owner_types() {
    let sandbox = Sandbox::new();
    let host = sandbox.host("typing", "stty raw -echo; echo READY; cat");
    let mut owner = open(&host, window(Take::Over, 24, 80));
    let mut watcher = open(&host, watch());
    assert!(owner.wait_screen(WAIT, |text| text.contains("READY")));
    watcher.send(&Command::Input(
        Payload::new(b"nope".to_vec()).expect("fits"),
    ));
    assert!(matches!(
        watcher.next_event(WAIT),
        Some(HostFrame::Forbidden { .. })
    ));
    owner.send(&Command::Input(
        Payload::new(b"typed".to_vec()).expect("fits"),
    ));
    assert!(watcher.wait_screen(WAIT, |text| text.contains("typed")));
    assert!(!watcher.mirror.screen().contents().contains("nope"));
}

#[test]
fn input_can_be_injected_without_attaching() {
    let sandbox = Sandbox::new();
    let host = sandbox.host("inject", "stty raw -echo; echo READY; cat");
    let mut control = open(&host, Role::Control);
    assert_eq!(control.mirror.screen().contents(), "");
    assert!(eventually(WAIT, || control
        .snapshot_text(Scrollback::Screen)
        .contains("READY")));
    control.send(&Command::Inject(
        Payload::new(b"injected text".to_vec()).expect("fits"),
    ));
    let seen = eventually(WAIT, || {
        control
            .snapshot_text(Scrollback::Screen)
            .contains("injected text")
    });
    assert!(seen);
    assert!(
        control.mirror.screen().contents().is_empty(),
        "a control client is sent no output"
    );
}

#[test]
fn a_watcher_can_inject_too() {
    let sandbox = Sandbox::new();
    let host = sandbox.host("watchinject", "stty raw -echo; echo READY; cat");
    let mut watcher = open(&host, watch());
    assert!(watcher.wait_screen(WAIT, |text| text.contains("READY")));
    watcher.send(&Command::Inject(
        Payload::new(b"from a watcher".to_vec()).expect("fits"),
    ));
    assert!(watcher.wait_screen(WAIT, |text| text.contains("from a watcher")));
}

#[test]
fn clients_lists_everyone_including_the_asker_and_the_owner_can_detach_another() {
    let sandbox = Sandbox::new();
    let host = sandbox.host("clients", IDLES);
    let mut owner = open(&host, window(Take::Over, 24, 80));
    let mut watcher = open(&host, watch());
    let list = watcher.clients();
    let ours: Vec<&ClientInfo> = list
        .as_slice()
        .iter()
        .filter(|info| info.client == watcher.welcome.you)
        .collect();
    assert_eq!(ours.len(), 1);
    assert_eq!(list.as_slice().len(), 2);
    assert_eq!(ours[0].standing, Standing::Watcher);

    owner.send(&Command::Detach(owner.welcome.you));
    assert!(matches!(
        owner.next_event(WAIT),
        Some(HostFrame::Forbidden { .. })
    ));
    owner.send(&Command::Detach(watcher.welcome.you));
    let Some(HostFrame::Detached { by }) = watcher.next_event(WAIT) else {
        panic!("the detached client is told");
    };
    assert_eq!(by.client, owner.welcome.you);
    assert!(watcher.wait_closed(WAIT));
}

#[test]
fn a_control_client_can_detach_the_owner_and_a_watcher_cannot() {
    let sandbox = Sandbox::new();
    let host = sandbox.host("detach", IDLES);
    let mut owner = open(&host, window(Take::Over, 24, 80));
    let mut watcher = open(&host, watch());
    watcher.send(&Command::Detach(owner.welcome.you));
    assert!(matches!(
        watcher.next_event(WAIT),
        Some(HostFrame::Forbidden { .. })
    ));
    let mut control = open(&host, Role::Control);
    control.send(&Command::Detach(owner.welcome.you));
    assert!(matches!(
        owner.next_event(WAIT),
        Some(HostFrame::Detached { .. })
    ));
}

#[test]
fn the_harness_exiting_tells_clients_then_takes_the_socket_and_the_lock_with_it() {
    let sandbox = Sandbox::new();
    let name = session("exits");
    let gate = sandbox.gate("exit");
    let host = sandbox.host("exits", &format!("{}; echo bye; exit 7", gate.wait()));
    let mut client = open(&host, watch());
    gate.open();
    assert_eq!(
        client.wait_event(WAIT, |frame| matches!(frame, HostFrame::Exited(_))),
        Some(HostFrame::Exited(ExitStatus::Code(7)))
    );
    assert!(client.mirror.screen().contents().contains("bye"));
    let socket = host.socket.clone();
    assert_eq!(host.finish().expect("ends cleanly"), ExitStatus::Code(7));
    assert!(!socket.as_path().exists());
    assert_eq!(
        probe(&sandbox.files.record(&name)).expect("probes"),
        Liveness::Dead
    );
}

#[test]
fn a_client_still_connected_can_take_a_snapshot_after_the_exit() {
    let sandbox = Sandbox::new();
    let gate = sandbox.gate("exit");
    let script = format!("{}; echo last words; exit 0", gate.wait());
    let mut config = sandbox.config(&session("late"), &script);
    config.timing.drain = NEVER;
    let host = sandbox.start(config);
    let mut control = open(&host, Role::Control);
    gate.open();
    assert_eq!(
        control.next_event(WAIT),
        Some(HostFrame::Exited(ExitStatus::Code(0)))
    );
    assert!(
        control
            .snapshot_text(Scrollback::Screen)
            .contains("last words")
    );
    // A host that still has its socket is one the sandbox tries to kill, and
    // this one only ends with its drain.
    assert!(eventually(WAIT, || !host.socket.as_path().exists()));
}

#[test]
fn the_session_can_be_started_again_while_the_old_host_still_drains() {
    let sandbox = Sandbox::new();
    let exits = |name: &str, drain: Duration| {
        let session = session(name);
        let gate = sandbox.gate(name);
        let script = format!("{}; echo first run; exit 0", gate.wait());
        let mut config = sandbox.config(&session, &script);
        config.timing.drain = drain;
        let host = sandbox.start(config);
        let mut control = open(&host, Role::Control);
        gate.open();
        assert!(
            control
                .wait_event(WAIT, |frame| matches!(frame, HostFrame::Exited(_)))
                .is_some()
        );
        assert!(
            eventually(WAIT, || probe(&sandbox.files.record(&session))
                .is_ok_and(|liveness| liveness == Liveness::Dead)),
            "the lock was kept for the drain"
        );
        (host, control)
    };

    let (_draining, mut control) = exits("resume", NEVER);
    let second = sandbox.host("resume", "echo second run; read x");
    let mut watcher = open(&second, watch());
    assert!(watcher.wait_screen(WAIT, |text| text.contains("second run")));
    assert!(
        control
            .snapshot_text(Scrollback::Screen)
            .contains("first run"),
        "the old host still serves the clients it has"
    );

    let overlapping = [1, 4, 16].into_iter().find_map(|seconds| {
        let name = format!("ending{seconds}");
        let (ending, _control) = exits(&name, Duration::from_secs(seconds));
        let successor = sandbox.host(&name, "read x");
        ending.is_running().then_some((ending, successor))
    });
    let Some((ending, successor)) = overlapping else {
        panic!("no old host was still draining once its successor was up");
    };
    assert!(ending.finish().is_ok());
    assert!(
        successor.socket.as_path().exists(),
        "the old host took the new host's socket away"
    );
    assert!(Conn::open(&successor.socket, Role::Control).is_ok());
}

#[test]
fn kill_ends_a_harness_that_ignores_hangup_after_the_grace() {
    let sandbox = Sandbox::new();
    let grace = Duration::from_millis(400);
    let mut config = sandbox.config(&session("stubborn"), "trap '' HUP; echo ready; read x");
    config.timing.kill_grace = grace;
    let host = sandbox.start(config);
    let mut watcher = open(&host, watch());
    assert!(watcher.wait_screen(WAIT, |text| text.contains("ready")));
    let started = Instant::now();
    let mut control = open(&host, Role::Control);
    control.send(&Command::Kill);
    let Some(HostFrame::Exited(status)) =
        watcher.wait_event(WAIT, |frame| matches!(frame, HostFrame::Exited(_)))
    else {
        panic!("the harness should end");
    };
    assert!(
        matches!(status, ExitStatus::Signal(signal) if signal.get() == 9),
        "{status:?}"
    );
    assert!(started.elapsed() >= grace);
    assert!(host.finish().is_ok());
}

#[test]
fn kill_ends_a_harness_that_obeys_hangup_at_once() {
    let sandbox = Sandbox::new();
    let mut config = sandbox.config(&session("obedient"), "sleep 60");
    config.timing.kill_grace = NEVER;
    let host = sandbox.start(config);
    let mut control = open(&host, Role::Control);
    control.send(&Command::Kill);
    let Some(HostFrame::Exited(status)) =
        control.wait_event(WAIT, |frame| matches!(frame, HostFrame::Exited(_)))
    else {
        panic!("the harness should end");
    };
    assert!(
        matches!(status, ExitStatus::Signal(signal) if signal.get() == 1),
        "{status:?}"
    );
}

/// A process a host's program starts in a session of its own, as a
/// harness's shells are. It is killed when this drops.
struct Stray {
    file: PathBuf,
}

impl Stray {
    fn new(sandbox: &Sandbox, name: &str) -> Self {
        std::fs::create_dir_all(&sandbox.state).expect("a state dir");
        Self {
            file: sandbox.state.join(name).with_extension("pid"),
        }
    }

    /// Starts it in the background, ignoring `signals`, and returns once it
    /// is ready.
    fn start(&self, signals: &str) -> String {
        self.start_then(signals, "")
    }

    /// Goes on with the Perl statements `then` once it is ready.
    fn start_then(&self, signals: &str, then: &str) -> String {
        let file = self.file.display();
        format!(
            "perl -MPOSIX -MIO::Socket::UNIX -e '$SIG{{$_}} = \"IGNORE\" for qw({signals}); \
             POSIX::setsid() > 0 or die; \
             open F, \">\", \"{file}\"; print F \"$$\\n\"; close F; {then} sleep 600' \
             < /dev/null > /dev/null 2>&1 & \
             until [ -s {file} ]; do sleep 0.01; done"
        )
    }

    fn pid(&self) -> Option<Pid> {
        let text = std::fs::read_to_string(&self.file).ok()?;
        text.strip_suffix('\n')?.parse().ok().map(Pid::from_raw)
    }

    fn is_alive(&self) -> bool {
        alive(self.pid().expect("it started"))
    }

    fn kill(&self) {
        if let Some(pid) = self.pid()
            && alive(pid)
        {
            let _ = kill(pid, Signal::SIGKILL);
        }
    }
}

impl Drop for Stray {
    fn drop(&mut self) {
        self.kill();
    }
}

/// A host whose program left `strays` and only waits, and its log.
fn straying(
    sandbox: &Sandbox,
    name: &str,
    strays: &str,
    timing: impl FnOnce(&mut Timing),
) -> (RunningHost, Conn, PathBuf) {
    let name = session(name);
    let mut config = sandbox.config(&name, &format!("{strays}; echo PROGRAM $$; read x"));
    timing(&mut config.timing);
    let host = sandbox.start(config);
    let mut client = open(&host, watch());
    assert!(client.wait_screen(WAIT, |text| text.contains("PROGRAM")));
    (host, client, sandbox.files.log(&name))
}

const TOOK_TOO_LONG: &str = "took too long to stop";

#[test]
fn killing_a_program_stops_what_it_started_in_a_session_of_its_own() {
    let sandbox = Sandbox::new();
    let stray = Stray::new(&sandbox, "stray");
    let (host, mut client, _) = straying(&sandbox, "strays", &stray.start("HUP"), |timing| {
        timing.kill_grace = NEVER;
    });
    assert!(stray.is_alive());
    client.send(&Command::Kill);
    assert!(host.finish().is_ok());
    assert!(!stray.is_alive(), "it outlived the program that started it");
}

#[test]
fn what_a_killed_program_left_is_killed_after_the_grace() {
    let sandbox = Sandbox::new();
    let stray = Stray::new(&sandbox, "stray");
    let (host, mut client, log) =
        straying(&sandbox, "deafstrays", &stray.start("HUP TERM"), |_| {});
    client.send(&Command::Kill);
    assert!(host.finish().is_ok());
    assert!(!stray.is_alive());
    let log = std::fs::read_to_string(log).expect("a log");
    assert!(!log.contains(TOOK_TOO_LONG), "{log}");
}

#[test]
fn clients_are_served_while_what_a_killed_program_left_is_stopped() {
    let sandbox = Sandbox::new();
    let stray = Stray::new(&sandbox, "stray");
    let (host, mut client, _) = straying(&sandbox, "served", &stray.start("HUP TERM"), |timing| {
        timing.kill_grace = NEVER;
    });
    let screen = client.snapshot_text(Scrollback::Screen);
    let program = screen
        .split_whitespace()
        .skip_while(|word| *word != "PROGRAM")
        .nth(1)
        .and_then(|pid| pid.parse().ok())
        .map(Pid::from_raw)
        .expect("the program's pid");
    client.send(&Command::Kill);
    assert!(eventually(WAIT, || !alive(program)));
    assert!(client.snapshot_text(Scrollback::Screen).contains("PROGRAM"));
    assert!(stray.is_alive());
    stray.kill();
    assert!(host.finish().is_ok());
}

#[test]
fn leftovers_that_run_out_of_time_are_logged_and_not_taken_for_gone() {
    let sandbox = Sandbox::new();
    let stray = Stray::new(&sandbox, "stray");
    let (host, mut client, log) =
        straying(&sandbox, "outoftime", &stray.start("HUP TERM"), |timing| {
            timing.settle = Duration::ZERO;
        });
    client.send(&Command::Kill);
    assert!(host.finish().is_ok());
    let log = std::fs::read_to_string(log).expect("a log");
    assert!(log.contains(TOOK_TOO_LONG), "{log}");
}

#[test]
fn what_a_leftover_starts_after_it_was_asked_to_end_is_stopped_too() {
    let sandbox = Sandbox::new();
    let late = Stray::new(&sandbox, "late");
    let first = Stray::new(&sandbox, "first");
    let starts_late = format!(
        "$SIG{{TERM}} = sub {{ return if fork; POSIX::setsid(); \
         $SIG{{TERM}} = \"IGNORE\"; \
         open F, \">\", \"{}\"; print F \"$$\\n\"; close F; sleep 600; exit }}; \
         sleep 600 while 1;",
        late.file.display()
    );
    let (host, mut client, _) = straying(
        &sandbox,
        "latestrays",
        &first.start_then("HUP", &starts_late),
        |timing| timing.kill_grace = Duration::from_secs(2),
    );
    client.send(&Command::Kill);
    assert!(host.finish().is_ok());
    assert!(!first.is_alive());
    assert!(!late.is_alive());
}

#[test]
fn a_process_that_has_the_program_it_runs_under_killed_survives_it() {
    let sandbox = Sandbox::new();
    let stray = Stray::new(&sandbox, "stray");
    let name = session("asks");
    let asks = [
        agent_host::Frame::encode(&agent_host::Hello {
            version: agent_host::PROTOCOL_VERSION,
            role: Role::Control,
        }),
        agent_host::Frame::encode(&Command::Kill),
    ]
    .concat()
    .iter()
    .fold(String::new(), |hex, byte| format!("{hex}{byte:02x}"));
    let then = format!(
        "$s = IO::Socket::UNIX->new(\"{}\") or die; \
         syswrite($s, pack(\"H*\", \"{asks}\"));",
        sandbox.socket(&name).as_path().display()
    );
    let gate = sandbox.gate("up");
    let host = sandbox.host(
        "asks",
        &format!(
            "{}; {}; read x",
            gate.wait(),
            stray.start_then("HUP", &then)
        ),
    );
    gate.open();
    let status = host.finish().expect("ends");
    assert!(matches!(status, ExitStatus::Signal(_)), "{status:?}");
    assert!(stray.is_alive());
}

#[test]
fn a_program_that_exits_by_itself_leaves_what_it_started_alone() {
    let sandbox = Sandbox::new();
    let stray = Stray::new(&sandbox, "stray");
    let gate = sandbox.gate("exit");
    let host = sandbox.host(
        "leaves",
        &format!("{}; {}; exit 0", stray.start("HUP"), gate.wait()),
    );
    gate.open();
    assert_eq!(host.finish().expect("ends"), ExitStatus::Code(0));
    assert!(stray.is_alive());
}

#[test]
fn a_kill_that_leaves_nothing_running_waits_for_no_limit() {
    let sandbox = Sandbox::new();
    let mut config = sandbox.config(
        &session("tidy"),
        "sleep 600 & echo STARTED; sleep 600; exit 0",
    );
    config.timing.kill_grace = NEVER;
    config.timing.look = NEVER;
    config.timing.output_after_exit = NEVER;
    let host = sandbox.start(config);
    let mut control = open(&host, watch());
    assert!(control.wait_screen(WAIT, |text| text.contains("STARTED")));
    control.send(&Command::Kill);
    assert!(host.finish().is_ok());
}

#[test]
fn a_host_with_no_clients_ends_without_its_drain_once_its_program_exits() {
    let sandbox = Sandbox::new();
    let gate = sandbox.gate("exit");
    let script = format!("{}; exit 0", gate.wait());
    let mut config = sandbox.config(&session("alone"), &script);
    config.timing.drain = NEVER;
    let host = sandbox.start(config);
    gate.open();
    assert_eq!(host.finish().expect("ends"), ExitStatus::Code(0));
}

#[test]
fn a_host_that_stopped_leftovers_ends_without_its_drain_once_its_clients_leave() {
    let sandbox = Sandbox::new();
    let stray = Stray::new(&sandbox, "stray");
    let (host, mut client, _) = straying(&sandbox, "swept", &stray.start("HUP"), |timing| {
        timing.drain = NEVER;
    });
    client.send(&Command::Kill);
    assert!(
        client
            .wait_event(WAIT, |frame| matches!(frame, HostFrame::Exited(_)))
            .is_some()
    );
    drop(client);
    assert!(host.finish().is_ok());
    assert!(!stray.is_alive());
}

#[test]
fn a_socket_file_that_is_deleted_is_bound_again() {
    let sandbox = Sandbox::new();
    let host = sandbox.host("rebound", IDLES);
    std::fs::remove_file(host.socket.as_path()).expect("removes the socket");
    assert!(
        eventually(WAIT, || Conn::open(&host.socket, Role::Control).is_ok()),
        "the host never made its socket reachable again"
    );
}

#[test]
fn a_connection_that_never_says_hello_is_refused_after_the_timeout() {
    let sandbox = Sandbox::new();
    let hello = Duration::from_millis(200);
    let mut config = sandbox.config(&session("quiet"), IDLES);
    config.timing.hello = hello;
    let host = sandbox.start(config);
    let started = Instant::now();
    let mut stream = UnixStream::connect(host.socket.as_path()).expect("connects");
    stream.set_read_timeout(Some(WAIT)).expect("timeout");
    let greeting = agent_host::read_frame::<Greeting>(&mut stream).expect("a frame");
    assert_eq!(
        greeting,
        Some(Greeting::Refused(HelloRefusal::HelloTimeout))
    );
    assert!(started.elapsed() >= hello);
}

#[test]
fn a_malformed_hello_is_refused_and_a_malformed_command_closes_the_connection() {
    let sandbox = Sandbox::new();
    let host = sandbox.host("garbage", IDLES);
    let mut stream = UnixStream::connect(host.socket.as_path()).expect("connects");
    stream.set_read_timeout(Some(WAIT)).expect("timeout");
    std::io::Write::write_all(&mut stream, &[0, 0, 0, 1, 0x7f]).expect("writes");
    assert_eq!(
        agent_host::read_frame::<Greeting>(&mut stream).expect("a frame"),
        Some(Greeting::Refused(HelloRefusal::Malformed))
    );

    let mut control = open(&host, Role::Control);
    control.send_bytes(&[0, 0, 0, 1, 0x7e]);
    assert!(control.wait_closed(WAIT));
    let mut oversized = open(&host, Role::Control);
    oversized.send_bytes(&[0xff, 0xff, 0xff, 0xff]);
    assert!(oversized.wait_closed(WAIT));
    assert!(
        Conn::open(&host.socket, Role::Control).is_ok(),
        "the host still serves"
    );
}

#[test]
fn a_hello_for_another_protocol_version_is_refused_with_the_versions_the_host_speaks() {
    let sandbox = Sandbox::new();
    let host = sandbox.host("version", IDLES);
    let hello = agent_host::Hello {
        version: Version::new(9),
        role: Role::Control,
    };
    let Err(OpenError::Refused(HelloRefusal::Version { supported })) =
        Conn::open_with(&host.socket, &hello)
    else {
        panic!("refused for its version");
    };
    assert_eq!(supported, agent_host::SUPPORTED);
}

#[test]
fn a_second_host_for_a_running_session_is_refused() {
    let sandbox = Sandbox::new();
    let host = sandbox.host("twice", IDLES);
    let again = sandbox.config(&session("twice"), "true");
    assert!(matches!(
        agent_session::serve(again),
        Err(HostError::Lock(LockError::Held))
    ));
    assert!(Conn::open(&host.socket, Role::Control).is_ok());
}

#[test]
fn the_program_gets_the_declared_environment_and_not_the_spawners_terminal() {
    let sandbox = Sandbox::new();
    let mut config = sandbox.config(
        &session("envs"),
        r#"echo "T=$TERM C=$COLORTERM S=$AGENT_SESSION F=$FOO"; echo "SSH=[${SSH_CONNECTION-unset}] TMUX=[${TMUX-unset}] KITTY=[${KITTY_PID-unset}] WEZ=[${WEZTERM_PANE-unset}]"; read x"#,
    );
    config.inherited.extend(
        [
            ("TERM", "dumb"),
            ("SSH_CONNECTION", "1.2.3.4"),
            ("TMUX", "/tmp/tmux"),
            ("KITTY_PID", "9"),
            ("WEZTERM_PANE", "3"),
            ("FOO", "bar"),
        ]
        .map(|(name, value)| (name.into(), value.into())),
    );
    let host = sandbox.start(config);
    let mut client = open(&host, watch());
    assert!(client.wait_screen(WAIT, |text| text.contains("KITTY=")));
    let text = client.mirror.screen().contents();
    assert!(
        text.contains("T=xterm-256color C=truecolor S=envs F=bar"),
        "{text}"
    );
    assert!(
        text.contains("SSH=[unset] TMUX=[unset] KITTY=[unset] WEZ=[unset]"),
        "{text}"
    );
}

#[test]
fn a_client_that_stops_reading_is_closed_and_the_others_keep_getting_output() {
    let sandbox = Sandbox::new();
    let script = r"stty -echo; echo READY; n=0; while read x; do
        head -c 262144 /dev/zero | tr '\0' a
        n=$((n + 1)); printf '\r\nburst-%d.\r\n' $n
    done";
    let mut config = sandbox.config(&session("flood"), script);
    config.timing.write_stall = NEVER;
    let host = sandbox.start(config);
    let mut stalled = open(&host, watch());
    let mut reading = open(&host, watch());
    let mut control = open(&host, Role::Control);
    assert!(reading.wait_screen(WAIT, |text| text.contains("READY")));
    let mut bursts = 0;
    let mut burst = |reading: &mut Conn| {
        bursts += 1;
        reading.send(&Command::Inject(
            Payload::new(b"\n".to_vec()).expect("fits"),
        ));
        let marker = format!("burst-{bursts}.");
        assert!(
            reading.wait_screen(WAIT, |text| text.contains(&marker)),
            "the client that reads stopped getting output at {marker}"
        );
    };
    let closed = (0..200).any(|_| {
        burst(&mut reading);
        !seated(&mut control, &stalled)
    });
    assert!(closed, "the client that reads nothing was never closed");
    burst(&mut reading);
    assert!(stalled.wait_closed(WAIT));
}

fn seated(control: &mut Conn, client: &Conn) -> bool {
    control
        .clients()
        .as_slice()
        .iter()
        .any(|info| info.client == client.welcome.you)
}

#[test]
fn the_socket_is_private_to_its_owner() {
    use std::os::unix::fs::PermissionsExt;
    let sandbox = Sandbox::new();
    let host = sandbox.host("private", IDLES);
    let mode = |path: &std::path::Path| {
        std::fs::metadata(path).expect("stat").permissions().mode() & 0o777
    };
    assert_eq!(mode(host.socket.as_path()), 0o600);
    assert_eq!(mode(&sandbox.files.record(&session("private"))), 0o600);
    assert_eq!(mode(&sandbox.files.log(&session("private"))), 0o600);
}

#[test]
fn a_client_that_arrives_during_a_synchronized_update_gets_the_finished_frame() {
    let sandbox = Sandbox::new();
    let finish = sandbox.gate("finish");
    let rest = format!(r"{}; printf ' a frame\033[?2026l'; read x", finish.wait());
    let host = mid_update(&sandbox, "sync", NEVER, &rest);
    let hello = agent_host::Hello {
        version: agent_host::PROTOCOL_VERSION,
        role: watch(),
    };
    let dialled = Dialled::send(&host.socket, &hello, &[]).expect("says hello");
    // Gives the host time to see the held client first. That isn't guaranteed,
    // and losing the race can only pass the test unchecked, never fail it.
    open(&host, Role::Control).clients();
    finish.open();
    let mut client = dialled.welcomed().expect("the host welcomes it");
    assert!(client.wait_screen(WAIT, |text| text.contains("half")));
    let first_seen = client.mirror.screen().contents();
    assert!(
        first_seen.contains("half a frame"),
        "the client was let in mid update and saw {first_seen:?}"
    );
}

#[test]
fn a_client_held_for_a_synchronized_update_that_never_ends_is_let_in_after_the_hold() {
    let sandbox = Sandbox::new();
    let hold = Duration::from_millis(300);
    let host = mid_update(&sandbox, "stuck", hold, "read x");
    let started = Instant::now();
    let mut client = open(&host, watch());
    assert!(started.elapsed() >= hold);
    assert!(client.wait_screen(WAIT, |text| text.contains("half")));
}

#[test]
fn a_size_over_the_cap_is_refused_at_every_entry_point_and_the_host_stays_small_and_up() {
    let sandbox = Sandbox::new();
    let host = sandbox.host("huge", IDLES);
    let huge = Role::Window {
        take: Take::Over,
        size: size(20000, 20000),
        colours: None,
    };
    let hello = agent_host::Hello {
        version: agent_host::PROTOCOL_VERSION,
        role: huge,
    };
    assert!(matches!(
        Conn::open_with(&host.socket, &hello),
        Err(OpenError::Refused(HelloRefusal::Malformed))
    ));
    let mut owner = open(&host, window(Take::Over, 24, 80));
    owner.send(&Command::Resize(size(20000, 20000)));
    assert!(owner.wait_closed(WAIT));
    let mut watcher = open(&host, watch());
    watcher.send(&Command::Claim(size(1001, 80)));
    assert!(watcher.wait_closed(WAIT));
    let mut biggest = open(
        &host,
        window(
            Take::Over,
            agent_host::MAX_DIMENSION,
            agent_host::MAX_DIMENSION,
        ),
    );
    assert_eq!(biggest.welcome.size, size(1000, 1000));
    assert_eq!(biggest.clients().as_slice().len(), 1);
}

#[test]
fn a_host_never_unlinks_a_socket_it_did_not_bind_and_a_second_state_directory_cannot_share_one() {
    let sandbox = Sandbox::new();
    let host = sandbox.host("shared", IDLES);
    let other = sandbox.beside();
    let twin = other.config(&session("shared"), "true");
    let refused = agent_session::serve(twin);
    assert!(
        matches!(&refused, Err(error) if error.already_running()),
        "{refused:?}"
    );
    assert!(
        Conn::open(&host.socket, Role::Control).is_ok(),
        "the first host is untouched"
    );
    assert!(
        !other.files.record(&session("shared")).exists(),
        "the refused start left a record"
    );

    let mut control = open(&host, Role::Control);
    let planted = host.socket.as_path().with_extension("planted");
    let listener = std::os::unix::net::UnixListener::bind(&planted).expect("binds");
    std::fs::rename(&planted, host.socket.as_path()).expect("replaces the socket");
    assert!(
        eventually(WAIT, || std::fs::read_to_string(
            sandbox.files.log(&session("shared"))
        )
        .is_ok_and(|log| log.contains("replaced the socket"))),
        "the host never noticed the other socket"
    );
    control.send(&Command::Kill);
    let socket = host.socket.clone();
    assert!(host.finish().is_ok());
    listener.set_nonblocking(true).expect("nonblocking");
    assert!(
        UnixStream::connect(socket.as_path()).is_ok() && listener.accept().is_ok(),
        "the planted socket was unlinked or rebound"
    );
}

#[test]
fn readiness_comes_from_the_host_and_a_failed_start_leaves_nothing_behind() {
    use std::io::Read;
    let sandbox = Sandbox::new();
    let (mut told, pipe) = std::io::pipe().expect("a pipe");
    let mut config = sandbox.config(&session("readies"), IDLES);
    config.ready = Some(std::fs::File::from(std::os::fd::OwnedFd::from(pipe)));
    let socket = sandbox.socket(&session("readies"));
    let thread = std::thread::spawn(move || agent_session::serve(config));
    let mut said = [0u8; 1];
    told.read_exact(&mut said)
        .expect("the host says it is ready");
    assert_eq!(&said, b"R");
    assert!(
        UnixStream::connect(socket.as_path()).is_ok(),
        "ready before the socket was up"
    );
    let mut control = Conn::open(&socket, Role::Control).expect("control");
    control.send(&Command::Kill);
    assert!(thread.join().expect("joins").is_ok());

    let (mut told, pipe) = std::io::pipe().expect("a pipe");
    let mut config = sandbox.config(&session("broken"), "true");
    if let Launch::Command(record) = &mut config.launch {
        record.program = "/no/such/program".into();
    }
    config.ready = Some(std::fs::File::from(std::os::fd::OwnedFd::from(pipe)));
    let socket = sandbox.socket(&session("broken"));
    assert!(agent_session::serve(config).is_err());
    let mut said = String::new();
    told.read_to_string(&mut said).expect("reads");
    assert!(
        said.starts_with('E') && said.contains("/no/such/program"),
        "{said}"
    );
    assert!(!socket.as_path().exists(), "the socket it bound was left");
    assert_eq!(
        probe(&sandbox.files.record(&session("broken"))).expect("probes"),
        Liveness::Unrecorded
    );
}

#[test]
fn starting_a_session_that_has_no_record_makes_none() {
    let sandbox = Sandbox::new();
    let mut config = sandbox.config(&session("nothing"), "true");
    config.launch = agent_session::Launch::Recorded;
    assert!(matches!(
        agent_session::serve(config),
        Err(HostError::Unrecorded)
    ));
    assert_eq!(
        probe(&sandbox.files.record(&session("nothing"))).expect("probes"),
        Liveness::Unrecorded
    );
}

#[test]
fn a_large_paste_reaches_the_program_whole_because_the_sender_waits_instead_of_being_dropped() {
    let sandbox = Sandbox::new();
    let out = sandbox.state.join("pasted");
    std::fs::create_dir_all(&sandbox.state).expect("state dir");
    let host = sandbox.host(
        "paste",
        &format!("stty raw -echo; echo READY; cat > {}", out.display()),
    );
    let mut owner = open(&host, window(Take::Over, 24, 80));
    assert!(owner.wait_screen(WAIT, |text| text.contains("READY")));
    let chunk = 60 * 1024;
    let total = 48 * chunk;
    let data: Vec<u8> = (0..total)
        .map(|n| b'a' + u8::try_from(n % 26).unwrap_or(0))
        .collect();
    for part in data.chunks(chunk) {
        owner.send(&Command::Input(Payload::new(part.to_vec()).expect("fits")));
    }
    assert!(
        eventually(WAIT, || std::fs::metadata(&out)
            .is_ok_and(|m| m.len() >= total as u64)),
        "the program got {:?} of {total} bytes",
        std::fs::metadata(&out).map(|m| m.len())
    );
    assert_eq!(std::fs::read(&out).expect("reads"), data);
}

const BIG_SCROLLBACK: &str = "yes abcdefghijklmnopqrstuvwxyz0123456789abcdefghijklmnopqrstuvwxyz0123456 | head -n 60000; echo scrollback-complete; read x";

fn with_big_scrollback(sandbox: &Sandbox, name: &str) -> agent_session::HostConfig {
    let mut config = sandbox.config(&session(name), BIG_SCROLLBACK);
    config.scrollback = agent_session::ScrollbackCap::bytes(
        std::num::NonZeroU64::new(64 * 1024 * 1024).expect("non-zero"),
    );
    config
}

/// Returns once the host has given back every permit `control` took.
fn wait_for_scrollback(control: &mut Conn) {
    assert!(eventually(WAIT, || control
        .snapshot_text(Scrollback::Screen)
        .contains("scrollback-complete")));
    control.clients();
}

fn full_snapshot() -> Command {
    Command::Snapshot {
        scrollback: Scrollback::Full,
        style: Style::Styled,
    }
}

/// Two clients that asked for a snapshot, read the first frame of it and
/// leave the rest unread.
fn two_deaf_to_their_snapshots(host: &RunningHost) -> Vec<Conn> {
    let mut deaf: Vec<Conn> = (0..2).map(|_| open(host, Role::Control)).collect();
    for conn in &mut deaf {
        conn.send(&full_snapshot());
        assert_eq!(conn.pump(WAIT), Heard::Frame);
        assert!(!conn.snapshot.is_empty(), "no snapshot started");
    }
    deaf
}

#[test]
fn exactly_two_snapshots_are_in_flight_at_once() {
    let sandbox = Sandbox::new();
    let mut config = with_big_scrollback(&sandbox, "snaps");
    config.timing.write_stall = NEVER;
    let host = sandbox.start(config);
    let mut first = open(&host, Role::Control);
    wait_for_scrollback(&mut first);
    let mut deaf = two_deaf_to_their_snapshots(&host);
    for _ in 0..3 {
        let mut refused = open(&host, Role::Control);
        refused.send(&full_snapshot());
        assert_eq!(
            refused.next_event(WAIT),
            Some(HostFrame::Forbidden {
                command: agent_host::CommandKind::Snapshot
            }),
            "two permits are held by clients that stopped reading"
        );
    }
    for conn in &mut deaf {
        assert!(
            conn.wait_event(WAIT, |frame| matches!(frame, HostFrame::SnapshotEnd))
                .is_some(),
            "a snapshot in flight finishes once it is read"
        );
    }
}

#[test]
fn clients_that_never_read_their_snapshots_are_closed_and_free_the_permits() {
    let sandbox = Sandbox::new();
    let mut config = with_big_scrollback(&sandbox, "snapstall");
    // Only the deaf clients can stall: each answer the other one is sent fits
    // in its socket's buffer and is read before it asks again.
    config.timing.write_stall = Duration::from_millis(100);
    let host = sandbox.start(config);
    let mut control = open(&host, Role::Control);
    wait_for_scrollback(&mut control);
    let mut deaf = [(); 2].map(|()| open(&host, Role::Control));
    for conn in &mut deaf {
        conn.send(&full_snapshot());
    }
    assert!(
        eventually(WAIT, || deaf.iter().all(|conn| !seated(&mut control, conn))),
        "a client that read nothing was never closed"
    );
    for conn in &mut deaf {
        assert!(conn.wait_closed(WAIT));
        assert!(
            !conn.events.contains(&HostFrame::SnapshotEnd),
            "its snapshot was sent whole though it read none"
        );
    }
    control.send(&Command::Snapshot {
        scrollback: Scrollback::Screen,
        style: Style::Styled,
    });
    assert_eq!(
        control.next_event(WAIT),
        Some(HostFrame::SnapshotEnd),
        "the permits of clients that read nothing were never given back"
    );
}

#[test]
fn a_control_client_is_not_held_for_a_synchronized_update_and_a_command_sent_with_its_hello_is_handled()
 {
    let sandbox = Sandbox::new();
    let endless = mid_update(&sandbox, "unheld", NEVER, "cat");
    let _control = open(&endless, Role::Control);

    let host = mid_update(&sandbox, "pipelined", Duration::from_millis(500), "cat");
    let hello = agent_host::Hello {
        version: agent_host::PROTOCOL_VERSION,
        role: watch(),
    };
    let inject = Command::Inject(Payload::new(b"pipelined text".to_vec()).expect("fits"));
    let mut client = Dialled::send(&host.socket, &hello, &[inject])
        .expect("says hello")
        .welcomed()
        .expect("the host welcomes it");
    assert!(
        client.wait_screen(WAIT, |text| text.contains("pipelined text")),
        "{}",
        client.mirror.screen().contents()
    );
}

#[test]
fn clients_that_send_input_to_a_program_that_reads_nothing_and_leave_cannot_lock_the_host() {
    let sandbox = Sandbox::new();
    let clogged = |name: &str, input_wait: Duration| {
        let mut config = sandbox.config(&session(name), "stty raw -echo; echo READY; sleep 600");
        config.max_connections = Some(3);
        config.timing.input_wait = input_wait;
        let host = sandbox.start(config);
        let mut ready = open(&host, watch());
        assert!(ready.wait_screen(WAIT, |text| text.contains("READY")));
        drop(ready);
        let megabyte = Payload::new(vec![b'z'; 1000 * 1000]).expect("fits");
        for _ in 0..4 {
            let mut leaver = obtained(WAIT, || Conn::open(&host.socket, watch()).ok())
                .expect("a slot for the next client");
            leaver.send(&Command::Inject(megabyte.clone()));
        }
        host
    };

    let full = clogged("clog", NEVER);
    assert!(
        matches!(Conn::open(&full.socket, watch()), Err(OpenError::Closed)),
        "the host is full of clients waiting on a program that reads nothing"
    );
    let mut control = Conn::open(&full.socket, Role::Control)
        .expect("a control client can always reach a host that is full");
    control.send(&Command::Kill);
    assert!(full.finish().is_ok());

    let freed = clogged("unclog", Duration::from_millis(100));
    assert!(
        eventually(WAIT, || Conn::open(&freed.socket, watch()).is_ok()),
        "the slots of clients that left were never given back"
    );
}

#[test]
fn the_sender_of_a_paste_is_not_read_ahead_of_a_program_that_takes_none_of_it() {
    use std::io::Write;
    const FAR_AHEAD: usize = 4 * 1024 * 1024;
    let sandbox = Sandbox::new();
    let mut config = sandbox.config(&session("backlog"), "stty raw -echo; echo READY; sleep 600");
    config.timing.input_wait = Duration::from_millis(200);
    let host = sandbox.start(config);
    let mut owner = open(&host, window(Take::Over, 24, 80));
    assert!(owner.wait_screen(WAIT, |text| text.contains("READY")));
    let mut stream = UnixStream::connect(host.socket.as_path()).expect("connects");
    let hello = agent_host::Frame::encode(&agent_host::Hello {
        version: agent_host::PROTOCOL_VERSION,
        role: watch(),
    });
    stream.write_all(&hello).expect("hello");
    let frame = agent_host::Frame::encode(&Command::Inject(
        Payload::new(vec![b'q'; 60 * 1024]).expect("fits"),
    ));
    stream.set_write_timeout(Some(WAIT)).expect("timeout");
    let mut taken = 0;
    while taken < FAR_AHEAD && stream.write_all(&frame).is_ok() {
        taken += frame.len();
    }
    assert!(
        taken < FAR_AHEAD,
        "the host read {taken} bytes of input for a program that takes none"
    );
}

#[test]
fn probing_a_socket_by_connecting_and_leaving_does_not_fill_the_log() {
    let sandbox = Sandbox::new();
    let mut config = sandbox.config(&session("probed"), IDLES);
    config.max_connections = Some(1);
    let host = sandbox.start(config);
    for _ in 0..30 {
        drop(UnixStream::connect(host.socket.as_path()).expect("connects"));
        assert!(
            eventually(WAIT, || Conn::open(&host.socket, watch()).is_ok()),
            "the probe's slot was never given back"
        );
    }
    let log = std::fs::read_to_string(sandbox.files.log(&session("probed"))).expect("log");
    assert!(!log.contains("could not be identified"), "{log}");
}

#[test]
fn two_hosts_starting_together_on_a_dead_socket_cannot_both_win() {
    for round in 0..6 {
        let first = Sandbox::new();
        let second = first.beside();
        let name = session(&format!("race{round}"));
        let stale = first.socket(&name);
        drop(std::os::unix::net::UnixListener::bind(stale.as_path()).expect("binds"));
        assert!(stale.as_path().exists());
        // A program another test is spawning can hold the listener until it
        // execs, and both hosts would find the socket answered.
        assert!(eventually(WAIT, || UnixStream::connect(stale.as_path()).is_err()));
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let start = |sandbox: &Sandbox, barrier: std::sync::Arc<std::sync::Barrier>| {
            let config = sandbox.config(&name, "sleep 600");
            std::thread::spawn(move || {
                barrier.wait();
                agent_session::serve(config)
            })
        };
        let one = start(&first, std::sync::Arc::clone(&barrier));
        let two = start(&second, barrier);
        assert!(
            eventually(WAIT, || one.is_finished() || two.is_finished()),
            "round {round}: neither host was refused"
        );
        let mut control = None;
        assert!(eventually(WAIT, || {
            control = Conn::open(&stale, Role::Control).ok();
            control.is_some() || (one.is_finished() && two.is_finished())
        }));
        if let Some(control) = &mut control {
            control.send(&Command::Kill);
        }
        let results = [one.join().expect("joins"), two.join().expect("joins")];
        let started = results.iter().filter(|result| result.is_ok()).count();
        let refused = results
            .iter()
            .filter(|result| matches!(result, Err(error) if error.already_running()))
            .count();
        assert_eq!((started, refused), (1, 1), "round {round}: {results:?}");
    }
}

#[test]
fn a_screen_whose_replay_is_larger_than_a_queue_still_replays_to_a_new_client() {
    let sandbox = Sandbox::new();
    let gate = sandbox.gate("done");
    let script = format!(
        r#"awk 'BEGIN {{ for (r = 0; r < 700; r++) {{ s = ""; for (c = 0; c < 700; c++) s = s sprintf("\033[38;5;%dm.", (r * 7 + c) % 256); print s }} }}'; echo FINISHED; {}"#,
        gate.wait()
    );
    let mut config = sandbox.config(&session("big"), &script);
    config.size = size(700, 700);
    let host = sandbox.start(config);
    let mut control = open(&host, Role::Control);
    assert!(eventually(WAIT, || control
        .snapshot_text(Scrollback::Screen)
        .contains("FINISHED")));
    let mut first = open(&host, watch());
    let mut second = open(&host, watch());
    for client in [&mut first, &mut second] {
        assert!(client.wait_screen(WAIT, |text| text.contains("FINISHED")));
    }
    assert!(
        first.output_bytes > 4 * 1024 * 1024,
        "the replay was only {} bytes, so it didn't test the queue's cap",
        first.output_bytes
    );
    assert_eq!(
        screen_differences(first.mirror.screen(), second.mirror.screen()),
        Vec::<String>::new()
    );
    gate.open();
}
