//! `agent rm` against a real repo and worktree, in a scratch home, state,
//! worktrees root and runtime directory.

use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use agent_session::testing::{WAIT, eventually};

#[path = "support/git.rs"]
mod git;
#[path = "support/hosts.rs"]
mod hosts;
mod support;

use git::git_at;
use hosts::HostDir;

const AGENT: &str = env!("CARGO_BIN_EXE_agent");

struct Scratch {
    dir: tempfile::TempDir,
    hosts: HostDir,
}

impl Scratch {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("a temp dir");
        let scratch = Self {
            dir,
            hosts: HostDir::new(),
        };
        for sub in ["home", "config"] {
            std::fs::create_dir_all(scratch.path(sub)).expect("creates");
        }
        scratch
    }

    /// With no links in it, as a process sees its own directory.
    fn path(&self, rest: &str) -> PathBuf {
        let base = self.dir.path().canonicalize().expect("exists");
        base.join(rest)
    }

    fn agent(&self, args: &[&str]) -> Output {
        self.command(args).output().expect("runs")
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(AGENT);
        command
            .args(args)
            .env("HOME", self.path("home"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("AGENT_WORKTREES", self.path("wt"))
            .env("AGENT_RUNTIME_DIR", self.hosts.runtime())
            .env_remove("AGENT_SESSION")
            .current_dir(self.dir.path());
        command
    }

    /// `rm --all` with `flags`, answering `yes`.
    fn rm_all(&self, flags: &[&str]) -> Output {
        self.rm_all_after(flags, || ())
    }

    /// [`Self::rm_all`], doing `meanwhile` between its question and the answer.
    fn rm_all_after(&self, flags: &[&str], meanwhile: impl FnOnce()) -> Output {
        let mut rm = self
            .command(&["rm", "--all"])
            .args(flags)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("runs");
        let mut out = rm.stdout.take().expect("piped");
        let mut said = Vec::new();
        while !said.ends_with(b"to proceed: ") {
            let mut byte = [0];
            out.read_exact(&mut byte).expect("asks");
            said.extend(byte);
        }
        meanwhile();
        let mut stdin = rm.stdin.take().expect("piped");
        stdin.write_all(b"yes\n").expect("answers");
        drop(stdin);
        out.read_to_end(&mut said).expect("reads");
        Output {
            stdout: said,
            ..rm.wait_with_output().expect("ends")
        }
    }

    /// The folder of an agent with no repo called `name`, with `files` in it.
    fn folder(&self, name: &str, files: &[&str]) -> PathBuf {
        let folder = self.path("wt/.no-repo").join(name);
        std::fs::create_dir_all(&folder).expect("creates");
        for file in files {
            std::fs::write(folder.join(file), "four").expect("writes");
        }
        folder
    }

    /// Starts a session called `name` in `cwd`, running `script`.
    fn host(&self, name: &str, cwd: &Path, script: &str) {
        let args = ["session", "host", name, "--spawn", "--", "sh", "-c", script];
        let mut command = self.command(&args);
        let started = command.current_dir(cwd).output().expect("runs");
        assert!(started.status.success(), "{}", text(&started.stderr));
    }

    /// A clone `work`, and the agent `fix` that made `first-try` with a
    /// commit on it, then `fix`.
    fn agent_with_branches(&self) -> (PathBuf, PathBuf) {
        let origin = self.path("origin");
        std::fs::create_dir_all(&origin).expect("creates");
        git_at(&origin, 50, &["init", "-q", "-b", "main"]);
        git_at(
            &origin,
            50,
            &["commit", "-q", "--allow-empty", "-m", "init"],
        );
        git_at(
            self.dir.path(),
            60,
            &["clone", "-q", origin.to_str().expect("utf-8"), "work"],
        );
        let work = self.path("work");
        let worktree = self.path("wt/work/fix");
        git_at(
            &work,
            200,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                worktree.to_str().expect("utf-8"),
                "origin/main",
            ],
        );
        git_at(&worktree, 210, &["checkout", "-q", "-b", "first-try"]);
        git_at(
            &worktree,
            211,
            &["commit", "-q", "--allow-empty", "-m", "attempt"],
        );
        git_at(&worktree, 220, &["checkout", "-q", "-b", "fix"]);
        (work, worktree)
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim().to_string()
}

#[test]
fn rm_names_every_branch_it_would_delete_and_deletes_them_with_the_scratch_directory() {
    let scratch = Scratch::new();
    let (work, worktree) = scratch.agent_with_branches();
    let tmp = scratch.path("state/agent/scratch/fix");
    std::fs::create_dir_all(&tmp).expect("creates");
    std::fs::write(tmp.join("notes.txt"), "scratch").expect("writes");

    let refused = scratch.agent(&["rm", "fix"]);
    assert!(!refused.status.success());
    assert_eq!(
        text(&refused.stderr),
        "Error: refusing to remove fix and its branches first-try, fix: first-try has 1 \
         unmerged commit, fix has 1 unmerged commit (re-run with --force to discard)"
    );
    assert!(worktree.exists());

    let forced = scratch.agent(&["rm", "--force", "fix"]);
    assert!(forced.status.success(), "{}", text(&forced.stderr));
    assert_eq!(
        text(&forced.stdout),
        "agent rm: removed fix and its branches first-try, fix"
    );
    assert_eq!(text(&forced.stderr), "");
    assert!(!worktree.exists());
    assert!(!tmp.exists());
    assert_eq!(
        git_at(
            &work,
            0,
            &["for-each-ref", "--format=%(refname:short)", "refs/heads"]
        ),
        "main"
    );
}

#[test]
fn rm_leaves_a_session_of_the_same_name_launched_elsewhere_and_says_so() {
    let scratch = Scratch::new();
    let (work, worktree) = scratch.agent_with_branches();
    let tmp = scratch.path("state/agent/scratch/fix");
    std::fs::create_dir_all(&tmp).expect("creates");
    scratch.host("fix", &work, "read x");

    let forced = scratch.agent(&["rm", "--force", "fix"]);
    assert!(forced.status.success(), "{}", text(&forced.stderr));
    assert_eq!(
        text(&forced.stdout),
        format!(
            "agent rm: removed fix and its branches first-try, fix. The session fix stays. \
             It was launched in {}",
            work.display()
        )
    );
    assert_eq!(text(&forced.stderr), "");
    assert!(!worktree.exists());
    assert!(tmp.exists());
    let listed = text(&scratch.agent(&["ls"]).stdout);
    assert!(listed.contains("fix"), "{listed}");
}

/// The main checkout `work`, and an agent called `work` in another repo. That
/// repo sorts after `work`, so the main checkout is the one that is listed.
fn repo_and_an_agent_of_its_name(scratch: &Scratch) -> (PathBuf, PathBuf) {
    let (work, _) = scratch.agent_with_branches();
    (work, zoo_agent(scratch, "work"))
}

/// A clone `zoo` of `work`'s origin, and its agent `name`.
fn zoo_agent(scratch: &Scratch, name: &str) -> PathBuf {
    let worktree = scratch.path("wt/zoo").join(name);
    let to = worktree.to_str().expect("utf-8");
    git_at(scratch.dir.path(), 60, &["clone", "-q", "origin", "zoo"]);
    git_at(
        &scratch.path("zoo"),
        200,
        &["worktree", "add", "-q", "--detach", to, "origin/main"],
    );
    worktree
}

fn has_session(scratch: &Scratch, name: &str) -> bool {
    scratch
        .path(&format!("state/agent/hosts/{name}.json"))
        .exists()
}

/// Which start of the session `name` its record is of.
fn launch(scratch: &Scratch, name: &str) -> String {
    let record = scratch.path(&format!("state/agent/hosts/{name}.json"));
    let record = std::fs::read(record).expect("reads");
    let record: serde_json::Value = serde_json::from_slice(&record).expect("json");
    record["launch"].as_str().expect("a start").to_owned()
}

#[test]
fn rm_with_no_name_in_a_repo_removes_its_session_and_never_an_agent_of_its_name() {
    let scratch = Scratch::new();
    let (work, agent) = repo_and_an_agent_of_its_name(&scratch);
    let rm = || scratch.command(&["rm"]).current_dir(&work).output();

    let nothing = rm().expect("runs");
    assert!(agent.exists());
    assert_eq!(
        text(&nothing.stderr),
        "Error: no agent or session named work"
    );

    scratch.host("work", &work, "read x");
    assert!(has_session(&scratch, "work"));
    let removed = rm().expect("runs");
    assert_eq!(
        text(&removed.stdout),
        "agent rm: killed work. It has no worktree to remove",
        "{}",
        text(&removed.stderr)
    );
    assert!(agent.exists());
    assert!(!has_session(&scratch, "work"));
}

#[test]
fn rm_with_no_name_in_a_repos_own_session_removes_that_session_in_the_background() {
    let scratch = Scratch::new();
    let (work, agent) = repo_and_an_agent_of_its_name(&scratch);
    scratch.host("work", &work, &format!("'{AGENT}' rm; read x"));
    assert!(
        eventually(WAIT, || !has_session(&scratch, "work") || !agent.exists()),
        "the detached removal removed nothing"
    );
    assert!(agent.exists());
    assert!(!has_session(&scratch, "work"));
}

#[test]
fn rm_in_the_background_removes_only_the_session_it_was_handed() {
    let scratch = Scratch::new();
    let (work, _) = scratch.agent_with_branches();
    scratch.host("work", &work, "read x");
    let handed = |launched: &[&str]| {
        let args: Vec<&str> = ["rm", "--session", "work"]
            .iter()
            .chain(launched)
            .copied()
            .collect();
        scratch.agent(&args)
    };
    for other in [
        &["--launched-in", "/elsewhere"][..],
        &["--launched-unknown"],
    ] {
        assert_eq!(
            text(&handed(other).stderr),
            "Error: the session work that was listed is gone. Check it again"
        );
    }
    assert!(!handed(&[]).status.success());
    let at = work.to_str().expect("utf-8");
    let first = launch(&scratch, "work");
    let removed = handed(&["--launched-in", at, "--launch", &first]);
    assert!(removed.status.success(), "{}", text(&removed.stderr));
    scratch.host("work", &work, "read x");
    let second = launch(&scratch, "work");
    for other in [
        &["--launched-in", at, "--launch", &first][..],
        &["--launched-in", at],
    ] {
        assert_eq!(
            text(&handed(other).stderr),
            "Error: the session work that was listed is gone. Check it again"
        );
    }
    assert!(has_session(&scratch, "work"));
    let removed = handed(&["--launched-in", at, "--launch", &second]);
    assert!(removed.status.success(), "{}", text(&removed.stderr));
    assert!(!has_session(&scratch, "work"));
}

#[test]
fn rm_all_removes_the_worktrees_it_listed_when_two_share_a_name() {
    let scratch = Scratch::new();
    let (_, first) = scratch.agent_with_branches();
    let second = zoo_agent(&scratch, "fix");
    let tmp = scratch.path("state/agent/scratch/fix");
    std::fs::create_dir_all(&tmp).expect("creates");
    let done = scratch.rm_all(&["--force"]);
    assert!(done.status.success(), "{}", text(&done.stderr));
    let said = text(&done.stdout);
    let first_said = format!(
        "agent rm: removed fix and its branches first-try, fix. Any scratch directory stays \
         for the agent of the same name in {}\nagent rm: removed fix",
        second.display()
    );
    assert!(said.ends_with(&first_said), "{said}");
    assert!(!first.exists());
    assert!(!second.exists());
    assert!(!tmp.exists());
}

/// Removing or restarting its own session ends the process that asked, so
/// both ask from inside the session they end.
#[test]
fn rm_from_inside_the_agents_own_session_removes_it_in_the_background() {
    let scratch = Scratch::new();
    let (_, worktree) = scratch.agent_with_branches();
    let script = format!("'{AGENT}' rm --force fix; read x");
    scratch.host("fix", &worktree, &script);

    assert!(
        eventually(WAIT, || !worktree.exists()),
        "the detached removal never removed the worktree"
    );
}

#[test]
fn restart_from_inside_the_agents_own_session_starts_it_again() {
    let scratch = Scratch::new();
    scratch.agent_with_branches();
    let starts = scratch.path("starts");
    let claude = scratch.path("claude");
    let script = scratch.path("claude.sh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\necho start >> '{starts}'\n\
             [ $(wc -l < '{starts}') -eq 1 ] && '{AGENT}' restart --force\nread x\n",
            starts = starts.display()
        ),
    )
    .expect("writes");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmods");
    support::install(&script, &claude);

    let started = scratch
        .command(&["attach", "fix", "--no-prompt"])
        .env("AGENT_CLAUDE", &claude)
        .current_dir(scratch.path("work"))
        .output()
        .expect("runs");
    assert!(started.status.success(), "{}", text(&started.stderr));

    let count = || std::fs::read_to_string(&starts).map_or(0, |s| s.lines().count());
    assert!(
        eventually(WAIT * 3, || count() > 0),
        "it never started at all"
    );
    let again = eventually(WAIT, || count() == 2);
    let removed = scratch.agent(&["rm", "--force", "fix"]);
    assert!(again, "started {} times", count());
    assert!(removed.status.success(), "{}", text(&removed.stderr));
}

