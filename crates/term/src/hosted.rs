use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use agent_core::activity::Pid;
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

use crate::TermSize;

/// A command to run in a pty with exactly this environment, inherited
/// variables included, so the caller decides every variable the program sees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedCommand {
    pub program: OsString,
    pub args: Vec<OsString>,
    pub cwd: PathBuf,
    pub environment: Vec<(OsString, OsString)>,
}

pub(crate) fn pty_size(size: TermSize) -> PtySize {
    PtySize {
        rows: size.rows.get(),
        cols: size.cols.get(),
        pixel_width: 0,
        pixel_height: 0,
    }
}

pub(crate) fn to_io(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

/// Has `builder` start its program in `folder`, or fails when that isn't there.
/// Without the check `portable-pty` starts it in the home directory.
pub(crate) fn start_in(builder: &mut CommandBuilder, folder: &Path) -> io::Result<()> {
    if !folder.is_dir() {
        let why = format!("{} is not a folder", folder.display());
        return Err(io::Error::new(io::ErrorKind::NotADirectory, why));
    }
    builder.cwd(folder);
    Ok(())
}

pub struct HostedPty(Box<dyn MasterPty + Send>);

impl HostedPty {
    pub fn resize(&self, size: TermSize) -> io::Result<()> {
        self.0.resize(pty_size(size)).map_err(to_io)
    }
}

/// How the program ended, as `portable-pty` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedExit {
    pub code: u32,
    pub signal: Option<String>,
}

pub struct HostedChild {
    child: Box<dyn Child + Send + Sync>,
    pid: Pid,
}

impl HostedChild {
    /// The program is a session leader, so this is also its process group.
    pub fn pid(&self) -> Pid {
        self.pid
    }

    /// Blocks until the program ends, reaping it.
    pub fn wait(mut self) -> io::Result<HostedExit> {
        let status = self.child.wait()?;
        Ok(HostedExit {
            code: status.exit_code(),
            signal: status.signal().map(str::to_owned),
        })
    }
}

/// A program running in a pty with nothing rendered: the owner reads its
/// output, writes its input and sizes it.
pub struct Hosted {
    pub pty: HostedPty,
    pub reader: Box<dyn Read + Send>,
    pub writer: Box<dyn Write + Send>,
    pub child: HostedChild,
}

pub fn spawn_hosted(command: &HostedCommand, size: TermSize) -> io::Result<Hosted> {
    let pair = native_pty_system().openpty(pty_size(size)).map_err(to_io)?;
    let mut builder = CommandBuilder::new(&command.program);
    builder.args(&command.args);
    start_in(&mut builder, &command.cwd)?;
    builder.env_clear();
    for (key, value) in &command.environment {
        builder.env(key, value);
    }
    let child = pair.slave.spawn_command(builder).map_err(to_io)?;
    drop(pair.slave);
    let pid = child
        .process_id()
        .and_then(Pid::new)
        .ok_or_else(|| io::Error::other("the program has no process id"))?;
    let reader = pair.master.try_clone_reader().map_err(to_io)?;
    let writer = pair.master.take_writer().map_err(to_io)?;
    Ok(Hosted {
        pty: HostedPty(pair.master),
        reader,
        writer,
        child: HostedChild { child, pid },
    })
}

#[cfg(test)]
mod tests {
    use std::io;

    use agent_core::process::LaunchSpec;
    use ratatui::layout::Rect;

    use super::{HostedCommand, spawn_hosted};
    use crate::{Terminal, Vt100, area_size};

    #[test]
    fn a_program_whose_folder_is_not_there_is_not_started_in_another() {
        let base = tempfile::tempdir().expect("a temp dir");
        let file = base.path().join("file");
        std::fs::write(&file, "").expect("writes");
        let size = area_size(Rect::new(0, 0, 80, 24)).expect("a size");
        for folder in [base.path().join("gone"), file] {
            let hosted = HostedCommand {
                program: "/bin/sh".into(),
                args: vec!["-c".into(), "exit".into()],
                cwd: folder.clone(),
                environment: Vec::new(),
            };
            let shown = LaunchSpec::new("/bin/sh").arg("-c").arg("exit");
            let refused = [
                spawn_hosted(&hosted, size).map(drop),
                Terminal::spawn(&shown.cwd(&folder), size, Vt100::new(size)).map(drop),
            ];
            for refused in refused {
                let why = refused.expect_err("isn't a folder");
                assert_eq!(why.kind(), io::ErrorKind::NotADirectory);
                let said = format!("{} is not a folder", folder.display());
                assert_eq!(why.to_string(), said);
            }
        }
    }
}
