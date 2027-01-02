use std::io::{self, BufRead, Read};
use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::kit::output::{Window, read_window};

/// The start of a line, and how it ended.
pub(crate) struct LinePrefix {
    pub(crate) text: Vec<u8>,
    /// The bytes of the whole line, with its line break.
    len: u64,
    ended: Ended,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ended {
    AtLineBreak,
    /// The file ended first, so it may still be being written.
    AtTheEnd,
}

/// The first `max` bytes of each line of `reader`, so a line of any length
/// costs at most that much memory.
pub(crate) struct LinePrefixes<R> {
    reader: R,
    max: u64,
}

impl<R: BufRead> LinePrefixes<R> {
    pub(crate) fn new(reader: R, max: u64) -> Self {
        Self { reader, max }
    }

    fn skip_rest_of_line(&mut self) -> io::Result<(u64, Ended)> {
        let mut skipped = 0;
        loop {
            let buf = self.reader.fill_buf()?;
            let end = buf.iter().position(|b| *b == b'\n').map(|at| at + 1);
            let used = end.unwrap_or(buf.len());
            self.reader.consume(used);
            skipped += used as u64;
            if end.is_some() {
                return Ok((skipped, Ended::AtLineBreak));
            }
            if used == 0 {
                return Ok((skipped, Ended::AtTheEnd));
            }
        }
    }

    fn read(&mut self) -> io::Result<LinePrefix> {
        let mut text = Vec::new();
        let read = (&mut self.reader)
            .take(self.max)
            .read_until(b'\n', &mut text)? as u64;
        let (skipped, ended) = if text.ends_with(b"\n") {
            (0, Ended::AtLineBreak)
        } else if read == self.max {
            self.skip_rest_of_line()?
        } else {
            (0, Ended::AtTheEnd)
        };
        Ok(LinePrefix {
            text,
            len: read + skipped,
            ended,
        })
    }
}

impl<R: BufRead> Iterator for LinePrefixes<R> {
    type Item = io::Result<LinePrefix>;

    fn next(&mut self) -> Option<Self::Item> {
        self.read()
            .map(|line| (line.len > 0).then_some(line))
            .transpose()
    }
}

/// Gives `each` the first `max` bytes of every whole line of `reader` that
/// starts in `within`, where `reader` is at its start. Returns where the first
/// line that wasn't read starts. One still being written is not read, nor is
/// anything written after it while this reads.
pub(crate) fn read_whole_lines(
    reader: impl BufRead,
    within: Range<u64>,
    max: u64,
    mut each: impl FnMut(&[u8]),
) -> io::Result<u64> {
    let mut lines = LinePrefixes::new(reader, max);
    let mut at = within.start;
    while at < within.end {
        match lines.next().transpose()? {
            Some(line) if line.ended == Ended::AtLineBreak => {
                each(&line.text);
                at += line.len;
            }
            Some(_) | None => break,
        }
    }
    Ok(at)
}

pub(crate) fn contains(line: &[u8], marker: &[u8]) -> bool {
    line.windows(marker.len()).any(|window| window == marker)
}

/// The whole records read from the end of a transcript.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Tail {
    /// They reach the start of the file.
    FromStart(String),
    /// Older records were left unread.
    Partial(String),
}

impl Tail {
    pub(crate) fn text(&self) -> &str {
        match self {
            Self::FromStart(text) | Self::Partial(text) => text,
        }
    }

    pub(crate) fn reaches_start(&self) -> bool {
        matches!(self, Self::FromStart(_))
    }
}

/// `path` resolved through links, with where it lies under `root` (resolved
/// too), or `None` when it isn't under it.
pub(crate) fn resolved_inside(root: &Path, path: &Path) -> io::Result<Option<(PathBuf, PathBuf)>> {
    let root = root.canonicalize()?;
    let path = path.canonicalize()?;
    Ok(path
        .strip_prefix(&root)
        .ok()
        .map(PathBuf::from)
        .map(|inside| (path, inside)))
}

/// The whole records in the last `window` bytes of a `len` byte file,
/// widening the window fourfold up to `max` while it holds none (one huge
/// record).
/// The window reaches one byte back so a record starting exactly at its edge
/// is kept, and the partial one before it is dropped.
pub(crate) fn read_tail(
    file: &mut std::fs::File,
    len: u64,
    mut window: u64,
    max: u64,
) -> io::Result<Tail> {
    loop {
        let Window { bytes, start } = read_window(file, len, window)?;
        let text = String::from_utf8_lossy(&bytes);
        let whole = match (start, text.find('\n')) {
            (0, _) => Some(&text[..]),
            (_, Some(newline)) => Some(&text[newline + 1..]),
            (_, None) => None,
        };
        match whole {
            Some(whole) if whole.contains('\n') || start == 0 || window >= max => {
                let whole = whole.to_string();
                return Ok(if start == 0 {
                    Tail::FromStart(whole)
                } else {
                    Tail::Partial(whole)
                });
            }
            None if window >= max => return Ok(Tail::Partial(String::new())),
            _ => window = (window * 4).min(max),
        }
    }
}
