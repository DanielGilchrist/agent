//! The command installed under another name, which everything the user reads
//! goes by, and everything it keeps.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

mod support;

const AGENT: &str = env!("CARGO_BIN_EXE_agent");

/// Installs the program as `name` in `home`.
fn install(name: &str, home: &Path) -> PathBuf {
    let command = home.join(name);
    if !command.exists() {
        support::install(Path::new(AGENT), &command);
    }
    command
}

/// Runs `command` with only `HOME` and the directories every program shares
/// set, so where it keeps things is up to it.
fn run(command: &Path, home: &Path, args: &[&str]) -> Output {
    Command::new(command)
        .args(args)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("XDG_RUNTIME_DIR", home.join("run"))
        .env("HELPER_CLAUDE", "/usr/bin/true")
        .current_dir(home)
        .output()
        .expect("runs")
}

fn run_as(name: &str, home: &Path, args: &[&str]) -> Output {
    run(&install(name, home), home, args)
}

fn repo_in(home: &Path) -> String {
    let repo = home.join("repo").to_str().expect("utf-8").to_owned();
    let git = |args: &[&str]| {
        let done = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .status()
            .expect("git runs");
        assert!(done.success());
    };
    git(&["init", "-q", &repo]);
    git(&["-C", &repo, "commit", "-q", "--allow-empty", "-m", "init"]);
    repo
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
fn installs_under_different_names_share_nothing() {
    let home = tempfile::Builder::new()
        .prefix("named")
        .tempdir_in("/tmp")
        .expect("a temp dir");
    let at = |rest: &str| home.path().join(rest);
    let repo = repo_in(home.path());
    std::fs::create_dir_all(at("run")).expect("creates");
    std::fs::create_dir_all(at(".config/helper")).expect("creates");
    std::fs::write(
        at(".config/helper/config.toml"),
        "[brand]\nagent = ['minion', 'minions']",
    )
    .expect("writes");

    let started = run_as(
        "helper",
        home.path(),
        &["attach", "fix", "--no-prompt", "--repo", &repo],
    );
    assert!(started.status.success(), "{}", said(&started));
    let theirs = said(&run_as("agent", home.path(), &["ls"]));
    let ours = said(&run_as("helper", home.path(), &["ls"]));
    let removed = run_as("helper", home.path(), &["rm", "--force", "fix"]);

    assert_eq!(theirs, "no agents\n");
    assert!(ours.contains("helper-worktrees/repo/fix"), "{ours}");
    assert!(removed.status.success(), "{}", said(&removed));
    assert_eq!(
        said(&run_as("helper", home.path(), &["ls"])),
        "no minions
"
    );
    assert!(at(".local/state/helper/hosts").exists());
    assert!(at("run/helper").exists());
    for theirs in [".local/state/agent/hosts", "run/agent", "worktrees"] {
        assert!(!at(theirs).exists(), "{theirs}");
    }
}

#[test]
fn a_link_to_an_install_shares_what_it_keeps() {
    let home = tempfile::tempdir().expect("a temp dir");
    let repo = repo_in(home.path());
    let link = home.path().join("helper");
    std::os::unix::fs::symlink(install("agent", home.path()), &link).expect("links");
    let added = run(&link, home.path(), &["add", &repo]);
    assert!(added.status.success(), "{}", said(&added));
    let again = said(&run_as("agent", home.path(), &["add", &repo]));
    assert!(again.contains("already listed"), "{again}");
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
