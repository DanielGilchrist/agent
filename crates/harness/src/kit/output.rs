use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use agent_core::transcript::{CommandOutput, Cut};
use nix::errno::Errno;
use nix::fcntl::OFlag;

/// How much of the end of a command's output is read.
pub(crate) const OUTPUT_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unread {
    Gone,
    NotRegular,
    Unreadable(io::ErrorKind),
}

impl fmt::Display for Unread {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Gone => f.write_str("there is nothing at the path"),
            Self::NotRegular => f.write_str("the path is not a regular file"),
            Self::Unreadable(kind) => write!(f, "the file can't be opened: {kind}"),
        }
    }
}

/// Opens `path` as a regular file without following symlinks and reads its
/// last [`OUTPUT_BYTES`] bytes on a UTF-8/line boundary.
pub(crate) fn tail_regular(path: &Path) -> Result<CommandOutput, Unread> {
    let file = open_regular(path)?;
    tail_file(file, OUTPUT_BYTES).map_err(|e| Unread::Unreadable(e.kind()))
}

/// Decodes the last [`OUTPUT_BYTES`] of an in-memory buffer with the same
/// line-boundary and UTF-8 rules as [`tail_regular`].
pub(crate) fn tail_bytes(bytes: &[u8]) -> CommandOutput {
    let total = bytes.len() as u64;
    if total <= OUTPUT_BYTES {
        return decode(bytes, 0);
    }
    let start = total - OUTPUT_BYTES;
    let from = usize::try_from(start - 1).unwrap_or(0);
    decode(&bytes[from..], start)
}

/// The last `window` bytes of a `len` byte file, and one byte before them
/// when there is one, so a line starting exactly at the window's edge is known
/// to start there.
pub(crate) struct Window {
    pub(crate) bytes: Vec<u8>,
    /// Where in the file the last `window` bytes start.
    pub(crate) start: u64,
}

pub(crate) fn read_window(file: &mut std::fs::File, len: u64, window: u64) -> io::Result<Window> {
    let start = len.saturating_sub(window);
    let back = start.min(1);
    file.seek(SeekFrom::Start(start - back))?;
    let mut bytes = Vec::new();
    file.by_ref().take(window + back).read_to_end(&mut bytes)?;
    Ok(Window { bytes, start })
}

pub(crate) fn tail_file(mut file: File, window: u64) -> io::Result<CommandOutput> {
    let meta = file.metadata()?;
    let Window { bytes, start } = read_window(&mut file, meta.len(), window)?;
    let output = decode(&bytes, start);
    Ok(match meta.modified() {
        Ok(modified) => output.changed_at(modified),
        Err(_) => output,
    })
}

/// `path` opened for reading without following a link or waiting on a pipe,
/// if it is a regular file.
pub(crate) fn open_regular(path: &Path) -> Result<File, Unread> {
    let flags = (OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits();
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(path)
        .map_err(|e| match e.raw_os_error() {
            Some(code) if code == Errno::ELOOP as i32 => Unread::NotRegular,
            _ if e.kind() == io::ErrorKind::NotFound => Unread::Gone,
            _ => Unread::Unreadable(e.kind()),
        })?;
    let regular = file
        .metadata()
        .map_err(|e| Unread::Unreadable(e.kind()))?
        .is_file();
    if regular {
        Ok(file)
    } else {
        Err(Unread::NotRegular)
    }
}

/// What `bytes`, read from `start` in the file with one byte before them when
/// `start` isn't 0, say as text. The byte before tells whether the first
/// line starts at the window's edge.
fn decode(bytes: &[u8], start: u64) -> CommandOutput {
    if start == 0 {
        return CommandOutput::of(String::from_utf8_lossy(bytes).into_owned(), Cut::Whole);
    }
    let window = &bytes[1..];
    let first_break = bytes
        .iter()
        .position(|byte| *byte == b'\n')
        .filter(|at| at + 1 < bytes.len());
    let (skipped, shown) = if let Some(at) = first_break {
        (at, &bytes[at + 1..])
    } else {
        let half = window
            .iter()
            .take_while(|byte| **byte & 0b1100_0000 == 0b1000_0000)
            .count();
        (half, &window[half..])
    };
    CommandOutput::of(
        String::from_utf8_lossy(shown).into_owned(),
        Cut::Last {
            bytes: window.len() as u64,
            from: start + skipped as u64,
        },
    )
}
