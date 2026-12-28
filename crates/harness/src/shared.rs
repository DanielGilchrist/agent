use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::time::Duration;

use agent_core::names::Prompt;
use agent_core::ports::{Excerpt, ReadTo, Summary, TranscriptStamp};
use agent_core::process::{output_within, quiet};
use serde::de::DeserializeOwned;

pub(crate) const SAID: usize = 1200;
pub(crate) const INPUT: usize = 1000;
pub(crate) const OUTPUT: usize = 2000;
pub(crate) const LOG_ENTRIES: usize = 400;
pub(crate) const SUMMARY: usize = 160;
pub(crate) const TARGET: usize = 240;
pub(crate) const EXCERPT: usize = 3;

const SQLITE_TIMEOUT: Duration = Duration::from_secs(5);

/// An identifier safe to interpolate into SQLite queries or file names:
/// non-empty ASCII alphanumerics, `-`, and `_`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct SafeId(String);

impl SafeId {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        (!raw.is_empty()
            && raw
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
        .then(|| Self(raw.to_owned()))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

pub(crate) fn bracketed_paste(prompt: &Prompt) -> Vec<u8> {
    format!("\x1b[200~{prompt}\x1b[201~\r").into_bytes()
}

pub(crate) fn clip(text: &str, max: usize) -> String {
    let trimmed = text.trim();
    let mut chars = trimmed.chars();
    let taken: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        format!("{taken}…")
    } else {
        taken
    }
}

pub(crate) fn excerpt(text: &str) -> Excerpt {
    let all: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let lines: Vec<String> = all
        .iter()
        .take(EXCERPT)
        .map(|line| clip(line, SUMMARY))
        .collect();
    let more = all.len().saturating_sub(lines.len());
    Excerpt { lines, more }
}

pub(crate) fn summary_of(text: &str) -> Summary {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    match lines.as_slice() {
        [] => Summary::NoOutput,
        [one] => Summary::Text(clip(one, SUMMARY)),
        many => Summary::Lines(many.len()),
    }
}

fn stamp_of(path: &Path) -> Option<TranscriptStamp> {
    let meta = std::fs::metadata(path).ok()?;
    meta.is_file()
        .then(|| TranscriptStamp::new(meta.len(), meta.modified().ok()))
}

/// Snapshot of a SQLite database file and its `-wal` sidecar (when present).
pub(crate) fn db_read_to(db: &Path) -> Option<ReadTo> {
    let stamp = stamp_of(db)?;
    let mut wal_name = OsString::from(db.as_os_str());
    wal_name.push("-wal");
    let wal = stamp_of(Path::new(&wal_name));
    Some(ReadTo::Database {
        file: db.to_path_buf(),
        db: stamp,
        wal,
    })
}

/// Runs a read-only SQLite query with a busy timeout. Uses `PRAGMA query_only`
/// rather than `-readonly` so WAL-mode databases can coordinate `-shm` without
/// failing with `SQLITE_CANTOPEN (14)`. Returns `Ok(None)` when the database
/// file does not exist; propagates process/SQLite errors.
pub(crate) fn sqlite_query_text(db: &Path, sql: &str) -> io::Result<Option<String>> {
    if !db.is_file() {
        return Ok(None);
    }
    let mut cmd = quiet("sqlite3");
    cmd.args(["-cmd", ".timeout 2000", "-cmd", "PRAGMA query_only = ON;"])
        .arg(db)
        .arg(sql);
    let out = output_within(&mut cmd, SQLITE_TIMEOUT).map_err(io::Error::other)?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(io::Error::other(format!(
            "sqlite3 failed: {}",
            stderr.trim()
        )));
    }
    Ok(Some(String::from_utf8_lossy(&out.stdout).into_owned()))
}

/// Runs a read-only SQLite query returning JSON rows with a busy timeout.
/// Returns `Ok(None)` when the database file does not exist; returns
/// `Ok(Some(Vec::new()))` when the query matches zero rows.
pub(crate) fn sqlite_query_json<T: DeserializeOwned>(
    db: &Path,
    sql: &str,
) -> io::Result<Option<Vec<T>>> {
    if !db.is_file() {
        return Ok(None);
    }
    let mut cmd = quiet("sqlite3");
    cmd.args([
        "-json",
        "-cmd",
        ".timeout 2000",
        "-cmd",
        "PRAGMA query_only = ON;",
    ])
    .arg(db)
    .arg(sql);
    let out = output_within(&mut cmd, SQLITE_TIMEOUT).map_err(io::Error::other)?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(io::Error::other(format!(
            "sqlite3 failed: {}",
            stderr.trim()
        )));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(Some(Vec::new()));
    }
    serde_json::from_str(trimmed)
        .map(Some)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_queries_read_wal_databases_without_existing_shm_and_refuse_writes() {
        let temp = tempfile::tempdir().expect("temp dir");
        let db = temp.path().join("wal.db");
        let status = std::process::Command::new("sqlite3")
            .arg(&db)
            .arg("PRAGMA journal_mode=WAL; CREATE TABLE t (v text); INSERT INTO t VALUES ('ok');")
            .status()
            .expect("sqlite3 runs");
        assert!(status.success());
        let _ = std::fs::remove_file(temp.path().join("wal.db-shm"));

        assert_eq!(
            sqlite_query_text(&db, "SELECT v FROM t;")
                .expect("reads")
                .as_deref()
                .map(str::trim),
            Some("ok")
        );
        assert!(sqlite_query_text(&db, "INSERT INTO t VALUES ('no');").is_err());
    }
}
