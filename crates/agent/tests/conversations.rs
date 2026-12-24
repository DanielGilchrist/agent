//! Which conversation the program has Claude Code continue, with several
//! agents working in one folder.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

#[path = "support/claude.rs"]
mod claude;
mod support;

const NEVER_LAUNCHED: &str = r#"{"harness":"claude","pending":null,"launches":"never"}"#;
const FROM_AN_OLDER_BINARY: &str = r#"{"harness":"claude","pending":null}"#;

struct Folder(tempfile::TempDir);

impl Folder {
    fn new() -> Self {
        let folder = Self(tempfile::tempdir().expect("a temp dir"));
        for dir in [
            folder.work(),
            folder.state("records"),
            folder.state("activity"),
            folder.project(),
        ] {
            std::fs::create_dir_all(dir).expect("creates");
        }
        let script = "#!/bin/sh\nprintf '%s\\n' \"$@\"\n";
        claude::stand_in(&folder.path(""), script);
        folder
    }

    fn path(&self, rest: &str) -> PathBuf {
        self.0.path().canonicalize().expect("exists").join(rest)
    }

    fn work(&self) -> PathBuf {
        self.path("work")
    }

    fn state(&self, rest: &str) -> PathBuf {
        self.path("state/agent").join(rest)
    }

    fn project(&self) -> PathBuf {
        let slug: String = self
            .work()
            .to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        self.path("home/.claude/projects").join(slug)
    }

    fn record(&self, agent: &str, record: &str) {
        std::fs::write(self.state("records").join(format!("{agent}.json")), record)
            .expect("writes");
    }

    fn transcript(&self, id: &str) -> PathBuf {
        self.project().join(format!("{id}.jsonl"))
    }

    /// The user says something in `id`, `secs` from now.
    fn spoken(&self, id: &str, secs: u64) {
        let line = r#"{"type":"user","message":{"role":"user","content":"hi"}}"#;
        std::fs::write(self.transcript(id), format!("{line}\n")).expect("writes");
        std::fs::File::open(self.transcript(id))
            .expect("opens")
            .set_modified(SystemTime::now() + Duration::from_secs(secs))
            .expect("sets mtime");
    }

    fn program(&self, args: &[&str]) -> Command {
        let mut program = Command::new(env!("CARGO_BIN_EXE_agent"));
        program
            .args(args)
            .current_dir(self.work())
            .envs(claude::env(&self.path(""), self.path("run")))
            .env_remove("AGENT_SESSION");
        program
    }

    /// Launches `agent` and gives the flag and the id Claude Code was told
    /// its conversation by.
    fn launched(&self, agent: &str) -> (String, String) {
        let out = self.program(&["exec", agent]).output().expect("runs");
        assert!(out.status.success(), "{out:?}");
        let said = String::from_utf8(out.stdout).expect("utf-8");
        let mut args = said.lines();
        let flag = args
            .find(|arg| matches!(*arg, "--resume" | "--session-id"))
            .unwrap_or_else(|| panic!("no conversation is named: {said}"));
        (flag.into(), args.next().expect("an id").into())
    }

    /// `agent`'s hooks report `event` from the conversation `id`.
    fn reported(&self, agent: &str, event: &str, id: &str) {
        let payload = serde_json::json!({
            "hook_event_name": event,
            "prompt": "more",
            "transcript_path": self.transcript(id),
        });
        let mut hook = self
            .program(&["event", agent])
            .stdin(Stdio::piped())
            .spawn()
            .expect("runs");
        let mut stdin = hook.stdin.take().expect("piped");
        write!(stdin, "{payload}").expect("writes");
        drop(stdin);
        assert!(hook.wait().expect("ends").success());
    }

    fn errors(&self) -> String {
        std::fs::read_to_string(self.state("errors.log")).unwrap_or_default()
    }

    /// The process an agent was launched as is taken to be the one its hooks
    /// come from, and here that has exited.
    fn trace_nothing(&self, agent: &str) {
        let path = self.state("activity").join(format!("{agent}.json"));
        let mut activity: serde_json::Value = read(&path);
        activity["session"]["join"] = "untraced".into();
        std::fs::write(&path, activity.to_string()).expect("writes");
    }
}

fn read(path: &Path) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(path).expect("reads")).expect("json")
}

fn resumed(id: &str) -> (String, String) {
    ("--resume".into(), id.into())
}

#[test]
fn a_first_launch_starts_a_conversation_and_leaves_one_started_there_by_hand_alone() {
    let folder = Folder::new();
    folder.spoken("by-hand", 1);
    folder.record("main", NEVER_LAUNCHED);
    let (flag, id) = folder.launched("main");
    assert_eq!(flag, "--session-id");
    assert_ne!(id, "by-hand");
}

