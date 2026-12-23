//! The command installed under another name, which everything the user reads
//! goes by while the state stays where every install keeps it.

use std::path::Path;
use std::process::{Command, Output};

const AGENT: &str = env!("CARGO_BIN_EXE_agent");

fn run_as(name: &str, home: &Path, args: &[&str]) -> Output {
    let command = home.join(name);
    if !command.exists() {
        std::os::unix::fs::symlink(AGENT, &command).expect("links");
    }
    Command::new(command)
        .args(args)
        .env("HOME", home)
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("AGENT_WORKTREES", home.join("wt"))
        .env("AGENT_RUNTIME_DIR", home.join("run"))
        .env_remove("AGENT_SESSION")
        .current_dir(home)
        .output()
        .expect("runs")
}

fn said(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn what_it_says_goes_by_the_name_it_was_installed_under() {
    let home = tempfile::tempdir().expect("a temp dir");
    let helper = |args: &[&str]| said(&run_as("helper", home.path(), args));
    assert!(helper(&["--version"]).starts_with("helper "));
    assert!(helper(&["--help"]).contains("Usage: helper "));
    assert!(helper(&["completions", "--help"]).contains("`helper completions fish | source`"));
    assert!(helper(&["attach", "--help"]).contains("Usage: helper attach "));
    assert_eq!(helper(&["rm", "--all"]), "helper rm: nothing to remove\n");
}

#[test]
fn every_name_shares_one_state() {
    let home = tempfile::tempdir().expect("a temp dir");
    let repo = home.path().join("repo");
    let git = Command::new("git")
        .args(["init", "-q"])
        .arg(&repo)
        .status()
        .expect("git runs");
    assert!(git.success());
    let repo = repo.to_str().expect("utf-8");
    let added = run_as("helper", home.path(), &["add", repo]);
    assert!(added.status.success(), "{}", said(&added));
    let again = said(&run_as("agent", home.path(), &["add", repo]));
    assert!(
        again.starts_with("agent add: ") && again.contains("already listed"),
        "{again}"
    );
    assert!(home.path().join("state/agent/repos").exists());
}

#[test]
fn completions_are_for_the_name_it_was_installed_under() {
    let home = tempfile::tempdir().expect("a temp dir");
    for shell in ["bash", "zsh", "fish"] {
        let script = said(&run_as("my-helpers", home.path(), &["completions", shell]));
        assert!(script.contains("my-helpers complete "), "{shell}");
        for own in ["agent complete", "_agent", "-c agent"] {
            assert!(!script.contains(own), "{shell}: {own}");
        }
        let defined = match shell {
            "bash" => "_my__helpers() {",
            "zsh" => "_my-helpers() {",
            _ => "function __fish_my_helpers_using_subcommand",
        };
        assert!(script.contains(defined), "{shell}: {defined}");
        for placeholder in ["@ME@", "@FN@", "@CLAP@"] {
            assert!(!script.contains(placeholder), "{shell}: {placeholder}");
        }
    }
}
