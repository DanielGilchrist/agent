use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::support::install;

/// Puts a stand-in for Claude Code that is `script` in `dir`, where [`env`] has
/// the program look.
pub fn stand_in(dir: &Path, script: &str) {
    let written = dir.join("claude.sh");
    std::fs::write(&written, script).expect("writes");
    std::fs::set_permissions(&written, std::fs::Permissions::from_mode(0o755)).expect("chmods");
    let copied = dir.join("claude.new");
    install(&written, &copied);
    std::fs::rename(&copied, dir.join("claude")).expect("renames");
}

/// What keeps a run of the program inside `dir`. The caller also takes
/// `AGENT_SESSION` out.
pub fn env(dir: &Path, runtime: PathBuf) -> [(&'static str, PathBuf); 6] {
    [
        ("HOME", dir.join("home")),
        ("XDG_STATE_HOME", dir.join("state")),
        ("XDG_CONFIG_HOME", dir.join("config")),
        ("AGENT_WORKTREES", dir.join("wt")),
        ("AGENT_RUNTIME_DIR", runtime),
        ("AGENT_CLAUDE", dir.join("claude")),
    ]
}
