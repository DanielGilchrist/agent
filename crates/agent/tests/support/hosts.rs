use std::path::{Path, PathBuf};

use agent_host::{Command, Role};
use agent_session::testing::Conn;
use agent_session::{Creation, RuntimeDir, SocketPath};
use nix::unistd::Uid;

/// A directory under `/tmp`, short enough for socket paths, whose session
/// hosts are ended when it drops, so none outlives a test that fails.
pub struct HostDir(tempfile::TempDir);

impl HostDir {
    pub fn new() -> Self {
        Self(
            tempfile::Builder::new()
                .prefix("a")
                .tempdir_in("/tmp")
                .expect("a temp dir"),
        )
    }

    pub fn path(&self) -> &Path {
        self.0.path()
    }

    /// What `AGENT_RUNTIME_DIR` has to be for the hosts to be found.
    pub fn runtime(&self) -> PathBuf {
        self.path().join("r")
    }

    fn sockets(&self) -> Vec<SocketPath> {
        let runtime = RuntimeDir::locate(Some(self.runtime()), None, Uid::current());
        let (Ok(runtime), Ok(entries)) = (
            runtime.open(Creation::Existing),
            std::fs::read_dir(self.runtime()),
        ) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|entry| {
                let file = entry.file_name();
                let name = file.to_str()?.strip_suffix(".sock")?.parse().ok()?;
                runtime.socket(&name).ok()
            })
            .collect()
    }
}

impl Drop for HostDir {
    fn drop(&mut self) {
        for socket in self.sockets() {
            if let Ok(mut control) = Conn::open(&socket, Role::Control) {
                control.send(&Command::Kill);
            }
        }
    }
}
