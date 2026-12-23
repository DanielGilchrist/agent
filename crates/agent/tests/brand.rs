//! The `[brand]` table, through the program that reads it.

use std::io::{Read, Write};
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use portable_pty::{CommandBuilder, PtySize, native_pty_system};

fn places(home: &Path) -> [(&'static str, std::path::PathBuf); 6] {
    [
        ("HOME", home.to_path_buf()),
        ("XDG_STATE_HOME", home.join("state")),
        ("XDG_CONFIG_HOME", home.join("config")),
        ("AGENT_WORKTREES", home.join("wt")),
        ("AGENT_RUNTIME_DIR", home.join("run")),
        ("AGENT_CLAUDE", "false".into()),
    ]
}

fn said(brand: &str, args: &[&str]) -> String {
    let home = scratch();
    let config = home.path().join("config/agent");
    std::fs::create_dir_all(&config).expect("creates");
    std::fs::write(config.join("config.toml"), brand).expect("writes");
    let out = Command::new(env!("CARGO_BIN_EXE_agent"))
        .args(args)
        .envs(places(home.path()))
        .env_remove("AGENT_SESSION")
        .current_dir(home.path())
        .output()
        .expect("runs");
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// Under `/tmp`, since a session's socket has to fit a short path.
fn scratch() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("brand")
        .tempdir_in("/tmp")
        .expect("a temp dir")
}

const MINIONS: &str = "[brand]\nagent = ['minion', 'minions']";

#[test]
fn the_word_for_an_agent_is_used_in_output_errors_and_help() {
    assert_eq!(said(MINIONS, &["ls"]), "no minions\n");
    assert!(said(MINIONS, &["restart", "x"]).contains("no minion or session named x"));
    let help = said(MINIONS, &["--help"]);
    assert!(help.contains("List minions by repo"), "{help}");
    assert!(help.contains("Harness for new minions"), "{help}");
    assert!(help.contains("Usage: agent "), "{help}");
    let attach = said(MINIONS, &["attach", "--help"]);
    assert!(attach.contains("First prompt for a new minion"), "{attach}");
}

#[test]
fn a_brand_that_cannot_be_drawn_says_why_and_leaves_the_help_working() {
    let wide = "[brand]\nsymbols = { done = 'ok' }";
    assert!(said(wide, &["ls"]).contains("brand.symbols.done: \"ok\" has to be"));
    assert!(said(wide, &["--help"]).contains("List agents by repo"));
}

#[test]
fn keys_are_explained_in_the_users_words() {
    let explained = said(MINIONS, &["keys", "--explain", "alt-;"]);
    assert!(explained.contains("except minions per"), "{explained}");
}

/// Runs the TUI in `home`, which has one repo with a session that has ended,
/// until a screen `cols` wide shows everything in `wanted`.
fn tui_shows(home: &Path, cols: u16, wanted: &[&str]) {
    const DEADLINE: Duration = Duration::from_secs(10);
    let rows = 30;
    let pair = native_pty_system()
        .openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("a pty");
    let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_agent"));
    command.env_clear();
    command.env("TERM", "xterm-256color");
    for (name, value) in places(home) {
        command.env(name, value);
    }
    command.env("PATH", std::env::var_os("PATH").unwrap_or_default());
    command.cwd(home.join("project"));
    let mut child = pair.slave.spawn_command(command).expect("spawns");
    drop(pair.slave);
    let screen = Arc::new(Mutex::new(vt100::Parser::new(rows, cols, 0)));
    let mut reader = pair.master.try_clone_reader().expect("a reader");
    let mut writer = pair.master.take_writer().expect("a writer");
    let sink = Arc::clone(&screen);
    thread::spawn(move || {
        let mut buffer = [0u8; 8192];
        while let Ok(read @ 1..) = reader.read(&mut buffer) {
            sink.lock().expect("lock").process(&buffer[..read]);
        }
    });
    writer.write_all(b"\x1b[?62;c").expect("writes");
    let started = Instant::now();
    let text = || screen.lock().expect("lock").screen().contents();
    while started.elapsed() < DEADLINE && !wanted.iter().all(|w| text().contains(w)) {
        thread::sleep(Duration::from_millis(20));
    }
    let shown = text();
    child.kill().expect("stops");
    child.wait().expect("ends");
    for wanted in wanted {
        assert!(shown.contains(wanted), "no {wanted:?} in\n{shown}");
    }
}

#[test]
fn the_tui_has_the_users_word_and_symbols_and_makes_room_for_a_long_word() {
    let home = scratch();
    let config = home.path().join("config/agent");
    std::fs::create_dir_all(&config).expect("creates");
    std::fs::write(
        config.join("config.toml"),
        "[brand]\nagent = ['companion', 'coding companion']\nsymbols = { exited = 'z' }",
    )
    .expect("writes");
    let project = home.path().join("project");
    let git = Command::new("git")
        .args(["init", "-q"])
        .arg(&project)
        .status()
        .expect("runs git");
    assert!(git.success());
    let started = Command::new(env!("CARGO_BIN_EXE_agent"))
        .arg("repo")
        .envs(places(home.path()))
        .env_remove("AGENT_SESSION")
        .current_dir(&project)
        .output()
        .expect("runs");
    assert!(started.status.success(), "{started:?}");
    tui_shows(
        home.path(),
        220,
        &["Coding companion · project · Pinned ─", "z project"],
    );
    tui_shows(home.path(), 160, &["[1] Coding companion ─"]);
}
