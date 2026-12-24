//! Starting an agent with no terminal attached, with a harness that runs, one
//! that can't be run and one that can't be worked out.

use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};

use agent_core::ports::Store;
use agent_session::testing::{WAIT, eventually};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};

#[path = "support/git.rs"]
mod git;
#[path = "support/hosts.rs"]
mod hosts;
#[path = "support/pty.rs"]
mod pty;
mod support;

use git::git_at;
use hosts::HostDir;
use pty::exit_of;

const AGENT: &str = env!("CARGO_BIN_EXE_agent");

struct Scratch(HostDir);

impl Scratch {
    fn new() -> Self {
        let scratch = Self(HostDir::new());
        let work = scratch.work();
        std::fs::create_dir_all(scratch.path("home/.claude")).expect("creates");
        std::fs::create_dir_all(&work).expect("creates");
        git_at(&work, 50, &["init", "-q", "-b", "main"]);
        git_at(&work, 50, &["commit", "-q", "--allow-empty", "-m", "init"]);
        git_at(&work, 50, &["branch", "topic"]);
        scratch
    }

    fn path(&self, rest: &str) -> PathBuf {
        self.0.path().join(rest)
    }

    fn work(&self) -> PathBuf {
        self.path("work")
    }

    fn harness(&self, interpreter: &str) {
        let written = self.path("claude.sh");
        let script = format!(
            "#!{interpreter}\nprintf '%s\\n' \"$@\" > '{started}.new'\nenv >> '{started}.new'\n\
             mv '{started}.new' '{started}'\nexec cat\n",
            started = self.started().display()
        );
        std::fs::write(&written, script).expect("writes");
        std::fs::set_permissions(&written, std::fs::Permissions::from_mode(0o755)).expect("chmods");
        let copied = self.path("claude.new");
        support::install(&written, &copied);
        std::fs::rename(&copied, self.path("claude")).expect("renames");
    }

    fn runs(&self) {
        self.harness("/bin/sh");
    }

    /// The file is there and executable, so only the exec finds out.
    fn cant_be_run(&self) {
        self.harness("/no/such/interpreter");
    }

    fn started(&self) -> PathBuf {
        self.path("started")
    }

    /// The arguments and environment the harness was last run with.
    fn launched_with(&self) -> String {
        assert!(eventually(WAIT, || self.started().exists()));
        let launched = std::fs::read_to_string(self.started()).expect("reads");
        std::fs::remove_file(self.started()).expect("removes");
        launched
    }

    fn sockets_left(&self) -> Vec<std::ffi::OsString> {
        std::fs::read_dir(self.0.runtime())
            .expect("lists")
            .flatten()
            .map(|entry| entry.file_name())
            .filter(|name| name.to_string_lossy().starts_with('.'))
            .collect()
    }

    fn projects(&self) -> PathBuf {
        self.path("home/.claude/projects")
    }

    fn agent(&self, args: &[&str]) -> Output {
        Command::new(AGENT)
            .args(args)
            .envs(self.env())
            .env_remove("AGENT_SESSION")
            .current_dir(self.work())
            .output()
            .expect("runs")
    }

    fn env(&self) -> [(&str, PathBuf); 6] {
        [
            ("HOME", self.path("home")),
            ("XDG_STATE_HOME", self.path("state")),
            ("XDG_CONFIG_HOME", self.path("config")),
            ("AGENT_WORKTREES", self.path("wt")),
            ("AGENT_RUNTIME_DIR", self.0.runtime()),
            ("AGENT_CLAUDE", self.path("claude")),
        ]
    }

    /// Runs it in a terminal until it ends, and gives what it showed.
    fn agent_in_a_terminal(&self, args: &[&str]) -> (String, u32) {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 500,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("a pty");
        let mut command = CommandBuilder::new(AGENT);
        command.args(args);
        for (key, value) in self.env() {
            command.env(key, value);
        }
        command.env_remove("AGENT_SESSION");
        command.cwd(self.work());
        let mut child = pair.slave.spawn_command(command).expect("runs");
        drop(pair.slave);
        let mut screen = pair.master.try_clone_reader().expect("a reader");
        let reading = std::thread::spawn(move || {
            let mut shown = Vec::new();
            let _ = screen.read_to_end(&mut shown);
            shown
        });
        let code = exit_of(child.as_mut()).exit_code();
        drop(pair.master);
        (said(&reading.join().expect("reads")), code)
    }

    fn state_of(&self, agent: &str) -> String {
        let listed = said(&self.agent(&["ls"]).stdout);
        listed
            .lines()
            .map(|line| line.split_whitespace().collect::<Vec<_>>())
            .find_map(|row| (row[1] == agent).then(|| row[2].to_owned()))
            .unwrap_or_else(|| panic!("{agent} isn't in {listed}"))
    }
}

fn said(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim().to_string()
}

#[track_caller]
fn assert_runs(out: &Output, agent: &str) {
    assert_eq!(
        (said(&out.stdout), said(&out.stderr)),
        (
            format!("agent: {agent} is running. Attach with `agent attach {agent}`"),
            String::new()
        )
    );
    assert!(out.status.success());
}

#[track_caller]
fn assert_fails(out: &Output, why: &str) {
    assert_eq!(
        (said(&out.stdout), said(&out.stderr)),
        (String::new(), format!("Error: {why}"))
    );
    assert_eq!(out.status.code(), Some(1));
}