#[test]
fn an_agent_with_no_repo_is_listed_without_one_and_is_the_one_meant_in_its_folder() {
    let scratch = Scratch::new();
    let folder = scratch.path("wt/.no-repo/stats");
    std::fs::create_dir_all(&folder).expect("creates");
    git_at(&folder, 50, &["init", "-q"]);
    let inside = |args: &[&str]| {
        let mut command = scratch.command(args);
        command.current_dir(&folder).output().expect("runs")
    };
    assert!(!inside(&["repo"]).status.success());
    assert!(!inside(&["add"]).status.success());
    assert!(inside(&["pin"]).status.success(), "it is the one meant");

    let listed = scratch.agent(&["ls"]);
    assert_eq!(text(&listed.stderr), "");
    let rows: Vec<Vec<String>> = text(&listed.stdout)
        .lines()
        .map(|line| line.split_whitespace().map(String::from).collect())
        .collect();
    let path = folder.display().to_string();
    assert_eq!(
        rows,
        [
            vec!["REPO", "NAME", "STATE", "PIN", "PATH"],
            vec!["-", "stats", "idle", "pinned", &path],
        ]
    );
}

#[test]
fn rm_of_an_agent_with_no_repo_is_refused_with_the_count_of_its_files_unless_forced() {
    let scratch = Scratch::new();
    let folder = scratch.path("wt/.no-repo/stats");
    std::fs::create_dir_all(folder.join("data")).expect("creates");
    for file in ["fetch.py", "data/a.csv"] {
        std::fs::write(folder.join(file), "four").expect("writes");
    }
    let tmp = scratch.path("state/agent/scratch/stats");
    std::fs::create_dir_all(&tmp).expect("creates");
    std::fs::write(tmp.join("notes.txt"), "x").expect("writes");
    for name in [&["rm", "stats"][..], &["rm"]] {
        let mut command = scratch.command(name);
        let refused = command.current_dir(&folder).output().expect("runs");
        assert!(!refused.status.success());
        assert_eq!(
            text(&refused.stderr),
            "Error: refusing to remove stats: 2 files (8 bytes) in its folder, \
             1 file (1 byte) in its scratch directory (re-run with --force to discard)"
        );
    }
    assert!(folder.join("fetch.py").exists() && tmp.exists());

    let forced = scratch.agent(&["rm", "--force", "stats"]);
    assert!(forced.status.success(), "{}", text(&forced.stderr));
    assert_eq!(text(&forced.stdout), "agent rm: removed stats");
    assert_eq!(text(&forced.stderr), "");
    assert!(!folder.exists() && !tmp.exists());
    assert!(folder.parent().expect("a parent").exists());

    std::fs::create_dir_all(&folder).expect("creates");
    let empty = scratch.agent(&["rm", "stats"]);
    assert!(empty.status.success(), "{}", text(&empty.stderr));
    assert!(!folder.exists());
}

