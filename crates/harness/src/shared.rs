use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use agent_core::activity::{
    AgentId, CommandListing, Common, MainEvent, Reported, SubagentEvent, TranscriptRef,
};
use agent_core::names::{Prompt, SessionName};
use agent_core::ports::{HarnessError, Maker};
use agent_core::process::{output_within, quiet};
use agent_core::transcript::{Choice, Excerpt, Question, ReadTo, Summary, TranscriptStamp};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::{LONG, SNIPPET};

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

/// An id or name a harness gave a tool call or a subagent. An empty one
/// would match every other empty one, so a payload carrying one is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NonEmpty(String);

impl NonEmpty {
    pub(crate) fn parse(raw: String) -> Option<Self> {
        (!raw.is_empty()).then_some(Self(raw))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<NonEmpty> for String {
    fn from(text: NonEmpty) -> Self {
        text.0
    }
}

impl<'de> Deserialize<'de> for NonEmpty {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::parse(String::deserialize(deserializer)?)
            .ok_or_else(|| serde::de::Error::custom("empty id"))
    }
}

/// `event` as told by the agent itself, or by its subagent when there is one.
pub(crate) fn reported(subagent: Option<AgentId>, event: Common) -> Reported {
    match subagent {
        Some(id) => Reported::subagent(id, event),
        None => Reported::main(event),
    }
}

/// The end of the agent's turn as `event`, or of its subagent when there is one.
pub(crate) fn stopped(subagent: Option<AgentId>, event: MainEvent) -> Reported {
    match subagent {
        Some(id) => Reported::subagent(id, SubagentEvent::Stopped),
        None => Reported::main(event),
    }
}

/// A turn that ended with `said`, from a harness that lists no commands.
pub(crate) fn finished(said: Option<&str>) -> MainEvent {
    MainEvent::Finished {
        summary: said
            .map(str::trim)
            .filter(|said| !said.is_empty())
            .map(|said| clip(said, LONG)),
        running: Vec::new(),
        commands: CommandListing::Unknown,
    }
}

/// What a harness said went wrong, which can be nothing.
pub(crate) fn failure(said: &str) -> String {
    if said.trim().is_empty() {
        "error".into()
    } else {
        clip(said, LONG)
    }
}

pub(crate) fn permission_question(
    action: &str,
    resources: &[String],
    message: Option<&str>,
) -> String {
    if let Some(msg) = message.map(str::trim).filter(|s| !s.is_empty()) {
        return clip(msg, SNIPPET);
    }
    match resources {
        [first] => clip(&format!("{action} {first}"), SNIPPET),
        [first, rest @ ..] => clip(&format!("{action} {first} (+{} more)", rest.len()), SNIPPET),
        [] if !action.is_empty() => clip(action, SNIPPET),
        [] => "permission requested".into(),
    }
}

/// The shell command of a hook whose harness reads an answer from its
/// output, so what `report` prints is dropped for an empty one.
pub(crate) fn hook_command(report: &Path, session: &str) -> String {
    let report = report.to_string_lossy();
    let report = shell_words::quote(&report);
    let session = shell_words::quote(session);
    format!("{report} event {session} >/dev/null 2>&1; printf '{{}}'")
}

pub(crate) fn failed(context: impl Into<String>) -> impl FnOnce(io::Error) -> HarnessError {
    let context = context.into();
    move |source| HarnessError { context, source }
}

/// Whose a file at `inside` the scratch directory is, for a harness that keeps
/// its own in `dir`.
pub(crate) fn made_under(inside: &Path, dir: &str) -> Maker {
    if inside.starts_with(dir) {
        Maker::Harness
    } else {
        Maker::Agent
    }
}

pub(crate) fn lost_note(session: &SessionName, at: &TranscriptRef) -> String {
    format!(
        "{session}: its conversation at {} can't be resumed, so it starts a new one",
        at.as_str()
    )
}

pub(crate) fn text_arg(
    args: Option<&Map<String, Value>>,
    keys: &[&str],
    max: usize,
) -> Option<String> {
    let args = args?;
    keys.iter()
        .filter_map(|key| args.get(*key).and_then(Value::as_str))
        .find(|text| !text.trim().is_empty())
        .map(|text| clip(text, max))
}

fn questions_of(args: Option<&Map<String, Value>>) -> &[Value] {
    args.and_then(|args| args.get("questions"))
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

pub(crate) fn first_question(args: Option<&Map<String, Value>>) -> Option<String> {
    text_arg(
        questions_of(args).first()?.as_object(),
        &["question", "prompt"],
        SUMMARY,
    )
}

pub(crate) fn parse_questions(args: Option<&Map<String, Value>>) -> Vec<Question> {
    let text = |value: &Value, key: &str| {
        let text = value.get(key).and_then(Value::as_str);
        text.unwrap_or_default().to_owned()
    };
    questions_of(args)
        .iter()
        .take(4)
        .filter_map(|item| {
            Some(Question {
                header: text(item, "header"),
                text: item.get("question")?.as_str()?.to_owned(),
                options: item
                    .get("options")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .take(8)
                    .filter_map(|option| {
                        let label = option.as_str().or_else(|| option.get("label")?.as_str())?;
                        Some(Choice {
                            label: label.to_owned(),
                            description: text(option, "description"),
                        })
                    })
                    .collect(),
                multi: ["multiple", "is_multi_select"]
                    .iter()
                    .any(|key| item.get(*key).and_then(Value::as_bool) == Some(true)),
            })
        })
        .collect()
}

/// The file `path` leads to, which a link can name before it exists.
fn behind_links(path: &Path) -> io::Result<PathBuf> {
    match path.canonicalize() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => match std::fs::read_link(path) {
            Ok(to) => behind_links(&path.parent().unwrap_or(path).join(to)),
            Err(_) => Ok(path.to_path_buf()),
        },
        found => found,
    }
}

/// Writes a file of the user's own. A link stays one, and the file it leads
/// to keeps its permissions.
pub(crate) fn write_users_file(path: &Path, contents: &[u8]) -> io::Result<()> {
    write_atomic(&behind_links(path)?, contents)
}

/// Writes `file` in the folder `dir` of an agent's scratch directory, where
/// the agent can leave links. None is followed, so nothing outside is written.
pub(crate) fn write_scratch_file(
    scratch: &Path,
    dir: &str,
    file: &str,
    contents: &[u8],
) -> io::Result<()> {
    std::fs::create_dir_all(scratch)?;
    let mut at = scratch.to_path_buf();
    for part in Path::new(dir) {
        at.push(part);
        match std::fs::create_dir(&at) {
            Err(_) if at.symlink_metadata().is_ok_and(|found| found.is_dir()) => (),
            made => made?,
        }
    }
    write_atomic(&at.join(file), contents)
}

/// A crash, or another launch at the same time, never leaves part of a file.
/// A link at `path` is replaced.
fn write_atomic(path: &Path, contents: &[u8]) -> io::Result<()> {
    let tmp = path.with_file_name(format!(".{}.tmp", Uuid::new_v4()));
    File::create_new(&tmp)
        .and_then(|mut file| {
            if let Ok(replaced) = path.symlink_metadata()
                && replaced.is_file()
            {
                file.set_permissions(replaced.permissions())?;
            }
            file.write_all(contents)
        })
        .and_then(|()| std::fs::rename(&tmp, path))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
}

pub(crate) fn elapsed(start: Option<SystemTime>, end: Option<SystemTime>) -> Option<Duration> {
    end?.duration_since(start?).ok()
}

/// A year, month and day of the Gregorian calendar with an hour, minute and
/// second, in UTC. One that doesn't exist, or is before 1970, is no time.
pub(crate) fn utc_time(
    (year, month, day): (i64, i64, i64),
    (hour, minute, second): (u64, u64, u64),
) -> Option<SystemTime> {
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days_in_month = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    if !(1970..=9999).contains(&year)
        || !(1..=days_in_month).contains(&day)
        || hour >= 24
        || minute >= 60
        || second >= 60
    {
        return None;
    }
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = u64::try_from(era * 146_097 + doe - 719_468).ok()?;
    SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(
        days * 86_400 + hour * 3600 + minute * 60 + second,
    ))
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
    use crate::fixtures::create_db;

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

