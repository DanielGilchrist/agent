use std::io;
use std::path::Path;
use std::time::{Duration, SystemTime};

use agent_core::activity::ToolId;
use agent_core::ports::{
    ActivityDetail, ActivityMark, Call, CallKind, CallState, ConversationHistory, Log, Target,
    TranscriptSpeaker,
};
use serde::Deserialize;
use serde_json::Value;

use crate::log::{self, LogBuilder, spoken};
use crate::shared::{INPUT, SafeId, TARGET, clip, parse_questions, sqlite_query_json, text_arg};
use crate::transcript_ref;

pub(super) fn epoch_ms_to_system_time(ms: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_millis(ms)
}

pub(super) fn tool_target_text(name: &str, args: Option<&Value>) -> Option<String> {
    match tool_target(name, args) {
        Target::Command(s)
        | Target::Path { path: s, .. }
        | Target::Query(s)
        | Target::Pattern(s)
        | Target::Url(s)
        | Target::Task(s)
        | Target::Other(s) => Some(s),
        Target::Search { pattern, .. } => Some(pattern),
        Target::Todos { .. } | Target::None => None,
    }
}

fn tool_target(name: &str, args: Option<&Value>) -> Target {
    let text = |keys: &[&str]| text_arg(args.and_then(Value::as_object), keys, TARGET);
    match name {
        "shell" | "bash" => text(&["command"]).map_or(Target::None, Target::Command),
        "read" | "edit" | "write" | "patch" => text(&["path", "filePath"])
            .map_or(Target::None, |path| Target::Path { path, range: None }),
        "grep" | "glob" | "websearch" => {
            text(&["pattern", "query"]).map_or(Target::None, Target::Query)
        }
        "subagent" | "task" => text(&["description", "prompt"]).map_or(Target::None, Target::Task),
        _ => text(&["command", "path", "pattern", "query", "url", "description"])
            .map_or(Target::None, Target::Other),
    }
}

