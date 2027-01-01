use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use agent_core::activity::{ToolId, TranscriptRef};
use agent_core::ports::{
    ActivityDetail, ActivityMark, Call, CallKind, CallState, ConversationHistory, Log, Target,
    TranscriptSpeaker,
};
use serde::Deserialize;
use serde_json::Value;

use crate::log::{self, LogBuilder, spoken};
use crate::output::tail_bytes;
use crate::shared::{INPUT, TARGET, clip, failure, sqlite_query_json, text_arg, utc_time};

#[derive(Deserialize)]
struct BlobRow {
    doc: String,
}

#[derive(Deserialize)]
struct TitleRow {
    title: Option<String>,
}

pub(super) fn read_title(db: &Path) -> io::Result<Option<String>> {
    let sql = "SELECT json_extract(CAST(value AS TEXT), '$.title') AS title \
               FROM ItemTable WHERE key = 'agentHost:listingProjection' LIMIT 1;";
    let Some(rows) = sqlite_query_json::<TitleRow>(db, sql)? else {
        return Ok(None);
    };
    Ok(rows
        .into_iter()
        .next()
        .and_then(|row| row.title)
        .map(|title| title.trim().to_owned())
        .filter(|title| !title.is_empty()))
}

pub(super) fn read_activity(
    sqlite: &Path,
    jsonl: Option<&Path>,
    transcript: &TranscriptRef,
) -> io::Result<Option<ActivityDetail>> {
    let records = load_records(sqlite, jsonl)?;
    if records.is_empty() {
        return Ok(None);
    }
    let newest = records.iter().rposition(Record::is_user).unwrap_or(0);
    Ok(Some(log_of(&records, newest).detail(transcript.clone())))
}

pub(super) fn read_log(
    sqlite: &Path,
    jsonl: Option<&Path>,
    transcript: &TranscriptRef,
) -> io::Result<Option<Log>> {
    let records = load_records(sqlite, jsonl)?;
    if records.is_empty() {
        return Ok(None);
    }
    Ok(Some(log_of(&records, 0).detail(transcript.clone()).log))
}

pub(super) fn read_conversation(
    sqlite: &Path,
    jsonl: Option<&Path>,
) -> io::Result<Option<ConversationHistory>> {
    let records = load_records(sqlite, jsonl)?;
    if records.is_empty() {
        return Ok(None);
    }
    let turns: Vec<_> = records
        .into_iter()
        .filter_map(|record| match record {
            Record::User { text, .. } => spoken(TranscriptSpeaker::User, &text),
            Record::Assistant { text, .. } => spoken(TranscriptSpeaker::Assistant, &text),
            Record::Tool { .. } | Record::Interrupted | Record::Failed(_) => None,
        })
        .collect();
    Ok(ConversationHistory::new(turns, false))
}

pub(super) fn last_user_prompt(
    sqlite: &Path,
    jsonl: Option<&Path>,
) -> io::Result<Option<(String, Option<SystemTime>)>> {
    let records = load_records(sqlite, jsonl)?;
    Ok(records.iter().rev().find_map(|record| match record {
        Record::User { text, at } => Some((text.clone(), *at)),
        Record::Assistant { .. }
        | Record::Tool { .. }
        | Record::Interrupted
        | Record::Failed(_) => None,
    }))
}

pub(super) fn command_text(
    sqlite: &Path,
    jsonl: Option<&Path>,
    task: &str,
) -> io::Result<Option<String>> {
    let records = load_records(sqlite, jsonl)?;
    Ok(records.into_iter().rev().find_map(|record| match record {
        Record::Tool { bits, output, .. } if bits.id == task => Some(output),
        Record::User { .. }
        | Record::Assistant { .. }
        | Record::Tool { .. }
        | Record::Interrupted
        | Record::Failed(_) => None,
    }))
}

