//! Starting an agent when its harness isn't installed.

use std::process::{Command, Output};

#[test]
fn an_agent_is_not_started_without_its_harness_and_nothing_is_left_behind() {
    let home = tempfile::Builder::new()
        .prefix("missing")
        .tempdir_in("/tmp")
        .expect("a temp dir");
    let repo = home.path().join("work");
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .output()
            .expect("git runs");
        assert!(out.status.success());
    };
    let at = repo.to_str().expect("utf-8");
    git(&["init", "-q", at]);
    git(&["-C", at, "commit", "-q", "--allow-empty", "-m", "init"]);
    let agent = |args: &[&str]| -> Output {
        Command::new(env!("CARGO_BIN_EXE_agent"))
            .args(args)
            .env("HOME", home.path())
            .env("XDG_STATE_HOME", home.path().join("state"))
            .env("XDG_CONFIG_HOME", home.path().join("config"))
            .env("AGENT_WORKTREES", home.path().join("wt"))
            .env("AGENT_RUNTIME_DIR", home.path().join("run"))
            .env("AGENT_CLAUDE", "no-such-harness")
            .env_remove("AGENT_SESSION")
            .current_dir(&repo)
            .output()
            .expect("runs")
    };

    let refused = agent(&["attach", "fix", "--no-prompt"]);
    assert!(!refused.status.success());
    assert_eq!(
        String::from_utf8_lossy(&refused.stderr).trim(),
        "Error: Claude Code isn't installed: there is no `no-such-harness` on your PATH"
    );
    assert!(!home.path().join("wt/work/fix").exists());
    let listed = agent(&["ls"]);
    assert_eq!(String::from_utf8_lossy(&listed.stdout), "no agents\n");
}