fn tool_kind(name: &str) -> CallKind {
    match name {
        "read" | "grep" | "glob" | "websearch" | "webfetch" => CallKind::Explore,
        "edit" | "write" | "patch" => CallKind::Edit,
        "subagent" | "task" => CallKind::Delegate { spawned: None },
        "question" => CallKind::Ask,
        _ => CallKind::Other,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum MessageKind {
    User,
    Assistant,
    Idle,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PartKind {
    Text,
    Tool,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FinishReason {
    ToolCalls,
    Terminal,
    Error,
}

impl FinishReason {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "" => None,
            "tool-calls" => Some(Self::ToolCalls),
            "error" => Some(Self::Error),
            _ => Some(Self::Terminal),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolStatus {
    Completed,
    Failed,
    Running,
}

impl ToolStatus {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "completed" => Some(Self::Completed),
            "error" | "failed" => Some(Self::Failed),
            "running" | "pending" => Some(Self::Running),
            _ => None,
        }
    }
}

#[derive(Debug, Deserialize)]
struct MessageRow {
    id: String,
    #[serde(rename = "type")]
    kind: MessageKind,
    seq: u64,
    time_created: u64,
    time_updated: u64,
    data: String,
}

#[derive(Debug, Deserialize)]
struct PartRow {
    message_id: String,
    #[serde(rename = "type")]
    kind: PartKind,
    call_id: Option<String>,
    time_created: u64,
    time_updated: u64,
    data: String,
}

pub(super) fn read_activity(
    db: &Path,
    session_ref: &Path,
    session_id: &SafeId,
) -> io::Result<Option<ActivityDetail>> {
    let Some((messages, parts)) = load_session(db, session_id)? else {
        return Ok(None);
    };
    let newest = messages
        .iter()
        .rposition(|m| m.kind == MessageKind::User)
        .unwrap_or(0);
    Ok(Some(detail_of(session_ref, &messages[newest..], &parts)))
}

pub(super) fn read_subagent(
    db: &Path,
    session_ref: &Path,
    session_id: &SafeId,
) -> io::Result<Option<Log>> {
    let Some((messages, parts)) = load_session(db, session_id)? else {
        return Ok(None);
    };
    Ok(Some(detail_of(session_ref, &messages, &parts).log))
}

pub(super) fn read_conversation(
    db: &Path,
    session_id: &SafeId,
) -> io::Result<Option<ConversationHistory>> {
    let Some((messages, parts)) = load_session(db, session_id)? else {
        return Ok(None);
    };
    let turns = messages
        .iter()
        .filter_map(|msg| match msg.kind {
            MessageKind::User => spoken(TranscriptSpeaker::User, text_of(&json_of(&msg.data))),
            MessageKind::Assistant => {
                let said: Vec<String> = parts
                    .iter()
                    .filter(|p| p.message_id == msg.id && p.kind == PartKind::Text)
                    .map(|p| text_of(&json_of(&p.data)).trim().to_owned())
                    .filter(|text| !text.is_empty())
                    .collect();
                spoken(TranscriptSpeaker::Assistant, &said.join("\n"))
            }
            MessageKind::Idle | MessageKind::Other => None,
        })
        .collect();
    Ok(ConversationHistory::new(turns, false))
}

fn load_session(
    db: &Path,
    session_id: &SafeId,
) -> io::Result<Option<(Vec<MessageRow>, Vec<PartRow>)>> {
    let id = session_id.as_str();
    let messages_sql = format!(
        "SELECT id, type, seq, time_created, time_updated, data \
         FROM session_message WHERE session_id = '{id}' ORDER BY seq;"
    );
    let Some(messages) = sqlite_query_json::<MessageRow>(db, &messages_sql)? else {
        return Ok(None);
    };
    if messages.is_empty() {
        return Ok(None);
    }
    let parts_sql = format!(
        "SELECT message_id, type, call_id, time_created, time_updated, data \
         FROM session_part WHERE session_id = '{id}' ORDER BY message_id, ordinal;"
    );
    let parts = sqlite_query_json::<PartRow>(db, &parts_sql)?.unwrap_or_default();
    Ok(Some((messages, parts)))
}

fn extract_content_text(content: Option<&Value>) -> String {
    let Some(items) = content.and_then(Value::as_array) else {
        return String::new();
    };
    let mut out = String::new();
    for item in items {
        if item.get("type").and_then(Value::as_str) == Some("text")
            && let Some(text) = item.get("text").and_then(Value::as_str)
        {
            out.push_str(text);
        }
    }
    out
}

fn extract_error(value: Option<&Value>) -> Option<String> {
    let err = value?;
    err.as_str()
        .or_else(|| err.get("message").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| clip(s, crate::LONG))
}

fn json_of(data: &str) -> Value {
    serde_json::from_str(data).unwrap_or(Value::Null)
}

fn text_of(data: &Value) -> &str {
    data.get("text").and_then(Value::as_str).unwrap_or("")
}

fn detail_of(session_ref: &Path, messages: &[MessageRow], parts: &[PartRow]) -> ActivityDetail {
    let mut log = LogBuilder::default();
    for msg in messages {
        log.heard(Some(epoch_ms_to_system_time(msg.time_created)));
        log.heard(Some(epoch_ms_to_system_time(msg.time_updated)));
        let data = json_of(&msg.data);
        match msg.kind {
            MessageKind::User => {
                let prompt = text_of(&data).trim();
                log.prompted(
                    (!prompt.is_empty()).then(|| prompt.to_owned()),
                    Some(ActivityMark::new(msg.seq.to_string())),
                );
            }
            MessageKind::Assistant => {
                let own = parts.iter().filter(|p| p.message_id == msg.id);
                push_assistant(&mut log, &data, own);
            }
            MessageKind::Idle => push_idle(&mut log, &data),
            MessageKind::Other => {}
        }
    }
    log.detail(transcript_ref(session_ref))
}

fn push_assistant<'a>(
    log: &mut LogBuilder,
    data: &Value,
    parts: impl Iterator<Item = &'a PartRow>,
) {
    if let Some(model) = data.get("model")
        && let Some(id) = model.get("id").and_then(Value::as_str)
    {
        log.model = Some(match model.get("providerID").and_then(Value::as_str) {
            Some(provider) => format!("{provider}/{id}"),
            None => id.to_owned(),
        });
    }
    let mut calling = false;
    for part in parts {
        let started = epoch_ms_to_system_time(part.time_created);
        log.heard(Some(epoch_ms_to_system_time(part.time_updated)));
        let data = json_of(&part.data);
        match part.kind {
            PartKind::Text => log.said(text_of(&data), Some(started)),
            PartKind::Tool => {
                if let Some(call) = call_of(part, &data, started) {
                    calling |= call.state == CallState::Running;
                    if call.kind == CallKind::Ask {
                        let args = data.pointer("/state/input").and_then(Value::as_object);
                        log.asked(call, parse_questions(args));
                    } else {
                        log.called(call);
                    }
                }
            }
            PartKind::Other => {}
        }
    }
    let finish = data
        .get("finish")
        .and_then(Value::as_str)
        .and_then(FinishReason::parse);
    log.resumed();
    match (extract_error(data.get("error")), finish) {
        (Some(reason), _) => log.failed(reason),
        (None, Some(FinishReason::Error)) => log.failed("error".into()),
        (None, Some(FinishReason::Terminal)) if !calling => log.finished(),
        (None, Some(FinishReason::Terminal | FinishReason::ToolCalls) | None) => {}
    }
}

fn push_idle(log: &mut LogBuilder, data: &Value) {
    if let Some(reason) = extract_error(data.get("error")) {
        log.failed(reason);
        return;
    }
    match data.get("outcome").and_then(Value::as_str) {
        Some("failed") => log.failed("failed".into()),
        Some("interrupted") => log.interrupted(),
        _ => log.finished(),
    }
}

fn call_of(part: &PartRow, data: &Value, started: SystemTime) -> Option<Call> {
    let name = data.get("name").and_then(Value::as_str)?;
    let id = part
        .call_id
        .as_deref()
        .or_else(|| data.get("id").and_then(Value::as_str))
        .filter(|id| !id.is_empty())?;
    let state = data.get("state");
    let status = state
        .and_then(|s| s.get("status"))
        .and_then(Value::as_str)
        .and_then(ToolStatus::parse)
        .unwrap_or(ToolStatus::Running);
    let args = state.and_then(|s| s.get("input"));
    let input = match args {
        Some(Value::String(text)) => clip(text, INPUT),
        Some(args) => clip(&args.to_string(), INPUT),
        None => String::new(),
    };
    let took = epoch_ms_to_system_time(part.time_updated)
        .duration_since(started)
        .ok();
    let (state, output) = match status {
        ToolStatus::Completed => log::done(
            &extract_content_text(state.and_then(|s| s.get("content"))),
            took,
        ),
        ToolStatus::Failed => log::failed(
            &extract_error(state.and_then(|s| s.get("error"))).unwrap_or_else(|| "failed".into()),
            took,
        ),
        ToolStatus::Running => (CallState::Running, String::new()),
    };
    Some(Call {
        id: ToolId::new(id),
        tool: name.to_owned(),
        kind: tool_kind(name),
        target: tool_target(name, args),
        state,
        started: Some(started),
        input,
        output,
    })
}