#[test]
fn an_agent_with_no_repo_that_removes_itself_is_removed_by_a_process_that_outlives_it() {
    let scratch = Scratch::new();
    let folder = scratch.path("wt/.no-repo/stats");
    std::fs::create_dir_all(&folder).expect("creates");
    std::fs::write(folder.join("a"), "x").expect("writes");
    let said = scratch.path("said");
    let script = format!("'{AGENT}' rm --force > '{}' 2>&1; read x", said.display());
    scratch.host("stats", &folder, &script);
    let gone = eventually(WAIT, || !folder.exists() && !has_session(&scratch, "stats"));
    let said = std::fs::read_to_string(&said).unwrap_or_default();
    assert!(gone, "{said}");
    assert!(said.contains("removing stats in the background"), "{said}");
}

#[test]
fn rm_all_lists_agents_with_no_repo_and_keeps_those_with_files_unless_forced() {
    let scratch = Scratch::new();
    let (_, worktree) = scratch.agent_with_branches();
    let empty = scratch.folder("empty", &[]);
    let stats = scratch.folder("stats", &["a.csv"]);
    let listed = |loses: &str| {
        format!(
            "agent rm --all will remove:\n  {}\n    and its branches first-try, fix\n    \
             {loses} first-try has 1 unmerged commit, fix has 1 unmerged commit\n  {}\n  {}\n    \
             {loses} 1 file (4 bytes) in its folder\ntype 'yes' to proceed: ",
            worktree.display(),
            empty.display(),
            stats.display()
        )
    };

    let refused = scratch.rm_all(&[]);
    assert!(!refused.status.success());
    let said = text(&refused.stdout);
    let list = listed("refused without --force:");
    assert!(said.starts_with(&list), "{said}\n{list}");
    let why = text(&refused.stderr);
    let lost = "refusing to remove stats: 1 file (4 bytes) in its folder";
    assert!(why.contains(lost), "{why}");
    assert!(why.ends_with("2 agent(s) not removed"), "{why}");
    assert!(!empty.exists());
    assert!(stats.join("a.csv").exists() && worktree.exists());

    let forced = scratch.rm_all(&["--force"]);
    assert!(forced.status.success(), "{}", text(&forced.stderr));
    assert!(text(&forced.stdout).contains("    loses: 1 file (4 bytes) in its folder\n"));
    assert!(!stats.exists() && !worktree.exists());
}