fn not_run(scratch: &Scratch, agent: &str) -> String {
    format!(
        "{agent} didn't start: running {}: No such file or directory (os error 2)",
        scratch.path("claude").display()
    )
}

#[test]
fn an_agent_whose_harness_runs_is_running_and_its_harness_is_told_nothing_of_the_wait() {
    let scratch = Scratch::new();
    scratch.runs();
    assert_runs(&scratch.agent(&["attach", "fix", "-e", "do it"]), "fix");
    let launched = scratch.launched_with();
    assert!(launched.contains("do it"), "{launched}");
    assert!(launched.contains("AGENT_SESSION=fix"), "{launched}");
    assert!(!launched.contains("AGENT_HANDOVER"), "{launched}");
    assert_eq!(scratch.sockets_left(), Vec::<std::ffi::OsString>::new());
}

const KEPT: &str = ". Its prompt is sent when it starts";

#[test]
fn every_command_that_starts_an_agent_says_why_its_harness_couldnt_be_run() {
    let scratch = Scratch::new();
    scratch.cant_be_run();
    for (args, agent, kept) in [
        (&["attach", "fix", "--no-prompt"][..], "fix", ""),
        (&["attach", "fix", "--headless"], "fix", ""),
        (&["attach", "fix", "-e", "do it"], "fix", KEPT),
        (&["restart", "fix"], "fix", KEPT),
        (&["checkout", "topic"], "topic", ""),
        (&["repo"], "work", ""),
        (&["attach", "work"], "work", ""),
    ] {
        let why = not_run(&scratch, agent) + kept;
        assert_fails(&scratch.agent(args), &why);
        assert_eq!(scratch.state_of(agent), "exited");
    }
}

#[test]
fn a_failed_start_is_reported_instead_of_attached_in_a_terminal() {
    let scratch = Scratch::new();
    scratch.cant_be_run();
    let shown = scratch.agent_in_a_terminal(&["attach", "fix", "--no-prompt"]);
    let why = not_run(&scratch, "fix");
    let shown_first = format!("agent: starting fix\r\nError: {why}");
    assert_eq!(shown, (shown_first, 1));
}

#[test]
fn headless_prints_how_to_attach_a_session_whose_harness_runs() {
    let scratch = Scratch::new();
    scratch.runs();
    let printed = said(&scratch.agent(&["attach", "fix", "--headless"]).stdout);
    assert!(printed.starts_with("headless_session:fix\n"), "{printed}");
    assert!(printed.contains("\nheadless_arg:attach"), "{printed}");
    assert!(!printed.contains("--start"), "{printed}");
    assert_eq!(scratch.state_of("fix"), "live");
}

#[test]
fn a_failed_first_start_keeps_the_intro_and_the_task_for_the_next_one() {
    let scratch = Scratch::new();
    scratch.runs();
    std::fs::write(scratch.projects(), "").expect("writes");
    let why = "looking for a conversation to resume: Not a directory (os error 20)";
    assert_fails(
        &scratch.agent(&["attach", "fix", "-e", "do it"]),
        &format!("fix didn't start: {why}{KEPT}"),
    );
    assert_eq!(scratch.state_of("fix"), "exited");

    std::fs::remove_file(scratch.projects()).expect("removes");
    assert_runs(&scratch.agent(&["attach", "fix"]), "fix");
    let launched = scratch.launched_with();
    assert!(launched.contains("git checkout -b"), "{launched}");
    assert!(launched.contains("do it"), "{launched}");
}

#[test]
fn a_new_prompt_after_a_failed_start_is_the_one_sent() {
    let scratch = Scratch::new();
    scratch.cant_be_run();
    let failed = scratch.agent(&["attach", "fix", "-e", "the old one"]);
    assert_fails(&failed, &(not_run(&scratch, "fix") + KEPT));
    assert_eq!(scratch.state_of("fix"), "exited");
    scratch.runs();
    let again = scratch.agent(&["attach", "fix", "-e", "the new one"]);
    assert_runs(&again, "fix");
    let launched = scratch.launched_with();
    assert!(launched.contains("git checkout -b"), "{launched}");
    assert!(launched.contains("the new one"), "{launched}");
    assert!(!launched.contains("the old one"), "{launched}");
}

#[test]
fn a_restart_that_fails_leaves_an_agent_that_can_be_restarted() {
    let scratch = Scratch::new();
    scratch.runs();
    assert_runs(&scratch.agent(&["attach", "topic", "--no-prompt"]), "topic");
    scratch.launched_with();
    scratch.cant_be_run();
    let failed = scratch.agent(&["restart", "topic", "--force"]);
    assert_fails(&failed, &not_run(&scratch, "topic"));
    assert_eq!(scratch.state_of("topic"), "exited");
    scratch.runs();
    let restarted = scratch.agent(&["restart", "topic"]);
    assert_eq!(said(&restarted.stdout), "agent restart: restarted topic");
    assert!(scratch.launched_with().contains("git checkout -b"));
    assert_eq!(scratch.state_of("topic"), "live");
}

#[test]
fn a_harness_that_couldnt_be_run_ends_its_agents_record() {
    let scratch = Scratch::new();
    scratch.cant_be_run();
    scratch.agent(&["attach", "fix", "--no-prompt"]);
    let store = agent_store::FsStore::new(scratch.path("state/agent"));
    let activity = store.activity(&"fix".parse().expect("a name"));
    let state = activity.expect("reads").expect("was launched").state;
    assert_eq!(state, agent_core::activity::State::Exited);
}
