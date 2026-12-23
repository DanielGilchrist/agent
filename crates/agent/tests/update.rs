//! `agent update` against releases laid out in a directory the way GitHub
//! lays them out.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const AGENT: &str = env!("CARGO_BIN_EXE_agent");
const RELEASE: &str = "#!/bin/sh\necho agent 0.9.0\n";

/// Linked where it can be: a copy that is still open for writing in a
/// process another test forked can't be run.
fn put_this_build(at: &Path) {
    if std::fs::hard_link(AGENT, at).is_err() {
        std::fs::copy(AGENT, at).expect("copies");
    }
}

struct Machine {
    home: tempfile::TempDir,
}

impl Machine {
    /// With a copy of this build installed as `intern`.
    fn new() -> Self {
        let home = tempfile::Builder::new()
            .prefix("update")
            .tempdir_in("/tmp")
            .expect("a temp dir");
        std::fs::create_dir(home.path().join("bin")).expect("creates");
        let machine = Self { home };
        put_this_build(&machine.installed());
        machine
    }

    fn installed(&self) -> PathBuf {
        self.home.path().join("bin/intern")
    }

    fn publish(&self, at: &str, program: &[u8], described: &[u8]) {
        let dir = self.home.path().join("releases").join(at);
        std::fs::create_dir_all(&dir).expect("creates");
        let name = format!("agent-{}-{}", std::env::consts::OS, std::env::consts::ARCH);
        std::fs::write(dir.join(&name), described).expect("writes");
        let summed = Command::new("sh")
            .args([
                "-c",
                "if command -v sha256sum >/dev/null; then sha256sum \"$1\"; else shasum -a 256 \"$1\"; fi > SHA256SUMS",
                "sh",
                &name,
            ])
            .current_dir(&dir)
            .status()
            .expect("sums");
        assert!(summed.success());
        std::fs::write(dir.join(&name), program).expect("writes");
    }

    fn run(&self, program: &Path, args: &[&str]) -> (bool, String) {
        let home = self.home.path();
        let out = Command::new(program)
            .args(args)
            .env("HOME", home)
            .env("XDG_STATE_HOME", home.join("state"))
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("INTERN_WORKTREES", home.join("wt"))
            .env("INTERN_RUNTIME_DIR", home.join("run"))
            .env(
                "INTERN_RELEASES",
                format!("file://{}", home.join("releases").display()),
            )
            .env_remove("INTERN_SESSION")
            .current_dir(home)
            .output()
            .expect("runs");
        let said = [out.stdout, out.stderr].concat();
        (
            out.status.success(),
            String::from_utf8_lossy(&said).into_owned(),
        )
    }

    fn update(&self, args: &[&str]) -> (bool, String) {
        self.run(&self.installed(), &[&["update"], args].concat())
    }

    fn is_untouched(&self) -> bool {
        let same =
            std::fs::read(self.installed()).expect("reads") == std::fs::read(AGENT).expect("reads");
        let files = std::fs::read_dir(self.home.path().join("bin")).expect("lists");
        same && files.count() == 1
    }
}

#[test]
fn a_channel_replaces_the_program_under_the_name_it_was_installed_as() {
    for (flag, at) in [
        ("--stable", "latest/download"),
        ("--nightly", "download/nightly"),
    ] {
        let machine = Machine::new();
        machine.publish(at, RELEASE.as_bytes(), RELEASE.as_bytes());
        let (done, said) = machine.update(&[flag]);
        assert!(done, "{said}");
        assert!(
            said.contains("intern update: installed 0.9.0, was dev"),
            "{said}"
        );
        assert!(!said.contains("restart"), "nothing is running: {said}");
        let installed = std::fs::read_to_string(machine.installed()).expect("reads");
        assert_eq!(installed, RELEASE);
        let mode = std::fs::metadata(machine.installed())
            .expect("is there")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
        let files = std::fs::read_dir(machine.home.path().join("bin")).expect("lists");
        assert_eq!(files.count(), 1);
    }
}

#[test]
fn the_newest_build_is_left_as_it_is() {
    let machine = Machine::new();
    let this = std::fs::read(AGENT).expect("reads");
    machine.publish("latest/download", &this, &this);
    let (done, said) = machine.update(&["--stable"]);
    assert!(done, "{said}");
    assert!(said.contains("already the newest stable build"), "{said}");
    assert!(machine.is_untouched());
}

#[test]
fn a_checkouts_build_is_not_replaced_unless_a_channel_is_given() {
    let machine = Machine::new();
    machine.publish("latest/download", RELEASE.as_bytes(), RELEASE.as_bytes());
    let (done, said) = machine.update(&[]);
    assert!(!done);
    assert!(said.contains("./install.sh"), "{said}");
    assert!(machine.is_untouched());
}

#[test]
fn a_program_in_a_build_directory_is_not_replaced() {
    let machine = Machine::new();
    machine.publish("latest/download", RELEASE.as_bytes(), RELEASE.as_bytes());
    let built = machine.home.path().join("target/debug/agent");
    std::fs::create_dir_all(built.parent().expect("a parent")).expect("creates");
    std::fs::write(machine.home.path().join("target/CACHEDIR.TAG"), "").expect("writes");
    put_this_build(&built);
    let (done, said) = machine.run(&built, &["update", "--stable"]);
    assert!(!done);
    assert!(said.contains("is in a build directory"), "{said}");
}

#[test]
fn a_download_that_is_wrong_changes_nothing() {
    let broken = b"#!/bin/sh\nexit 1\n";
    for (program, described, why) in [
        (&b"cut sho"[..], RELEASE.as_bytes(), "match its checksum"),
        (broken, broken, "doesn't run on this machine"),
    ] {
        let machine = Machine::new();
        machine.publish("latest/download", program, described);
        let (done, said) = machine.update(&["--stable"]);
        assert!(!done);
        assert!(said.contains(why), "{said}");
        assert!(machine.is_untouched());
    }
}

#[test]
fn a_channel_with_nothing_published_says_so() {
    let machine = Machine::new();
    let (done, said) = machine.update(&["--nightly"]);
    assert!(!done);
    assert!(
        said.contains("couldn't download the nightly build"),
        "{said}"
    );
    assert!(machine.is_untouched());
}

#[test]
fn updating_through_a_link_replaces_what_it_points_at() {
    let machine = Machine::new();
    machine.publish("latest/download", RELEASE.as_bytes(), RELEASE.as_bytes());
    let link = machine.home.path().join("linked");
    std::os::unix::fs::symlink(machine.installed(), &link).expect("links");
    let (done, said) = machine.run(&link, &["update", "--stable"]);
    assert!(done, "{said}");
    assert!(link.is_symlink());
    let installed = std::fs::read_to_string(machine.installed()).expect("reads");
    assert_eq!(installed, RELEASE);
}

#[test]
fn what_an_interrupted_update_left_is_cleared_by_the_next() {
    let machine = Machine::new();
    machine.publish("latest/download", RELEASE.as_bytes(), RELEASE.as_bytes());
    let left = machine.home.path().join("bin/.agent-update.abc123");
    std::fs::write(&left, "half").expect("writes");
    let (done, said) = machine.update(&["--stable"]);
    assert!(done, "{said}");
    assert!(!left.exists());
}
