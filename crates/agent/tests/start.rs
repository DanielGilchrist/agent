//! Starting an agent with no terminal attached, with a harness that runs and
//! one that can't be run.

use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

use agent_core::ports::Store;
use agent_session::testing::{WAIT, eventually};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};

#[path = "support/claude.rs"]
mod claude;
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
        let script = format!(
            "#!{interpreter}\nprintf '%s\\n' \"$@\" > '{started}.new'\nenv >> '{started}.new'\n\
             mv '{started}.new' '{started}'\nexec cat\n",
            started = self.started().display()
        );
        claude::stand_in(self.0.path(), &script);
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

    fn agent(&self, args: &[&str]) -> Output {
        self.agent_in(&self.work(), args).output().expect("runs")
    }

    fn agent_in(&self, dir: &Path, args: &[&str]) -> Command {
        let mut command = Command::new(AGENT);
        command
            .args(args)
            .envs(self.env())
            .env_remove("AGENT_SESSION")
            .current_dir(dir);
        command
    }

    fn env(&self) -> [(&'static str, PathBuf); 6] {
        claude::env(self.0.path(), self.0.runtime())
    }

    /// Runs it in a terminal until it ends, and gives what it showed.
    fn agent_in_a_terminal(&self, args: &[&str]) -> (String, u32) {
        self.agent_in_a_terminal_with(args, &[])
    }

    fn agent_in_a_terminal_with(&self, args: &[&str], env: &[(&str, &Path)]) -> (String, u32) {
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
        for (key, value) in env {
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
    scratch.cant_be_run();
    let failed = scratch.agent(&["attach", "fix", "-e", "do it"]);
    assert_fails(&failed, &(not_run(&scratch, "fix") + KEPT));
    assert_eq!(scratch.state_of("fix"), "exited");

    scratch.runs();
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

/// The id its harness was told its conversation by.
fn conversation(launched: &str) -> String {
    let mut args = launched.lines();
    args.find(|arg| *arg == "--session-id").expect("is named");
    args.next().expect("an id").to_owned()
}

#[test]
fn a_quick_agent_runs_in_the_subfolder_itself_with_only_the_users_prompt() {
    let scratch = Scratch::new();
    scratch.runs();
    let docs = scratch.work().join("docs");
    std::fs::create_dir(&docs).expect("creates");
    let quick = scratch.agent(&["quick", "is it raining", "--in", "docs"]);
    assert_runs(&quick, "work-2");
    let launched = scratch.launched_with();
    let docs = docs.canonicalize().expect("exists");
    assert!(launched.contains(&format!("\nPWD={}\n", docs.display())));
    assert!(launched.contains("\nis it raining\n"), "{launched}");
    assert!(!launched.contains("git checkout -b"), "{launched}");
    let listed = said(&scratch.agent(&["ls"]).stdout);
    assert!(listed.contains(&docs.display().to_string()), "{listed}");
}

#[test]
fn a_quick_agent_outside_a_repo_resumes_its_own_conversation_and_is_removed_by_name() {
    let scratch = Scratch::new();
    scratch.runs();
    let folder = scratch.path("weather");
    std::fs::create_dir(&folder).expect("creates");
    let started = scratch.agent_in(&folder, &["quick", "--headless"]).output();
    let printed = said(&started.expect("runs").stdout);
    assert!(
        printed.starts_with("headless_session:weather-2\n"),
        "{printed}"
    );
    let own = conversation(&scratch.launched_with());
    let restarted = scratch.agent(&["restart", "weather-2", "--force"]);
    assert_eq!(
        said(&restarted.stdout),
        "agent restart: restarted weather-2",
        "{restarted:?}"
    );
    assert_eq!(conversation(&scratch.launched_with()), own);

    let removed = scratch.agent(&["rm", "weather-2"]);
    assert!(removed.status.success(), "{removed:?}");
    for kept in [
        "records/weather-2.json",
        "activity/weather-2.json",
        "scratch/weather-2",
    ] {
        assert!(!scratch.path("state/agent").join(kept).exists(), "{kept}");
    }
    assert!(folder.is_dir());
}

#[test]
fn quick_agents_started_at_once_get_names_of_their_own() {
    let scratch = Scratch::new();
    scratch.runs();
    let starting: Vec<_> = (0..4)
        .map(|_| {
            let mut quick = scratch.agent_in(&scratch.work(), &["quick"]);
            quick.stdout(Stdio::piped()).stderr(Stdio::piped());
            quick.spawn().expect("runs")
        })
        .collect();
    let mut said: Vec<String> = starting
        .into_iter()
        .map(|quick| said(&quick.wait_with_output().expect("ends").stdout))
        .collect();
    said.sort();
    let running =
        |n: usize| format!("agent: work-{n} is running. Attach with `agent attach work-{n}`");
    assert_eq!(said, [2, 3, 4, 5].map(running));
}

#[test]
fn a_command_with_no_name_acts_on_the_quick_agent_it_is_run_in() {
    let scratch = Scratch::new();
    scratch.runs();
    for name in ["work-2", "work-3"] {
        assert_runs(&scratch.agent(&["quick"]), name);
    }
    let refused = scratch.agent(&["pin"]);
    assert_fails(
        &refused,
        "several agents are here: work-2, work-3 (pass a name)",
    );
    let mut inside = scratch.agent_in(&scratch.work(), &["pin"]);
    let pinned = inside.env("AGENT_SESSION", "work-3").output();
    assert!(pinned.expect("runs").status.success());
    let pins = std::fs::read_to_string(scratch.path("state/agent/pinned"));
    assert_eq!(pins.expect("reads"), "work-3\n");
}

/// Makes every `git worktree add` in the repo wait until `path("go")` is
/// there, once it has made `path("waiting")`.
fn holds_up_new_worktrees(scratch: &Scratch) {
    let hook = scratch.work().join(".git/hooks/post-checkout");
    std::fs::create_dir_all(hook.parent().expect("a parent")).expect("creates");
    let script = format!(
        "#!/bin/sh\n: > '{}'\nn=0\nwhile [ ! -e '{}' ] && [ $n -lt 600 ]; do sleep 0.05; n=$((n+1)); done\n",
        scratch.path("waiting").display(),
        scratch.path("go").display()
    );
    std::fs::write(&hook, script).expect("writes");
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("sets");
}

fn starting(scratch: &Scratch, args: &[&str]) -> Child {
    let mut command = scratch.agent_in(&scratch.work(), args);
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    command.spawn().expect("runs")
}

#[test]
fn a_name_is_its_new_worktrees_alone_from_before_that_is_made() {
    let scratch = Scratch::new();
    scratch.runs();
    holds_up_new_worktrees(&scratch);
    let first = starting(&scratch, &["attach", "work-2", "--no-prompt"]);
    assert!(eventually(WAIT, || scratch.path("waiting").exists()));
    assert_runs(&scratch.agent(&["quick"]), "work-3");
    assert_fails(
        &scratch.agent(&["checkout", "topic", "--name", "Work-2"]),
        "Work-2 is taken. Another agent is starting under it",
    );
    std::fs::write(scratch.path("go"), "").expect("writes");
    assert_runs(&first.wait_with_output().expect("ends"), "work-2");
}

#[test]
fn a_name_is_let_go_when_its_start_is_killed_though_what_that_started_still_runs() {
    let scratch = Scratch::new();
    scratch.runs();
    holds_up_new_worktrees(&scratch);
    let mut first = starting(&scratch, &["attach", "fix", "--no-prompt"]);
    assert!(eventually(WAIT, || scratch.path("waiting").exists()));
    let store = agent_store::FsStore::new(scratch.path("state/agent"));
    let is_free = || {
        let held = store.hold(&"fix".parse().expect("a name"));
        held.expect("looks").is_some()
    };
    assert!(!is_free());
    first.kill().expect("kills");
    first.wait().expect("ends");
    assert!(is_free());
    std::fs::write(scratch.path("go"), "").expect("writes");
}

#[test]
fn a_quick_agent_whose_session_cant_be_made_leaves_its_name_free() {
    let scratch = Scratch::new();
    scratch.runs();
    std::fs::create_dir_all(scratch.0.runtime()).expect("creates");
    std::fs::set_permissions(scratch.0.runtime(), std::fs::Permissions::from_mode(0o700))
        .expect("sets");
    let in_the_way = scratch.path("state/agent/hosts/work-2.log");
    std::fs::create_dir_all(&in_the_way).expect("creates");
    let failed = scratch.agent(&["quick", "go"]);
    assert!(!failed.status.success(), "{failed:?}");
    let store = agent_store::FsStore::new(scratch.path("state/agent"));
    assert_eq!(store.kept().expect("lists"), []);
    std::fs::remove_dir(&in_the_way).expect("removes");
    assert_runs(&scratch.agent(&["quick"]), "work-2");
}

#[test]
fn a_name_that_is_taken_is_refused_before_the_editor_opens() {
    let scratch = Scratch::new();
    scratch.runs();
    let editor = scratch.path("editor");
    let opened = scratch.path("opened");
    let script = format!("#!/bin/sh\n: > '{}'\n", opened.display());
    std::fs::write(&editor, script).expect("writes");
    std::fs::set_permissions(&editor, std::fs::Permissions::from_mode(0o755)).expect("sets");
    let env = [("EDITOR", editor.as_path()), ("VISUAL", editor.as_path())];
    let (shown, code) = scratch.agent_in_a_terminal_with(&["attach", "work"], &env);
    assert_eq!(code, 1, "{shown}");
    assert!(shown.contains("Run `agent repo` there"), "{shown}");
    assert!(!opened.exists());
    scratch.agent_in_a_terminal_with(&["attach", "fix"], &env);
    assert!(opened.exists());
}

#[test]
fn a_prompt_written_while_its_name_was_taken_is_kept_and_nothing_is_made() {
    let scratch = Scratch::new();
    scratch.runs();
    let editor = scratch.path("editor");
    std::fs::write(
        &editor,
        format!("#!/bin/sh\necho 'my long prompt' > \"$1\"\ncd '{}' && {AGENT} quick < /dev/null > /dev/null\n", scratch.work().display()),
    )
    .expect("writes");
    std::fs::set_permissions(&editor, std::fs::Permissions::from_mode(0o755)).expect("sets");
    let env = [("EDITOR", editor.as_path()), ("VISUAL", editor.as_path())];
    let (shown, code) = scratch.agent_in_a_terminal_with(&["attach", "work-2"], &env);
    assert_eq!(code, 1, "{shown}");
    assert!(
        shown.contains("work-2 is taken. A session has it."),
        "{shown}"
    );
    let (_, kept) = shown
        .split_once("The prompt is kept in ")
        .expect("says where");
    let prompt = std::fs::read_to_string(kept.trim()).expect("is there");
    std::fs::remove_file(kept.trim()).expect("removes");
    assert_eq!(prompt, "my long prompt\n");
    let worktrees = std::fs::read_dir(scratch.path("wt")).into_iter();
    assert_eq!(worktrees.flatten().count(), 0);
}
