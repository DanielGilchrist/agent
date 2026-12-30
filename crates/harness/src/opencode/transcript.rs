use std::io;
use std::path::Path;
use std::time::{Duration, SystemTime};

use agent_core::activity::{ToolId, TranscriptRef};
use agent_core::ports::{
    ActivityDetail, ActivityMark, Asked, Call, CallKind, CallState, Choice, ConversationHistory,
    Log, LogEntry, Outcome, Progress, Question, Target, TranscriptSpeaker, TranscriptTurn,
};
use serde::Deserialize;
use serde_json::Value;

use crate::shared::{
    INPUT, LOG_ENTRIES, OUTPUT, SAID, SUMMARY, SafeId, TARGET, clip, excerpt, sqlite_query_json,
    summary_of,
};

pub(super) fn epoch_ms_to_system_time(ms: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_millis(ms)
}

fn string_arg(args: Option<&Value>, keys: &[&str]) -> Option<String> {
    let obj = args?.as_object()?;
    keys.iter()
        .find_map(|key| obj.get(*key).and_then(Value::as_str))
        .filter(|s| !s.trim().is_empty())
        .map(|s| clip(s, TARGET))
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
    match name {
        "shell" | "bash" => string_arg(args, &["command"]).map_or(Target::None, Target::Command),
        "read" | "edit" | "write" | "patch" => string_arg(args, &["path", "filePath"])
            .map_or(Target::None, |path| Target::Path { path, range: None }),
        "grep" | "glob" | "websearch" => {
            string_arg(args, &["pattern", "query"]).map_or(Target::None, Target::Query)
        }
        "subagent" | "task" => {
            string_arg(args, &["description", "prompt"]).map_or(Target::None, Target::Task)
        }
        _ => string_arg(
            args,
            &["command", "path", "pattern", "query", "url", "description"],
        )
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

pub(super) fn first_question(args: Option<&Value>) -> Option<String> {
    let questions = args?.get("questions")?.as_array()?;
    let text = questions.first()?.get("question")?.as_str()?.trim();
    (!text.is_empty()).then(|| clip(text, SUMMARY))
}

fn parse_questions(args: Option<&Value>) -> Vec<Question> {
    let Some(items) = args
        .and_then(|a| a.get("questions"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    items
        .iter()
        .take(4)
        .filter_map(|item| {
            let text = item.get("question")?.as_str()?.to_owned();
            let header = item
                .get("header")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let multi = item
                .get("multiple")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let options = item
                .get("options")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .take(8)
                .filter_map(|opt| {
                    let label = opt.get("label")?.as_str()?.to_owned();
                    let description = opt
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    Some(Choice { label, description })
                })
                .collect();
            Some(Question {
                header,
                text,
                options,
                multi,
            })
        })
        .collect()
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

#[derive(Debug, Default)]
enum TurnState {
    #[default]
    Running,
    Finished,
    Stopped(String),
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
    if messages.is_empty() {
        return Ok(None);
    }
    let last_user_idx = messages.iter().rposition(|m| m.kind == MessageKind::User);
    let slice = match last_user_idx {
        Some(idx) => &messages[idx..],
        None => &messages[..],
    };
    let (log, mark, asked, state) = build_log(session_ref, slice, &parts);
    let took = match (log.started, log.last_heard) {
        (Some(start), Some(end)) => end.duration_since(start).ok(),
        _ => None,
    };
    let progress = match state {
        TurnState::Finished => Progress::Finished { took },
        TurnState::Stopped(_) => Progress::Stopped,
        TurnState::Running => Progress::Running { asked },
    };
    Ok(Some(ActivityDetail {
        log,
        mark,
        progress,
    }))
}

pub(super) fn read_subagent(
    db: &Path,
    session_ref: &Path,
    session_id: &SafeId,
) -> io::Result<Option<Log>> {
    let Some((messages, parts)) = load_session(db, session_id)? else {
        return Ok(None);
    };
    if messages.is_empty() {
        return Ok(None);
    }
    let (log, _, _, _) = build_log(session_ref, &messages, &parts);
    Ok(Some(log))
}

pub(super) fn read_conversation(
    db: &Path,
    session_id: &SafeId,
) -> io::Result<Option<ConversationHistory>> {
    let Some((messages, parts)) = load_session(db, session_id)? else {
        return Ok(None);
    };
    if messages.is_empty() {
        return Ok(None);
    }
    let mut turns = Vec::new();
    for msg in &messages {
        match msg.kind {
            MessageKind::User => {
                let data: Value = serde_json::from_str(&msg.data).unwrap_or(Value::Null);
                let text = data
                    .get("text")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
                if let Some(text) = text {
                    turns.push(TranscriptTurn {
                        speaker: TranscriptSpeaker::User,
                        text,
                    });
                }
            }
            MessageKind::Assistant => {
                let mut combined = String::new();
                for part in parts
                    .iter()
                    .filter(|p| p.message_id == msg.id && p.kind == PartKind::Text)
                {
                    let data: Value = serde_json::from_str(&part.data).unwrap_or(Value::Null);
                    let chunk = data
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .trim();
                    if !chunk.is_empty() {
                        if !combined.is_empty() {
                            combined.push('\n');
                        }
                        combined.push_str(chunk);
                    }
                }
                if !combined.is_empty() {
                    turns.push(TranscriptTurn {
                        speaker: TranscriptSpeaker::Assistant,
                        text: combined,
                    });
                }
            }
            MessageKind::Idle | MessageKind::Other => {}
        }
    }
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
        return Ok(Some((messages, Vec::new())));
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

#[derive(Default)]
struct LogBuilder {
    prompt: Option<String>,
    mark: Option<ActivityMark>,
    model: Option<String>,
    started: Option<SystemTime>,
    last_heard: Option<SystemTime>,
    entries: Vec<LogEntry>,
    last_said: Option<String>,
    asked: Option<Asked>,
    has_running_tool: bool,
    turn_state: TurnState,
}

impl LogBuilder {
    fn touch(&mut self, at: SystemTime) {
        self.last_heard = Some(self.last_heard.map_or(at, |prev| prev.max(at)));
    }

    fn push_message(&mut self, msg: &MessageRow, parts: &[PartRow]) {
        let msg_start = epoch_ms_to_system_time(msg.time_created);
        let msg_end = epoch_ms_to_system_time(msg.time_updated);
        if self.started.is_none() {
            self.started = Some(msg_start);
        }
        self.touch(msg_end);
        let data: Value = serde_json::from_str(&msg.data).unwrap_or(Value::Null);

        match msg.kind {
            MessageKind::User => self.push_user(msg, &data),
            MessageKind::Assistant => self.push_assistant(msg, &data, parts),
            MessageKind::Idle => self.push_idle(&data),
            MessageKind::Other => {}
        }
    }

    fn push_user(&mut self, msg: &MessageRow, data: &Value) {
        if self.prompt.is_none() {
            self.prompt = data
                .get("text")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
        }
        if self.mark.is_none() {
            self.mark = Some(ActivityMark::new(msg.seq.to_string()));
        }
        self.turn_state = TurnState::Running;
        self.has_running_tool = false;
        self.asked = None;
    }

    fn push_assistant(&mut self, msg: &MessageRow, data: &Value, parts: &[PartRow]) {
        if let Some(m) = data.get("model") {
            let provider = m.get("providerID").and_then(Value::as_str);
            let id = m.get("id").and_then(Value::as_str);
            if let (Some(p), Some(i)) = (provider, id) {
                self.model = Some(format!("{p}/{i}"));
            } else if let Some(i) = id {
                self.model = Some(i.to_owned());
            }
        }
        self.has_running_tool = false;
        for part in parts.iter().filter(|p| p.message_id == msg.id) {
            self.push_part(part);
        }
        let error = extract_error(data.get("error"));
        let finish = data
            .get("finish")
            .and_then(Value::as_str)
            .and_then(FinishReason::parse);
        if let Some(reason) = error {
            self.turn_state = TurnState::Stopped(reason);
        } else if finish == Some(FinishReason::Error) {
            self.turn_state = TurnState::Stopped("error".into());
        } else if finish == Some(FinishReason::Terminal) && !self.has_running_tool {
            self.turn_state = TurnState::Finished;
        } else {
            self.turn_state = TurnState::Running;
        }
    }

    fn push_idle(&mut self, data: &Value) {
        if let Some(reason) = extract_error(data.get("error")) {
            self.turn_state = TurnState::Stopped(reason);
            return;
        }
        match data.get("outcome").and_then(Value::as_str) {
            Some("failed") => self.turn_state = TurnState::Stopped("failed".into()),
            Some("interrupted") => self.turn_state = TurnState::Stopped("interrupted".into()),
            _ => {
                if !matches!(self.turn_state, TurnState::Stopped(_)) {
                    self.turn_state = TurnState::Finished;
                }
            }
        }
    }

    fn push_part(&mut self, part: &PartRow) {
        let part_start = epoch_ms_to_system_time(part.time_created);
        let part_end = epoch_ms_to_system_time(part.time_updated);
        self.touch(part_end);
        let pdata: Value = serde_json::from_str(&part.data).unwrap_or(Value::Null);
        match part.kind {
            PartKind::Text => {
                if let Some(text) = pdata.get("text").and_then(Value::as_str)
                    && !text.trim().is_empty()
                {
                    self.last_said = Some(clip(text, crate::LONG));
                    self.entries.push(LogEntry::Said {
                        text: clip(text, SAID),
                        at: Some(part_start),
                    });
                }
            }
            PartKind::Tool => self.push_tool(part, &pdata, part_start, part_end),
            PartKind::Other => {}
        }
    }

    fn push_tool(
        &mut self,
        part: &PartRow,
        pdata: &Value,
        part_start: SystemTime,
        part_end: SystemTime,
    ) {
        let Some(name) = pdata.get("name").and_then(Value::as_str) else {
            return;
        };
        let Some(raw_id) = part
            .call_id
            .as_deref()
            .or_else(|| pdata.get("id").and_then(Value::as_str))
            .filter(|id| !id.is_empty())
        else {
            return;
        };
        let id = ToolId::new(raw_id);
        let state_obj = pdata.get("state");
        let status = state_obj
            .and_then(|s| s.get("status"))
            .and_then(Value::as_str)
            .and_then(ToolStatus::parse)
            .unwrap_or(ToolStatus::Running);
        let input_val = state_obj.and_then(|s| s.get("input"));
        let input = input_val
            .map(|v| {
                if let Some(s) = v.as_str() {
                    clip(s, INPUT)
                } else {
                    clip(&serde_json::to_string(v).unwrap_or_default(), INPUT)
                }
            })
            .unwrap_or_default();
        let took = part_end.duration_since(part_start).ok();
        let kind = tool_kind(name);
        let (state, output) = match status {
            ToolStatus::Completed => {
                let text = extract_content_text(state_obj.and_then(|s| s.get("content")));
                (
                    CallState::Done {
                        summary: summary_of(&text),
                        took,
                    },
                    clip(&text, OUTPUT),
                )
            }
            ToolStatus::Failed => {
                let err_text = extract_error(state_obj.and_then(|s| s.get("error")))
                    .unwrap_or_else(|| "failed".into());
                (
                    CallState::Failed {
                        code: None,
                        excerpt: excerpt(&err_text),
                        took,
                    },
                    clip(&err_text, OUTPUT),
                )
            }
            ToolStatus::Running => {
                self.has_running_tool = true;
                if matches!(kind, CallKind::Ask) && self.asked.is_none() {
                    self.asked = Some(Asked {
                        call: id.clone(),
                        questions: parse_questions(input_val),
                    });
                }
                (CallState::Running, String::new())
            }
        };
        self.entries.push(LogEntry::Called(Box::new(Call {
            id,
            tool: name.to_owned(),
            kind,
            target: tool_target(name, input_val),
            state,
            started: Some(part_start),
            input,
            output,
        })));
    }

    fn finish(
        mut self,
        session_ref: &Path,
    ) -> (Log, Option<ActivityMark>, Option<Asked>, TurnState) {
        let outcome = match &self.turn_state {
            TurnState::Stopped(reason) => Outcome::Stopped {
                reason: reason.clone(),
            },
            TurnState::Finished => Outcome::Finished {
                report: self.last_said,
            },
            TurnState::Running => Outcome::Running,
        };
        let truncated = self.entries.len() > LOG_ENTRIES;
        if truncated {
            self.entries.drain(..self.entries.len() - LOG_ENTRIES);
        }
        (
            Log {
                prompt: self.prompt,
                log: self.entries,
                transcript: TranscriptRef::new(session_ref.to_string_lossy()),
                outcome,
                model: self.model,
                started: self.started,
                last_heard: self.last_heard,
                truncated,
            },
            self.mark,
            self.asked,
            self.turn_state,
        )
    }
}

fn build_log(
    session_ref: &Path,
    messages: &[MessageRow],
    parts: &[PartRow],
) -> (Log, Option<ActivityMark>, Option<Asked>, TurnState) {
    let mut builder = LogBuilder::default();
    for msg in messages {
        builder.push_message(msg, parts);
    }
    builder.finish(session_ref)
}
