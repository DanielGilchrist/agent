use std::path::Path;
use std::process::Command;

/// Runs git in `dir` as if at `secs` past the epoch, which is the time its
/// reflog entries record.
pub fn git_at(dir: &Path, secs: u64, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .env("GIT_COMMITTER_DATE", format!("@{secs} +0000"))
        .env("GIT_AUTHOR_DATE", format!("@{secs} +0000"))
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}