#[test]
fn rm_all_refuses_an_agent_that_changed_while_it_asked_even_when_forced() {
    let scratch = Scratch::new();
    let grew = scratch.folder("grew", &["a.csv"]);
    let swapped = scratch.folder("swapped", &["a.csv"]);
    let calm = scratch.folder("calm", &["a.csv"]);
    let done = scratch.rm_all_after(&["--force"], || {
        std::fs::write(grew.join("since.csv"), "four").expect("writes");
        std::fs::rename(&swapped, scratch.path("aside")).expect("moves");
        scratch.folder("swapped", &["a.csv"]);
    });
    let why = text(&done.stderr);
    for name in ["grew", "swapped"] {
        let changed = format!("agent rm: {name}: {name} changed since it was shown");
        assert!(why.contains(&changed), "{why}");
    }
    assert!(why.ends_with("2 agent(s) not removed"), "{why}");
    assert!(grew.join("since.csv").exists() && swapped.join("a.csv").exists());
    assert!(!calm.exists());
}

#[test]
fn rm_all_from_inside_an_agent_removes_that_agent_after_the_others() {
    let scratch = Scratch::new();
    let own = scratch.folder("alpha", &[]);
    let kept = scratch.folder("beta", &["a.csv"]);
    let other = scratch.folder("gamma", &[]);
    let said = scratch.path("said");
    let script = format!(
        "echo yes | '{AGENT}' rm --all > '{}' 2>&1; read x",
        said.display()
    );
    scratch.host("alpha", &own, &script);
    let gone = eventually(WAIT, || !own.exists());
    let said = std::fs::read_to_string(&said).unwrap_or_default();
    assert!(gone, "{said}");
    let at = |what: &str| said.find(what).unwrap_or_else(|| panic!("{what}: {said}"));
    let own_goes = at("agent rm: removing alpha in the background");
    assert!(at("agent rm: beta: refusing to remove beta") < own_goes);
    assert!(at("agent rm: removed gamma") < own_goes);
    assert!(kept.exists() && !other.exists());
}

