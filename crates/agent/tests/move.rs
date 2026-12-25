//! `agent move` of agents started by `agent new`, in a scratch home, state,
//! worktrees root and runtime directory.

use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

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

/// A listed repo `repos/api`, and a harness that reports it is idle, then
/// runs until `stop-<session>` is there. The agent `no-repo-busy` then reports
/// a prompt, and `no-repo-self` moves itself to the name `selfmade` once `go`
/// is there.
struct Scratch(HostDir);

impl Scratch {
    fn new() -> Self {
        let scratch = Self(HostDir::new());
        std::fs::create_dir_all(scratch.path("home/.claude")).expect("creates");
        std::fs::write(
            scratch.path("home/.gitconfig"),
            "[user]\n\tname = T\n\temail = t@example.com\n",
        )
        .expect("writes");
        let api = scratch.path("repos/api");
        std::fs::create_dir_all(&api).expect("creates");
        git_at(&api, 50, &["init", "-q", "-b", "main"]);
        git_at(&api, 50, &["commit", "-q", "--allow-empty", "-m", "init"]);
        scratch.ran(&["add", api.to_str().expect("utf-8")]);
        let at = scratch.path("");
        let at = at.display();
        claude::stand_in(
            &scratch.path(""),
            &format!(
                "#!/bin/sh\n[ \"$1\" = -p ] && exit 1\n\
                 echo '{{\"hook_event_name\":\"Stop\"}}' | '{AGENT}' event \"$AGENT_SESSION\"\n\
                 case \"$PWD\" in */.no-repo/no-repo-busy)\n\
                 echo '{{\"hook_event_name\":\"UserPromptSubmit\",\"prompt\":\"go\"}}' | '{AGENT}' event \"$AGENT_SESSION\" ;;\n\
                 esac\n\
                 : > \"{at}up-$AGENT_SESSION\"\n\
                 case \"$PWD\" in */.no-repo/no-repo-self)\n\
                 while [ ! -f '{at}go' ]; do sleep 0.05; done\n\
                 cd /\n\
                 '{AGENT}' move selfmade < /dev/null > '{at}self' 2>&1\n\
                 echo \"exit $?\" >> '{at}self' ;;\nesac\n\
                 while [ ! -f \"{at}stop-$AGENT_SESSION\" ]; do sleep 0.05; done\n"
            ),
        );
        scratch
    }

    /// With no links in it, as a process sees its own directory.
    fn path(&self, rest: &str) -> PathBuf {
        let base = self.0.path().canonicalize().expect("exists");
        base.join(rest)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(AGENT);
        command
            .args(args)
            .envs(claude::env(&self.path(""), self.0.runtime()))
            .env_remove("AGENT_SESSION")
            .stdin(Stdio::null())
            .current_dir(self.path(""));
        command
    }

    fn agent(&self, args: &[&str]) -> Output {
        self.command(args).output().expect("runs")
    }

    /// What it printed, having succeeded.
    fn ran(&self, args: &[&str]) -> String {
        let output = self.agent(args);
        assert!(output.status.success(), "{}", text(&output.stderr));
        text(&output.stdout)
    }

    /// Why it failed.
    fn refused(&self, args: &[&str]) -> String {
        let output = self.agent(args);
        assert!(!output.status.success(), "{}", text(&output.stdout));
        text(&output.stderr)
    }

    /// Starts the agent `no-repo-<task>` and gives its folder.
    fn new_agent(&self, task: &str) -> PathBuf {
        self.ran(&["new", task]);
        let up = self.path(&format!("up-no-repo-{task}"));
        assert!(eventually(WAIT, || up.exists()));
        self.path("wt/.no-repo").join(format!("no-repo-{task}"))
    }

    fn errors(&self) -> String {
        std::fs::read_to_string(self.path("state/agent/errors.log")).unwrap_or_default()
    }

