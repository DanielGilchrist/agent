//! The `[brand]` table, through the program that reads it.

use std::process::Command;

fn said(brand: &str, args: &[&str]) -> String {
    let home = tempfile::tempdir().expect("a temp dir");
    let config = home.path().join("config/agent");
    std::fs::create_dir_all(&config).expect("creates");
    std::fs::write(config.join("config.toml"), brand).expect("writes");
    let out = Command::new(env!("CARGO_BIN_EXE_agent"))
        .args(args)
        .env("HOME", home.path())
        .env("XDG_STATE_HOME", home.path().join("state"))
        .env("XDG_CONFIG_HOME", home.path().join("config"))
        .env("AGENT_WORKTREES", home.path().join("wt"))
        .env("AGENT_RUNTIME_DIR", home.path().join("run"))
        .env_remove("AGENT_SESSION")
        .current_dir(home.path())
        .output()
        .expect("runs");
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

const MINIONS: &str = "[brand]\nagent = ['minion', 'minions']";

#[test]
fn the_word_for_an_agent_is_used_in_output_errors_and_help() {
    assert_eq!(said(MINIONS, &["ls"]), "no minions\n");
    assert!(said(MINIONS, &["restart", "x"]).contains("no minion or session named x"));
    let help = said(MINIONS, &["--help"]);
    assert!(help.contains("List minions by repo"), "{help}");
    assert!(help.contains("Harness for new minions"), "{help}");
    assert!(help.contains("Usage: agent "), "{help}");
    let attach = said(MINIONS, &["attach", "--help"]);
    assert!(attach.contains("First prompt for a new minion"), "{attach}");
}

#[test]
fn a_brand_that_cannot_be_drawn_says_why_and_leaves_the_help_working() {
    let wide = "[brand]\nsymbols = { done = 'ok' }";
    assert!(said(wide, &["ls"]).contains("brand.symbols.done: \"ok\" has to be"));
    assert!(said(wide, &["--help"]).contains("List agents by repo"));
}