#[test]
fn rm_all_from_inside_an_agent_refuses_that_agent_too_when_it_changed_while_it_asked() {
    let scratch = Scratch::new();
    let own = scratch.folder("alpha", &["a.csv"]);
    let (said, answer) = (scratch.path("said"), scratch.path("answer"));
    let made = Command::new("mkfifo").arg(&answer).status();
    assert!(made.expect("runs").success());
    let script = format!(
        "'{AGENT}' rm --all --force < '{}' > '{}' 2>&1; read x",
        answer.display(),
        said.display()
    );
    scratch.host("alpha", &own, &script);
    let mut answer = std::fs::File::create(&answer).expect("opens");
    let has_said = |what: &str| {
        let said = || std::fs::read_to_string(&said).unwrap_or_default();
        assert!(eventually(WAIT, || said().contains(what)), "{}", said());
    };
    has_said("to proceed: ");
    std::fs::write(own.join("since.csv"), "four").expect("writes");
    answer.write_all(b"yes\n").expect("answers");
    has_said("agent rm: alpha: alpha changed since it was shown");
    has_said("1 agent(s) not removed");
    assert!(own.join("since.csv").exists());
}

#[test]
fn rm_all_removes_the_worktrees_and_fails_when_the_folders_cant_be_read() {
    let scratch = Scratch::new();
    let (_, worktree) = scratch.agent_with_branches();
    let elsewhere = scratch.path("elsewhere");
    let kept = elsewhere.join("stats/a.csv");
    std::fs::create_dir_all(kept.parent().expect("a parent")).expect("creates");
    std::fs::write(&kept, "x").expect("writes");
    std::os::unix::fs::symlink(&elsewhere, scratch.path("wt/.no-repo")).expect("links");
    let done = scratch.rm_all(&["--force"]);
    let why = text(&done.stderr);
    assert!(!done.status.success());
    assert!(
        why.contains("reading the folders of agents with no repo"),
        "{why}"
    );
    assert!(!worktree.exists(), "{why}");
    assert!(kept.exists());
}
