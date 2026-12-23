//! Reports from a conversation that moved to a process `agent` didn't launch,
//! through the program its hooks run.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

struct Home(tempfile::TempDir);

impl Home {
    fn new() -> Self {
        let home = Self(tempfile::tempdir().expect("a temp dir"));
        for dir in [home.projects(), home.activity_dir()] {
            std::fs::create_dir_all(dir).expect("creates");
        }
        home
    }

    fn path(&self) -> &Path {
        self.0.path()
    }

    fn projects(&self) -> PathBuf {
        self.path().join(".claude/projects/-p")
    }

    fn activity_dir(&self) -> PathBuf {
        self.path().join("state/agent/activity")
    }

    fn transcript(&self, id: &str, line: &str) -> String {
        let path = self.projects().join(format!("{id}.jsonl"));
        std::fs::write(&path, format!("{line}\n")).expect("writes");
        path.to_str().expect("utf-8").to_string()
    }

    fn record_idle_agent_launched_by_another_process(&self, transcript: &str) {
        let time = r#"{"secs_since_epoch":1,"nanos_since_epoch":0}"#;
        let record = format!(
            r#"{{"state":{{"kind":"idle"}},"since":{time},"prompt":null,"heard":{time},"events":3,
            "session":{{"kind":"live","join":{{"fresh":999999999}}}},"transcript":"{transcript}"}}"#
        );
        std::fs::write(self.activity_dir().join("fix.json"), record).expect("writes");
    }

    fn prompted_in(&self, transcript: &str) {
        let mut hook = Command::new(env!("CARGO_BIN_EXE_agent"))
            .args(["event", "fix"])
            .env("HOME", self.path())
            .env("XDG_STATE_HOME", self.path().join("state"))
            .env("XDG_CONFIG_HOME", self.path().join("config"))
            .env("AGENT_WORKTREES", self.path().join("wt"))
            .env("AGENT_RUNTIME_DIR", self.path().join("run"))
            .env_remove("AGENT_SESSION")
            .stdin(Stdio::piped())
            .spawn()
            .expect("runs");
        let payload = format!(
            r#"{{"hook_event_name":"UserPromptSubmit","prompt":"more","transcript_path":"{transcript}"}}"#
        );
        let mut stdin = hook.stdin.take().expect("piped");
        stdin.write_all(payload.as_bytes()).expect("writes");
        drop(stdin);
        assert!(hook.wait().expect("ends").success());
    }

    fn is_working(&self) -> bool {
        std::fs::read_to_string(self.activity_dir().join("fix.json"))
            .expect("reads")
            .contains(r#""kind":"working""#)
    }
}

const FORKED: &str = r#"{"type":"continued-in","sessionId":"old","continuedInSessionId":"new"}"#;

#[test]
fn a_background_fork_of_the_recorded_conversation_is_heard() {
    let home = Home::new();
    home.record_idle_agent_launched_by_another_process(&home.transcript("old", FORKED));
    home.prompted_in(&home.transcript("new", "{}"));
    assert!(home.is_working());
}

#[test]
fn a_conversation_the_recorded_one_does_not_name_is_not_heard() {
    let home = Home::new();
    home.record_idle_agent_launched_by_another_process(&home.transcript("old", FORKED));
    home.prompted_in(&home.transcript("other", "{}"));
    assert!(!home.is_working());
}
