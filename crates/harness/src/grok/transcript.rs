use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agent_core::activity::{ToolId, TranscriptRef};
use agent_core::ports::{
    ActivityDetail, ActivityMark, Call, CallKind, CallState, ConversationHistory, Log, LogEntry,
    Outcome, Progress, Target, TranscriptSpeaker, TranscriptTurn,
};
use serde::Deserialize;
use serde_json::Value;

use crate::output::tail_bytes;
use crate::shared::{
    INPUT, LOG_ENTRIES, OUTPUT, SAID, TARGET, clip, sqlite_query_json, summary_of,
};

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
    let last_user = records.iter().rposition(Record::is_user);
    let slice = match last_user {
        Some(idx) => &records[idx..],
        None => records.as_slice(),
    };
    Ok(Some(detail_of(slice, transcript)))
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
    Ok(Some(detail_of(&records, transcript).log))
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
            Record::User { text, .. } => {
                let text = text.trim().to_owned();
                (!text.is_empty()).then_some(TranscriptTurn {
                    speaker: TranscriptSpeaker::User,
                    text,
                })
            }
            Record::Assistant { text, .. } => {
                let text = text.trim().to_owned();
                (!text.is_empty()).then_some(TranscriptTurn {
                    speaker: TranscriptSpeaker::Assistant,
                    text,
                })
            }
            Record::Tool { .. } | Record::Error { .. } => None,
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
        Record::Assistant { .. } | Record::Tool { .. } | Record::Error { .. } => None,
    }))
}

pub(super) fn command_text(
    sqlite: &Path,
    jsonl: Option<&Path>,
    task: &str,
) -> io::Result<Option<String>> {
    let records = load_records(sqlite, jsonl)?;
    Ok(records.into_iter().rev().find_map(|record| match record {
        Record::Tool { id, output, .. } if id == task => Some(output),
        Record::User { .. }
        | Record::Assistant { .. }
        | Record::Tool { .. }
        | Record::Error { .. } => None,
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
        calls: Vec<CallBits>,
        at: Option<SystemTime>,
    },
    Tool {
        id: String,
        name: String,
        output: String,
        failed: bool,
    },
    Error {
        text: String,
        interrupted: bool,
    },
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
                    "tool_use" | "tool-call" => {
                        if let Some(call) = call_of(part) {
                            calls.push(call);
                        }
                    }
                    _ => {}
                }
            }
        }
        Some(_) | None => {}
    }
    Record::Assistant {
        text,
        calls,
        at: None,
    }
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
                id,
                name,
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
        return Some(Record::Error {
            text: content_text(value.get("content").or_else(|| value.get("message"))),
            interrupted: true,
        });
    }
    if kind.contains("error") || value.get("error").is_some() {
        let text = value
            .get("error")
            .map(value_text)
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| content_text(value.get("content")));
        return Some(Record::Error {
            text,
            interrupted: false,
        });
    }
    None
}

struct Walk {
    prompt: Option<String>,
    turns: usize,
    entries: Vec<LogEntry>,
    started: Option<SystemTime>,
    last_heard: Option<SystemTime>,
    last_said: Option<String>,
    interrupted: bool,
    failed: Option<String>,
}

fn walk(records: &[Record]) -> Walk {
    let mut state = Walk {
        prompt: None,
        turns: 0,
        entries: Vec::new(),
        started: None,
        last_heard: None,
        last_said: None,
        interrupted: false,
        failed: None,
    };
    for record in records {
        apply_record(&mut state, record);
    }
    state
}

fn apply_record(state: &mut Walk, record: &Record) {
    match record {
        Record::User { text, at } => {
            state.turns += 1;
            if state.prompt.is_none() {
                state.prompt = Some(text.clone());
            }
            if state.started.is_none() {
                state.started = *at;
            }
            state.last_heard = at.or(state.last_heard);
        }
        Record::Assistant {
            text,
            calls: made,
            at,
        } => {
            state.last_heard = at.or(state.last_heard);
            if !text.trim().is_empty() {
                state.last_said = Some(clip(text, crate::LONG));
                state.entries.push(LogEntry::Said {
                    text: clip(text, SAID),
                    at: *at,
                });
            }
            for call in made {
                state
                    .entries
                    .push(LogEntry::Called(Box::new(open_call(call))));
            }
        }
        Record::Tool {
            id,
            name,
            output,
            failed: tool_failed,
        } => apply_tool(state, id, name, output, *tool_failed),
        Record::Error {
            text,
            interrupted: stop,
        } => {
            if *stop {
                state.interrupted = true;
            } else {
                state.failed = Some(if text.trim().is_empty() {
                    "error".into()
                } else {
                    clip(text, crate::LONG)
                });
            }
        }
    }
}