    /// Runs it in a terminal, answering `answer` to a question, and gives
    /// all it showed and whether it succeeded.
    fn in_a_terminal(&self, args: &[&str], answer: &str) -> (String, bool) {
        let mut command = CommandBuilder::new(AGENT);
        command.args(args);
        for (key, value) in claude::env(&self.path(""), self.0.runtime()) {
            command.env(key, value);
        }
        command.env_remove("AGENT_SESSION");
        command.cwd(self.path(""));
        let answer = format!("{answer}\r");
        let mut answered = false;
        let (shown, status) = in_a_terminal(command, move |shown, keys| {
            if !answered && shown.contains("[y/N] ") {
                keys.write_all(answer.as_bytes()).expect("answers");
                answered = true;
            }
        });
        (shown.replace('\r', ""), status.success())
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim_end().to_string()
}

fn write(folder: &std::path::Path, files: &[&str]) {
    for file in files {
        std::fs::write(folder.join(file), "four").expect("writes");
    }
}

#[test]
fn a_move_says_what_goes_where_and_the_agent_runs_in_the_new_repo() {
    let scratch = Scratch::new();
    let folder = scratch.new_agent("stats");
    write(&folder, &["fetch.py", "data.csv", ".env"]);
    let to = scratch.path("repos/stats");
    let dest = to.to_str().expect("utf-8");

    let said = scratch.ran(&["move", "no-repo-stats", dest]);

    assert_eq!(
        said,
        format!(
            "agent move: no-repo-stats to {dest}, as stats\n\
             \x20 first commit: 2 files, 8 bytes\n\
             \x20 left out:\n\
             \x20   .env: looks like a secret\n\
             \x20 stops its session\n\
             agent move: no-repo-stats is now in {dest}, as stats\n\
             agent: stats is running. Attach with `agent attach stats`\n\
             agent move: Claude Code will ask you to trust the new folder"
        )
    );
    assert!(!folder.exists() && to.join(".git").is_dir() && to.join(".env").exists());
}

#[test]
fn a_destination_alone_moves_the_agent_whose_folder_it_is_run_in() {
    let scratch = Scratch::new();
    let folder = scratch.new_agent("stats");
    let inside = folder.join("deep/er");
    std::fs::create_dir_all(&inside).expect("creates");
    write(&inside, &["notes.md"]);

    let moved = scratch
        .command(&["move", "named"])
        .current_dir(&inside)
        .output()
        .expect("runs");

    assert!(moved.status.success(), "{}", text(&moved.stderr));
    let to = scratch.path("repos/named");
    assert!(!folder.exists() && to.join("deep/er/notes.md").exists());
}

#[test]
fn a_name_alone_goes_where_the_listed_repos_are_and_a_long_left_out_list_is_counted() {
    let scratch = Scratch::new();
    let folder = scratch.new_agent("stats");
    for at in 10..22 {
        write(&folder, &[&format!(".env.{at}")]);
    }

    let said = scratch.ran(&["move", "no-repo-stats", "named"]);

    let to = scratch.path("repos/named");
    let first = format!("agent move: no-repo-stats to {}, as named\n", to.display());
    assert!(said.starts_with(&first), "{said}");
    assert!(said.contains("\n  first commit: no files\n"), "{said}");
    assert!(said.contains(".env.19: looks like a secret\n    and 2 more\n"));
    assert!(!said.contains(".env.20"), "{said}");
    assert!(to.join(".git").is_dir());
}

#[test]
fn a_destination_that_exists_an_agent_with_a_repo_and_no_usual_directory_are_refused() {
    let scratch = Scratch::new();
    let folder = scratch.new_agent("stats");
    let taken = scratch.path("repos/api");

    let exists = scratch.refused(&["move", "no-repo-stats", taken.to_str().expect("utf-8")]);
    let why = format!("{} already exists. Move it aside first", taken.display());
    assert_eq!(exists, format!("Error: {why}"));
    assert!(scratch.errors().contains(&format!("agent move: {why}")));

    let has_repo = scratch.refused(&["move", "api", "elsewhere"]);
    assert_eq!(has_repo, "Error: api already has a repo");

    scratch.ran(&["forget", taken.to_str().expect("utf-8")]);
    let no_repos = scratch.refused(&["move", "no-repo-stats", "named"]);
    assert_eq!(
        no_repos,
        "Error: can't tell which directory to put \"named\" in. Give a path"
    );
    assert!(folder.exists());
}

#[test]
fn a_working_agent_is_only_interrupted_with_force() {
    let scratch = Scratch::new();
    let folder = scratch.new_agent("busy");

    let refused = scratch.refused(&["move", "no-repo-busy", "named"]);
    assert_eq!(
        refused,
        "Error: not moving no-repo-busy: it is working (re-run with --force to interrupt it)"
    );
    assert!(folder.exists());

    let said = scratch.ran(&["move", "no-repo-busy", "named", "--force"]);
    assert!(
        said.contains("stops its session, and it is working"),
        "{said}"
    );
    assert!(!folder.exists());
}

#[test]
fn in_a_terminal_it_asks_unless_forced() {
    let scratch = Scratch::new();
    let folder = scratch.new_agent("stats");

    let (shown, moved) = scratch.in_a_terminal(&["move", "no-repo-stats", "named"], "n");
    assert!(!moved && shown.contains("Move it? [y/N] "), "{shown}");
    assert!(shown.contains("not moving no-repo-stats"), "{shown}");
    assert!(folder.exists());

    let (shown, moved) = scratch.in_a_terminal(&["move", "no-repo-stats", "named", "-f"], "n");
    assert!(moved && !shown.contains("[y/N]"), "{shown}");
    assert!(!folder.exists());
}

#[test]
fn an_agent_moves_itself_through_a_process_that_outlives_its_session() {
    let scratch = Scratch::new();
    let folder = scratch.new_agent("self");
    write(&folder, &["notes.md"]);

    std::fs::write(scratch.path("go"), "").expect("writes");

    let up = scratch.path("up-selfmade");
    assert!(eventually(WAIT * 3, || up.exists()), "{}", scratch.errors());
    let to = scratch.path("repos/selfmade");
    let said = std::fs::read_to_string(scratch.path("self")).unwrap_or_default();
    assert!(
        said.contains(&format!("no-repo-self to {}, as selfmade\n", to.display())),
        "{said}"
    );
    assert!(
        said.contains("moving no-repo-self in the background"),
        "{said}"
    );
    assert!(said.contains("trust the new folder"), "{said}");
    assert!(!folder.exists() && to.join("notes.md").exists());
    assert_eq!(scratch.errors(), "");
}

#[test]
fn an_agent_that_doesnt_start_where_it_was_moved_is_said_with_why() {
    let scratch = Scratch::new();
    scratch.new_agent("stats");
    claude::stand_in(&scratch.path(""), "#!/no/such/interpreter\n");

    let output = scratch.agent(&["move", "no-repo-stats", "named"]);

    assert!(!output.status.success());
    let said = text(&output.stdout);
    assert!(!said.contains("trust"), "{said}");
    let failed = text(&output.stderr);
    let to = scratch.path("repos/named");
    let moved = format!("Error: moved to {}\n", to.display());
    assert!(failed.starts_with(&moved), "{failed}");
    assert!(failed.contains("named didn't start: running "), "{failed}");
    assert!(to.join(".git").is_dir());
    let noted = format!("agent move: moved to {}: named didn't start", to.display());
    assert!(scratch.errors().contains(&noted), "{}", scratch.errors());
}

#[test]
fn finishing_a_move_that_was_cut_short_says_only_that() {
    let scratch = Scratch::new();
    let folder = scratch.new_agent("stats");
    std::fs::write(scratch.path("stop-no-repo-stats"), "").expect("writes");
    let exited = || scratch.ran(&["ls"]).contains("exited");
    assert!(eventually(WAIT, exited));
    let to = scratch.path("repos/named");
    let record = scratch.path("state/agent/records/no-repo-stats.json");
    let text = std::fs::read_to_string(&record).expect("reads");
    let mut json: serde_json::Value = serde_json::from_str(&text).expect("parses");
    json["moved"] = serde_json::json!({ "leaving": {
        "to": to,
        "folder": std::fs::metadata(&folder).expect("reads").ino(),
        "since": { "secs_since_epoch": 0, "nanos_since_epoch": 0 },
    }});
    std::fs::write(&record, json.to_string()).expect("writes");
    std::fs::rename(&folder, &to).expect("renames");
    git_at(&to, 60, &["init", "-q"]);
    std::fs::remove_file(scratch.path("stop-no-repo-stats")).expect("removes");

    let said = scratch.ran(&["move", "no-repo-stats", to.to_str().expect("utf-8")]);

    let first = format!(
        "agent move: finishing the move of no-repo-stats to {to}, as named\n\
         agent move: no-repo-stats is now in {to}, as named\n",
        to = to.display()
    );
    assert!(said.starts_with(&first), "{said}");
}