#[test]
fn agents_started_together_in_one_folder_each_resume_their_own_without_a_hook_ever_reporting() {
    let folder = Folder::new();
    folder.record("a", NEVER_LAUNCHED);
    folder.record("b", NEVER_LAUNCHED);
    let (_, a) = folder.launched("a");
    let (_, b) = folder.launched("b");
    folder.spoken(&a, 1);
    folder.spoken(&b, 2);
    assert_eq!(folder.launched("a"), resumed(&a));
    assert_eq!(folder.launched("b"), resumed(&b));
    folder.spoken(&a, 3);
    assert_eq!(folder.launched("b"), resumed(&b));
}

#[test]
fn an_agent_resumes_what_it_cleared_to_and_not_what_another_said_last() {
    let folder = Folder::new();
    folder.record("a", NEVER_LAUNCHED);
    let (_, first) = folder.launched("a");
    folder.trace_nothing("a");
    folder.spoken(&first, 1);
    folder.reported("a", "SessionStart", "cleared");
    folder.spoken("cleared", 2);
    folder.spoken("another", 3);
    assert_eq!(folder.launched("a"), resumed("cleared"));
}

#[test]
fn a_late_report_from_the_run_before_does_not_move_the_agent_to_its_conversation() {
    let folder = Folder::new();
    folder.record("a", NEVER_LAUNCHED);
    let (_, own) = folder.launched("a");
    folder.spoken(&own, 1);
    folder.spoken("before", 2);
    for event in ["UserPromptSubmit", "Stop", "SessionEnd"] {
        folder.reported("a", event, "before");
    }
    assert_eq!(folder.launched("a"), resumed(&own));
}

#[test]
fn a_late_report_from_a_forgotten_agent_does_not_give_its_conversation_to_the_next_of_its_name() {
    let folder = Folder::new();
    folder.spoken("forgotten", 1);
    folder.reported("a", "SessionEnd", "forgotten");
    folder.record("a", NEVER_LAUNCHED);
    let (flag, _) = folder.launched("a");
    assert_eq!(flag, "--session-id");
}

#[test]
fn a_conversation_nothing_was_said_in_is_started_again_under_its_id_and_not_said_to_be_gone() {
    let folder = Folder::new();
    std::fs::remove_dir(folder.project()).expect("made by Claude Code's first transcript");
    folder.record("a", NEVER_LAUNCHED);
    let first = folder.launched("a");
    assert_eq!(first.0, "--session-id");
    assert_eq!(folder.launched("a"), first);
    std::fs::create_dir(folder.project()).expect("creates");
    assert_eq!(folder.launched("a"), first);
    assert_eq!(folder.errors(), "");
}

#[test]
fn a_spoken_conversation_whose_transcript_is_gone_is_replaced_by_a_new_one_and_said_to_be() {
    let folder = Folder::new();
    folder.record("a", NEVER_LAUNCHED);
    let (_, own) = folder.launched("a");
    folder.trace_nothing("a");
    folder.reported("a", "UserPromptSubmit", &own);
    folder.spoken("another", 1);
    let (flag, id) = folder.launched("a");
    assert_eq!(flag, "--session-id");
    assert_ne!(id, own);
    assert!(folder.errors().contains(&own), "{}", folder.errors());
}

#[test]
fn an_agent_whose_activity_is_lost_resumes_the_conversation_it_was_launched_into() {
    let folder = Folder::new();
    folder.record("a", NEVER_LAUNCHED);
    let (_, own) = folder.launched("a");
    folder.spoken(&own, 1);
    folder.spoken("another", 2);
    std::fs::remove_file(folder.state("activity/a.json")).expect("removes");
    assert_eq!(folder.launched("a"), resumed(&own));
}

#[test]
fn an_agent_from_an_older_binary_resumes_the_newest_that_no_other_agent_has_been_in() {
    let folder = Folder::new();
    folder.record("a", FROM_AN_OLDER_BINARY);
    folder.record("b", NEVER_LAUNCHED);
    let (_, left) = folder.launched("b");
    folder.trace_nothing("b");
    folder.reported("b", "SessionStart", "cleared");
    folder.spoken("older", 1);
    folder.spoken("newest", 2);
    folder.spoken(&left, 3);
    folder.spoken("cleared", 4);
    assert_eq!(folder.launched("a"), resumed("newest"));
    folder.spoken("by-hand", 5);
    assert_eq!(
        folder.launched("a"),
        resumed("newest"),
        "known from then on"
    );
}