fn apply_tool(state: &mut Walk, id: &str, name: &str, output: &str, failed: bool) {
    if let Some(LogEntry::Called(call)) = state
        .entries
        .iter_mut()
        .rev()
        .find(|entry| matches!(entry, LogEntry::Called(call) if call.id.as_str() == id))
    {
        finish_call(call, output, failed);
        return;
    }
    let mut call = open_call(&CallBits {
        id: id.to_owned(),
        name: name.to_owned(),
        input: String::new(),
    });
    finish_call(&mut call, output, failed);
    state.entries.push(LogEntry::Called(Box::new(call)));
}

fn detail_of(records: &[Record], transcript: &TranscriptRef) -> ActivityDetail {
    let mut walked = walk(records);
    let mut asked = None;
    let mut running = false;
    for entry in &walked.entries {
        if let LogEntry::Called(call) = entry
            && matches!(call.state, CallState::Running)
        {
            running = true;
            if call.kind == CallKind::Ask {
                asked = Some(agent_core::ports::Asked {
                    call: call.id.clone(),
                    questions: Vec::new(),
                });
            }
        }
    }

    let truncated = walked.entries.len() > LOG_ENTRIES;
    if truncated {
        walked.entries = walked.entries.split_off(walked.entries.len() - LOG_ENTRIES);
    }
    let outcome = if walked.interrupted {
        Outcome::Stopped {
            reason: "interrupted".into(),
        }
    } else if let Some(reason) = walked.failed {
        Outcome::Stopped { reason }
    } else if running {
        Outcome::Running
    } else {
        Outcome::Finished {
            report: walked.last_said.clone(),
        }
    };
    let progress = if matches!(outcome, Outcome::Stopped { .. }) {
        Progress::Stopped
    } else if running || asked.is_some() {
        Progress::Running { asked }
    } else {
        Progress::Finished { took: None }
    };
    let mark = walked
        .prompt
        .as_ref()
        .map(|_| ActivityMark::new(format!("turn-{}", walked.turns)));
    ActivityDetail {
        log: Log {
            prompt: walked.prompt,
            log: walked.entries,
            transcript: transcript.clone(),
            outcome,
            model: None,
            started: walked.started,
            last_heard: walked.last_heard,
            truncated,
        },
        mark,
        progress,
    }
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

fn finish_call(call: &mut Call, output: &str, failed: bool) {
    call.output = clip(output, OUTPUT);
    call.state = if failed {
        CallState::Failed {
            code: None,
            excerpt: crate::shared::excerpt(output),
            took: None,
        }
    } else {
        CallState::Done {
            summary: summary_of(output),
            took: None,
        }
    };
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
    let text = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| value.get(*key).and_then(Value::as_str))
            .filter(|s| !s.trim().is_empty())
            .map(|s| clip(s, TARGET))
    };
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
    let day: u32 = day.parse().ok()?;
    let year: i32 = year.parse().ok()?;
    let (clock, ampm) = time.rsplit_once(' ')?;
    let (hour, minute) = clock.split_once(':')?;
    let mut hour: u32 = hour.parse().ok()?;
    let minute: u32 = minute.parse().ok()?;
    match ampm {
        "AM" if hour == 12 => hour = 0,
        "PM" if hour != 12 => hour += 12,
        "AM" | "PM" => {}
        _ => return None,
    }
    let days = days_from_civil(year, month, day)?;
    let secs = days
        .checked_mul(86_400)?
        .checked_add(i64::from(hour) * 3_600)?
        .checked_add(i64::from(minute) * 60)?;
    UNIX_EPOCH.checked_add(Duration::from_secs(u64::try_from(secs).ok()?))
}

fn month_number(name: &str) -> Option<u32> {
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

fn days_from_civil(year: i32, month: u32, day: u32) -> Option<i64> {
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let year = i64::from(year) - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let mp = i64::from(month) + if month > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

pub(super) fn command_output_of(text: &str) -> agent_core::ports::CommandOutput {
    tail_bytes(text.as_bytes())
}
