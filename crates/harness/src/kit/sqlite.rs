use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::time::Duration;

use agent_core::process::{output_within, quiet};
use agent_core::transcript::{ReadTo, TranscriptStamp};
use serde::de::DeserializeOwned;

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
fn sqlite_query(db: &Path, format: &[&str], sql: &str) -> io::Result<Option<String>> {
    if !db.is_file() {
        return Ok(None);
    }
    let mut cmd = quiet("sqlite3");
    cmd.args(format)
        .args(["-cmd", ".timeout 2000", "-cmd", "PRAGMA query_only = ON;"])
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

/// What a read-only query prints. `Ok(None)` when there is no database file.
pub(crate) fn sqlite_query_text(db: &Path, sql: &str) -> io::Result<Option<String>> {
    sqlite_query(db, &[], sql)
}

/// The rows of a read-only query, which can be none. `Ok(None)` when there is
/// no database file.
pub(crate) fn sqlite_query_json<T: DeserializeOwned>(
    db: &Path,
    sql: &str,
) -> io::Result<Option<Vec<T>>> {
    let Some(text) = sqlite_query(db, &["-json"], sql)? else {
        return Ok(None);
    };
    let rows = text.trim();
    if rows.is_empty() {
        return Ok(Some(Vec::new()));
    }
    serde_json::from_str(rows)
        .map(Some)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::create_db;

    #[test]
    fn sqlite_queries_read_wal_databases_without_existing_shm_and_refuse_writes() {
        let temp = tempfile::tempdir().expect("temp dir");
        let db = temp.path().join("wal.db");
        create_db(
            &db,
            "PRAGMA journal_mode=WAL; CREATE TABLE t (v text); INSERT INTO t VALUES ('ok');",
        );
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