pub(super) fn jsonl_beside(home: &Path, session: &str) -> Option<PathBuf> {
    let projects = home.join("agent-host/projects");
    let entries = fs::read_dir(projects).ok()?;
    for entry in entries.flatten() {
        let path = entry
            .path()
            .join("agent-transcripts")
            .join(session)
            .join(format!("{session}.jsonl"));
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

fn load_records(sqlite: &Path, jsonl: Option<&Path>) -> io::Result<Vec<Record>> {
    let sqlite_records = read_sqlite(sqlite)?;
    if !sqlite_records.is_empty() {
        return Ok(sqlite_records);
    }
    match jsonl {
        Some(path) if path.is_file() => read_jsonl(path),
        Some(_) | None => Ok(Vec::new()),
    }
}

fn read_jsonl(path: &Path) -> io::Result<Vec<Record>> {
    let text = fs::read_to_string(path)?;
    let mut records = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(value) = serde_json::from_str::<Value>(line) {
            records.extend(records_of(&value));
        }
    }
    Ok(records)
}

fn read_sqlite(db: &Path) -> io::Result<Vec<Record>> {
    if !db.is_file() {
        return Ok(Vec::new());
    }
    let sql = "SELECT CAST(value AS TEXT) AS doc FROM cursorDiskKV \
               WHERE CAST(value AS TEXT) LIKE '{%' \
               ORDER BY rowid;";
    let Some(rows) = sqlite_query_json::<BlobRow>(db, sql)? else {
        return Ok(Vec::new());
    };
    let mut records = Vec::new();
    for row in rows {
        if let Ok(value) = serde_json::from_str::<Value>(&row.doc) {
            records.extend(records_of(&value));
        }
    }
    Ok(records)
}

enum Record {
    User {
        text: String,
        at: Option<SystemTime>,
    },
    Assistant {
        text: String,
        /// `None` for a call without an id, which no result can name.
        calls: Vec<Option<CallBits>>,
    },
    Tool {
        bits: CallBits,
        output: String,
        failed: bool,
    },
    Interrupted,
    Failed(String),
}

struct CallBits {
    id: String,
    name: String,
    input: String,
}

impl Record {
    fn is_user(&self) -> bool {
        matches!(self, Self::User { .. })
    }
}

fn records_of(value: &Value) -> Vec<Record> {
    let role = value.get("role").and_then(Value::as_str).unwrap_or("");
    match role {
        "user" => vec![Record::User {
            text: user_text(value),
            at: user_time(value),
        }],
        "assistant" => vec![assistant_of(value)],
        "tool" => tool_records(value),
        _ => error_record(value).into_iter().collect(),
    }
}

fn content_of(value: &Value) -> Option<&Value> {
    value
        .get("content")
        .or_else(|| value.pointer("/message/content"))
}

fn user_text(value: &Value) -> String {
    let raw = content_text(content_of(value));
    extract_user_query(&raw).unwrap_or(raw)
}

fn user_time(value: &Value) -> Option<SystemTime> {
    let raw = content_text(content_of(value));
    timestamp_in(&raw)
}

fn assistant_of(value: &Value) -> Record {
    let content = content_of(value);
    let mut text = String::new();
    let mut calls = Vec::new();
    match content {
        Some(Value::String(s)) => text.clone_from(s),
        Some(Value::Array(parts)) => {
            for part in parts {
                let kind = part.get("type").and_then(Value::as_str).unwrap_or("");
                match kind {
                    "text" => {
                        if let Some(piece) = part.get("text").and_then(Value::as_str) {
                            if !text.is_empty() {
                                text.push('\n');
                            }
                            text.push_str(piece);
                        }
                    }
                    "tool_use" | "tool-call" => calls.push(call_of(part)),
                    _ => {}
                }
            }
        }
        Some(_) | None => {}
    }
    Record::Assistant { text, calls }
}

fn call_of(part: &Value) -> Option<CallBits> {
    let id = part
        .get("id")
        .or_else(|| part.get("toolCallId"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())?
        .to_owned();
    let name = part
        .get("name")
        .or_else(|| part.get("toolName"))
        .and_then(Value::as_str)
        .unwrap_or("tool")
        .to_owned();
    let input = part
        .get("input")
        .or_else(|| part.get("args"))
        .map(value_text)
        .unwrap_or_default();
    Some(CallBits { id, name, input })
}

fn tool_records(value: &Value) -> Vec<Record> {
    let Some(Value::Array(parts)) = content_of(value) else {
        return Vec::new();
    };
    parts
        .iter()
        .filter_map(|part| {
            let kind = part.get("type").and_then(Value::as_str).unwrap_or("");
            if kind != "tool-result" && kind != "tool_result" {
                return None;
            }
            let id = part
                .get("toolCallId")
                .or_else(|| part.get("tool_use_id"))
                .or_else(|| part.get("id"))
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())?
                .to_owned();
            let name = part
                .get("toolName")
                .or_else(|| part.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_owned();
            let output = part
                .get("result")
                .or_else(|| part.get("output"))
                .or_else(|| part.get("content"))
                .map(value_text)
                .unwrap_or_default();
            let failed = part.get("isError").and_then(Value::as_bool) == Some(true)
                || part.get("error").is_some();
            Some(Record::Tool {
                bits: CallBits {
                    id,
                    name,
                    input: String::new(),
                },
                output,
                failed,
            })
        })
        .collect()
}

fn error_record(value: &Value) -> Option<Record> {
    let kind = value
        .get("type")
        .or_else(|| value.get("kind"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if kind.contains("interrupt") || kind.contains("cancel") {
        return Some(Record::Interrupted);
    }
    if kind.contains("error") || value.get("error").is_some() {
        let text = value
            .get("error")
            .map(value_text)
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| content_text(value.get("content")));
        return Some(Record::Failed(text));
    }
    None
}

/// The log from the record at `from` on. A prompt is marked by its place among
/// all the records, which stays as the transcript grows.
fn log_of(records: &[Record], from: usize) -> LogBuilder {
    let mut log = LogBuilder::default();
    for (at_record, record) in records.iter().enumerate().skip(from) {
        match record {
            Record::User { text, at } => {
                log.heard(*at);
                log.prompted(
                    Some(text.clone()),
                    Some(ActivityMark::new(at_record.to_string())),
                );
            }
            Record::Assistant { text, calls } => {
                log.said(text, None);
                for call in calls.iter().flatten().map(open_call) {
                    if call.kind == CallKind::Ask {
                        log.asked(call, Vec::new());
                    } else {
                        log.called(call);
                    }
                }
                if calls.is_empty() {
                    log.answered();
                } else {
                    log.calling();
                }
            }
            Record::Tool {
                bits,
                output,
                failed,
            } => finish_call(&mut log, bits, output, *failed),
            Record::Interrupted => log.interrupted(),
            Record::Failed(why) => log.failed(failure(why)),
        }
    }
    log
}

fn open_call(call: &CallBits) -> Call {
    Call {
        id: ToolId::new(call.id.clone()),
        tool: call.name.clone(),
        kind: kind_of(&call.name),
        target: target_of(&call.name, &call.input),
        state: CallState::Running,
        started: None,
        input: clip(&call.input, INPUT),
        output: String::new(),
    }
}

fn finish_call(log: &mut LogBuilder, bits: &CallBits, output: &str, failed: bool) {
    let (state, output) = if failed {
        log::failed(output, None)
    } else {
        log::done(output, None)
    };
    if let Some(call) = log.call(&bits.id) {
        call.state = state;
        call.output = output;
        return;
    }
    let call = Call {
        state,
        output,
        ..open_call(bits)
    };
    log.called(call);
}

fn kind_of(name: &str) -> CallKind {
    match name {
        "Read" | "read_file" | "Glob" | "list_dir" | "Grep" | "grep" | "WebSearch"
        | "web_search" => CallKind::Explore,
        "Write" | "Edit" | "StrReplace" | "write_file" | "search_replace" => CallKind::Edit,
        "Task" | "Agent" | "spawn_subagent" => CallKind::Delegate { spawned: None },
        "AskUserQuestion" | "ask_question" | "ask_user_question" => CallKind::Ask,
        _ => CallKind::Other,
    }
}

fn target_of(name: &str, input: &str) -> Target {
    let Ok(value) = serde_json::from_str::<Value>(input) else {
        return if input.trim().is_empty() {
            Target::None
        } else {
            Target::Other(clip(input, TARGET))
        };
    };
    let text = |keys: &[&str]| text_arg(value.as_object(), keys, TARGET);
    match name {
        "Bash" | "run_terminal_command" | "Shell" => {
            text(&["command"]).map_or(Target::None, Target::Command)
        }
        "Read" | "read_file" | "Write" | "Edit" | "write_file" => {
            text(&["path", "file_path", "target_file", "filePath"])
                .map_or(Target::None, |path| Target::Path { path, range: None })
        }
        "Glob" | "list_dir" | "Grep" | "grep" => {
            text(&["pattern", "glob_pattern", "query"]).map_or(Target::None, Target::Query)
        }
        _ => text(&["command", "path", "pattern", "query", "url", "description"])
            .map_or(Target::None, Target::Other),
    }
}

fn content_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.trim().to_owned(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| {
                part.get("text")
                    .and_then(Value::as_str)
                    .or_else(|| part.as_str())
            })
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_owned(),
        Some(other) => value_text(other),
        None => String::new(),
    }
}

fn value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn extract_user_query(text: &str) -> Option<String> {
    let start = text.find("<user_query>")? + "<user_query>".len();
    let end = text[start..].find("</user_query>")?;
    let query = text[start..start + end].trim();
    (!query.is_empty()).then(|| query.to_owned())
}

fn timestamp_in(text: &str) -> Option<SystemTime> {
    let start = text.find("<timestamp>")? + "<timestamp>".len();
    let end = text[start..].find("</timestamp>")?;
    parse_stamp(text[start..start + end].trim())
}

/// `Monday, Dec 28, 2026, 11:38 PM (UTC)`
fn parse_stamp(raw: &str) -> Option<SystemTime> {
    let raw = raw.strip_suffix(" (UTC)").unwrap_or(raw);
    let (_, rest) = raw.split_once(", ")?;
    let (month_day, rest) = rest.split_once(", ")?;
    let (year, time) = rest.split_once(", ")?;
    let (month, day) = month_day.split_once(' ')?;
    let month = month_number(month)?;
    let day: i64 = day.parse().ok()?;
    let year: i64 = year.parse().ok()?;
    let (clock, ampm) = time.rsplit_once(' ')?;
    let (hour, minute) = clock.split_once(':')?;
    let mut hour: u64 = hour.parse().ok().filter(|hour| *hour <= 12)?;
    let minute: u64 = minute.parse().ok()?;
    match ampm {
        "AM" if hour == 12 => hour = 0,
        "PM" if hour != 12 => hour += 12,
        "AM" | "PM" => {}
        _ => return None,
    }
    utc_time((year, month, day), (hour, minute, 0))
}

fn month_number(name: &str) -> Option<i64> {
    Some(match name {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    })
}

pub(super) fn command_output_of(text: &str) -> agent_core::ports::CommandOutput {
    tail_bytes(text.as_bytes())
}
