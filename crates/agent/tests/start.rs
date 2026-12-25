//! Starting an agent with no terminal attached, with a harness that runs and
//! one that can't be run.

use std::path::PathBuf;
use std::process::{Command, Output};

use agent_core::ports::Store;
use agent_session::testing::{WAIT, eventually};
use portable_pty::CommandBuilder;

#[path = "support/claude.rs"]
mod claude;
#[path = "support/git.rs"]
mod git;
#[path = "support/hosts.rs"]
mod hosts;
#[path = "support/pty.rs"]
mod pty;
mod support;
#[path = "support/terminal.rs"]
mod terminal;

use git::git_at;
use hosts::HostDir;
use terminal::in_a_terminal;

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
        Command::new(AGENT)
            .args(args)
            .envs(self.env())
            .env_remove("AGENT_SESSION")
            .current_dir(self.work())
            .output()
            .expect("runs")
    }

    fn env(&self) -> [(&'static str, PathBuf); 6] {
        claude::env(self.0.path(), self.0.runtime())
    }

    fn agent_in_a_terminal(&self, args: &[&str]) -> (String, u32) {
        self.agent_in_a_watched_terminal(args, |_| {})
    }

    /// Runs it in a terminal until it ends, and gives what it showed. `watch`
    /// is given all it has shown each time there is more.
    fn agent_in_a_watched_terminal(
        &self,
        args: &[&str],
        mut watch: impl FnMut(&str) + Send + 'static,
    ) -> (String, u32) {
        let mut command = CommandBuilder::new(AGENT);
        command.args(args);
        for (key, value) in self.env() {
            command.env(key, value);
        }
        command.env_remove("AGENT_SESSION");
        command.cwd(self.work());
        let (shown, status) = in_a_terminal(command, move |shown, _| watch(shown));
        (shown.trim().to_string(), status.exit_code())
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

const STATS: &str = "pull the github stats";

#[test]
fn a_new_agent_runs_in_an_empty_folder_of_its_own_and_is_told_its_task() {
    let scratch = Scratch::new();
    scratch.runs();
    let task = scratch.path("task.md");
    std::fs::write(&task, format!("{STATS}\nand rank them\n")).expect("writes");
    let from_file = ["new", "--file", task.to_str().expect("UTF-8")];
    for (args, agent) in [
        (&["new", STATS][..], "pull-github-stats"),
        (&from_file, "pull-github-stats-rank-them"),
        (&["new", STATS], "pull-github-stats-2"),
    ] {
        assert_runs(&scratch.agent(args), agent);
        let launched = scratch.launched_with();
        let folder = scratch.path("wt/.no-repo").join(agent);
        let pwd = folder.canonicalize().expect("exists");
        assert!(launched.contains(STATS), "{launched}");
        assert!(launched.contains("with no repo"), "{launched}");
        assert!(
            launched.contains(&format!("PWD={}\n", pwd.display())),
            "{launched}"
        );
        assert_eq!(std::fs::read_dir(folder).expect("lists").count(), 0);
        assert_eq!(scratch.state_of(agent), "live");
    }
}

#[test]
fn a_new_agent_whose_harness_couldnt_be_run_is_listed_and_sent_its_task_when_started_again() {
    let scratch = Scratch::new();
    scratch.cant_be_run();
    let first = "pull-github-stats";
    assert_fails(
        &scratch.agent(&["new", STATS]),
        &(not_run(&scratch, first) + KEPT),
    );
    assert_eq!(scratch.state_of(first), "exited");

    let second = "pull-github-stats-2";
    let shown = scratch.agent_in_a_terminal(&["new", STATS]);
    let why = not_run(&scratch, second) + KEPT;
    let started = format!("agent: starting {second}\r\nError: {why}");
    assert_eq!(shown, (started, 1));

    scratch.runs();
    assert_runs(&scratch.agent(&["attach", first]), first);
    let launched = scratch.launched_with();
    assert!(launched.contains("with no repo"), "{launched}");
    assert!(launched.contains(STATS), "{launched}");
    let removed = scratch.agent(&["rm", second]);
    assert!(removed.status.success(), "{}", said(&removed.stderr));
    assert!(!scratch.path("wt/.no-repo").join(second).exists());
}

#[test]
fn naming_a_repo_never_types_into_an_agent_with_no_repo_of_that_name() {
    let scratch = Scratch::new();
    scratch.runs();
    let agent = "pull-github-stats";
    assert_runs(&scratch.agent(&["new", STATS]), agent);
    let work = scratch.work();
    let work = work.to_str().expect("UTF-8");
    let refused = scratch.agent(&["attach", agent, "-e", "go on", "--repo", work]);
    assert!(!refused.status.success());
    let why = said(&refused.stderr);
    assert!(why.contains("is already the session for"), "{why}");
}

#[test]
fn a_path_given_as_the_repo_that_is_in_none_is_refused_for_a_new_name_and_an_existing_agent() {
    let scratch = Scratch::new();
    scratch.runs();
    assert_runs(&scratch.agent(&["attach", "fix", "--no-prompt"]), "fix");
    let nowhere = scratch.path("nowhere");
    std::fs::create_dir(&nowhere).expect("creates");
    let nowhere = nowhere.to_str().expect("UTF-8");
    for name in ["new", "fix"] {
        assert_fails(
            &scratch.agent(&["attach", name, "--no-prompt", "--repo", nowhere]),
            &format!("{nowhere} is not inside a git repository"),
        );
    }
}

#[test]
fn a_worktree_agent_never_takes_over_what_is_kept_under_its_name_in_another_case() {
    let scratch = Scratch::new();
    scratch.runs();
    let one_off = "pull-github-stats";
    assert_runs(&scratch.agent(&["new", STATS]), one_off);
    let record = scratch.path(&format!("state/agent/records/{one_off}.json"));
    let before = std::fs::read_to_string(&record).expect("reads");

    let attach = |name| scratch.agent(&["attach", name, "--no-prompt"]);
    let refused = attach("Pull-GitHub-Stats");
    assert!(!refused.status.success());
    let why = said(&refused.stderr);
    let whose = format!("{one_off} is already the session for ");
    assert!(why.contains(&whose), "{why}");
    assert_eq!(std::fs::read_to_string(&record).expect("reads"), before);

    let scratches = scratch.path("state/agent/scratch");
    std::fs::create_dir_all(scratches.join("Left")).expect("creates");
    let ignores_case = scratches.join("left").exists();
    let made = attach("left");
    assert_eq!(
        made.status.success(),
        !ignores_case,
        "{}",
        said(&made.stderr)
    );
}

#[test]
fn a_new_agent_is_attached_in_a_terminal() {
    let scratch = Scratch::new();
    let seen = scratch.path("seen");
    let script = format!(
        "#!/bin/sh\necho HARNESS\nuntil [ -e '{}' ]; do sleep 0.05; done\n",
        seen.display()
    );
    claude::stand_in(scratch.0.path(), &script);
    let (shown, _) = scratch.agent_in_a_watched_terminal(&["new", STATS], move |shown| {
        if shown.contains("HARNESS") {
            std::fs::write(&seen, "").expect("writes");
        }
    });
    assert!(shown.contains("HARNESS"), "{shown}");
    assert!(!shown.contains("is running"), "{shown}");
}

#[test]
fn a_task_that_says_nothing_starts_nothing() {
    let scratch = Scratch::new();
    scratch.runs();
    let empty = scratch.path("empty.md");
    std::fs::write(&empty, " \n").expect("writes");
    let empty = empty.to_str().expect("UTF-8");
    for args in [&["new", " "][..], &["new", "--file", empty], &["new"]] {
        assert!(!scratch.agent(args).status.success(), "{args:?}");
    }
    assert!(!scratch.path("wt").exists());
}