    #[test]
    fn a_file_is_written_where_a_link_leads_before_there_is_one() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (link, file) = (temp.path().join("link"), temp.path().join("file"));
        std::os::unix::fs::symlink("file", &link).expect("links");
        write_users_file(&link, b"new").expect("writes");
        assert!(link.is_symlink());
        assert_eq!(std::fs::read(&file).expect("reads"), b"new");
    }

    #[test]
    fn a_link_that_leads_nowhere_is_refused_and_left() {
        let temp = tempfile::tempdir().expect("temp dir");
        let link = temp.path().join("link");
        std::os::unix::fs::symlink("link", &link).expect("links");
        assert!(write_users_file(&link, b"new").is_err());
        assert!(link.is_symlink());
    }

    #[test]
    fn a_scratch_file_is_never_written_through_a_link() {
        let temp = tempfile::tempdir().expect("temp dir");
        let [scratch, outside] = ["scratch", "outside"].map(|dir| temp.path().join(dir));
        std::fs::create_dir_all(&outside).expect("makes");
        let mine = outside.join("hooks.json");
        std::fs::write(&mine, "mine").expect("writes");
        let write = || write_scratch_file(&scratch, "hooks/.agents", "hooks.json", b"new");
        write().expect("writes");

        let hooks = scratch.join("hooks/.agents/hooks.json");
        std::fs::remove_file(&hooks).expect("removes");
        std::os::unix::fs::symlink(&mine, &hooks).expect("links");
        write().expect("replaces the link");
        assert!(!hooks.is_symlink());
        assert_eq!(std::fs::read(&hooks).expect("reads"), b"new");

        for dir in ["hooks/.agents", "hooks"] {
            std::fs::remove_dir_all(scratch.join(dir)).expect("removes");
            std::os::unix::fs::symlink(&outside, scratch.join(dir)).expect("links");
            assert!(write().is_err(), "{dir}");
            std::fs::remove_file(scratch.join(dir)).expect("unlinks");
            write().expect("a folder again");
        }
        let left = std::fs::read_dir(&outside).expect("reads").count();
        assert_eq!(
            (std::fs::read(&mine).expect("reads"), left),
            (b"mine".to_vec(), 1)
        );
    }

    #[test]
    fn a_date_or_time_that_does_not_exist_is_no_time() {
        for (date, time) in [
            ((2026, 2, 29), (0, 0, 0)),
            ((2100, 2, 29), (0, 0, 0)),
            ((2026, 4, 31), (0, 0, 0)),
            ((2026, 12, 32), (0, 0, 0)),
            ((2026, 1, 0), (0, 0, 0)),
            ((2026, 0, 1), (0, 0, 0)),
            ((2026, 13, 1), (0, 0, 0)),
            ((1969, 12, 31), (0, 0, 0)),
            ((i64::MAX, 1, 1), (0, 0, 0)),
            ((i64::MIN, 1, 1), (0, 0, 0)),
            ((2026, 1, 1), (24, 0, 0)),
            ((2026, 1, 1), (0, 60, 0)),
            ((2026, 1, 1), (0, 0, 60)),
            ((2026, 1, 1), (u64::MAX, 0, 0)),
        ] {
            assert_eq!(utc_time(date, time), None, "{date:?} {time:?}");
        }
        let leap = SystemTime::UNIX_EPOCH + Duration::from_secs(951_868_799);
        assert_eq!(utc_time((2000, 2, 29), (23, 59, 59)), Some(leap));
    }
}
