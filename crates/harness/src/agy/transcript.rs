use std::io;
use std::path::Path;
use std::time::SystemTime;

use agent_core::activity::ToolId;
use agent_core::ports::{
    ActivityDetail, ActivityMark, Call, CallKind, CallState, ConversationHistory, Log, Target,
    TranscriptSpeaker,
};
use serde_json::{Map, Value};

use crate::log::{self, LogBuilder, spoken};
use crate::shared::{INPUT, OUTPUT, TARGET, clip, elapsed, parse_questions, text_arg};
use crate::transcript::parse_time;
use crate::transcript_ref;

pub(super) const FALLBACK_TARGET_KEYS: &[&str] =
    &["CommandLine", "Path", "Query", "query", "SearchPath", "Url"];

pub(super) fn strip_user_request(content: &str) -> String {
    if let Some(rest) = content.trim_start().strip_prefix("<USER_REQUEST>")
        && let Some((body, _)) = rest.split_once("</USER_REQUEST>")
    {
        return body.trim().to_owned();
    }
    content.trim().to_owned()
}

pub(super) fn tool_target(name: &str, args: Option<&Map<String, Value>>) -> Target {
    let text = |keys: &[&str]| text_arg(args, keys, TARGET);
    match name {
        "run_command" => text(&["CommandLine"]).map_or(Target::None, Target::Command),
        "read_file" | "edit_file" | "write_file" => {
            text(&["Path"]).map_or(Target::None, |path| Target::Path { path, range: None })
        }
        "search_web" => text(&["query"]).map_or(Target::None, Target::Query),
        "invoke_subagent" => text(&["Role", "Prompt"]).map_or(Target::None, Target::Task),
        _ => text(FALLBACK_TARGET_KEYS).map_or(Target::None, Target::Other),
    }
}

pub(super) fn tool_kind(name: &str) -> CallKind {
    match name {
        "read_file" | "search_web" => CallKind::Explore,
        "edit_file" | "write_file" => CallKind::Edit,
        "invoke_subagent" => CallKind::Delegate { spawned: None },
        "ask_question" => CallKind::Ask,
        _ => CallKind::Other,
    }
}

pub(super) fn last_assistant_message(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    text.lines().rev().find_map(|line| {
        let obj: Value = serde_json::from_str(line).ok()?;
        if kind_of(&obj) != Some("PLANNER_RESPONSE") {
            return None;
        }
        let content = content_of(&obj).trim();
        (!content.is_empty()).then(|| clip(content, crate::LONG))
    })
}

fn records_of(path: &Path) -> io::Result<Vec<Value>> {
    Ok(std::fs::read_to_string(path)?
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect())
}

fn kind_of(record: &Value) -> Option<&str> {
    record.get("type").and_then(Value::as_str)
}

fn content_of(record: &Value) -> &str {
    record.get("content").and_then(Value::as_str).unwrap_or("")
}

pub(super) fn read_activity(path: &Path) -> io::Result<Option<ActivityDetail>> {
    let records = records_of(path)?;
    let newest = records
        .iter()
        .rposition(|record| kind_of(record) == Some("USER_INPUT"))
        .unwrap_or(0);
    Ok(detail_of(path, &records[newest..]))
}

pub(super) fn read_subagent(path: &Path) -> io::Result<Option<Log>> {
    Ok(detail_of(path, &records_of(path)?).map(|detail| detail.log))
}

pub(super) fn read_conversation(path: &Path) -> io::Result<Option<ConversationHistory>> {
    let turns = records_of(path)?
        .iter()
        .filter_map(|record| match kind_of(record)? {
            "USER_INPUT" => spoken(
                TranscriptSpeaker::User,
                &strip_user_request(content_of(record)),
            ),
            "PLANNER_RESPONSE" => spoken(TranscriptSpeaker::Assistant, content_of(record)),
            _ => None,
        })
        .collect();
    Ok(ConversationHistory::new(turns, false))
}

fn detail_of(path: &Path, records: &[Value]) -> Option<ActivityDetail> {
    if records.is_empty() {
        return None;
    }
    let mut log = LogBuilder::default();
    for record in records {
        let at = record
            .get("created_at")
            .and_then(Value::as_str)
            .and_then(parse_time);
        log.heard(at);
        match kind_of(record) {
            Some("USER_INPUT") => user_input(&mut log, record),
            Some("PLANNER_RESPONSE") => planner_response(&mut log, record, at),
            Some("GENERIC") => generic_result(&mut log, record, at),
            _ => {}
        }
    }
    Some(log.detail(transcript_ref(path)))
}

fn step_of(record: &Value) -> Option<u64> {
    record.get("step_index").and_then(Value::as_u64)
}

fn user_input(log: &mut LogBuilder, record: &Value) {
    let prompt = strip_user_request(content_of(record));
    log.prompted(
        (!prompt.is_empty()).then_some(prompt),
        step_of(record).map(|step| ActivityMark::new(step.to_string())),
    );
}

fn planner_response(log: &mut LogBuilder, record: &Value, at: Option<SystemTime>) {
    if let Some(model) = record.get("model").and_then(Value::as_str) {
        log.model = Some(model.to_owned());
    }
    log.said(content_of(record), at);
    let step = step_of(record).unwrap_or(0);
    let calls = record
        .get("tool_calls")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    if calls.is_empty() {
        log.answered();
    } else {
        log.calling();
    }
    for (i, call) in calls.iter().enumerate() {
        let Some(name) = call.get("name").and_then(Value::as_str) else {
            continue;
        };
        let args = call.get("args").and_then(Value::as_object);
        let input = args
            .map(|args| clip(&serde_json::to_string(args).unwrap_or_default(), INPUT))
            .unwrap_or_default();
        let call = Call {
            id: ToolId::new(format!("step-{step}-{i}")),
            tool: name.to_owned(),
            kind: tool_kind(name),
            target: tool_target(name, args),
            state: CallState::Running,
            started: at,
            input,
            output: String::new(),
        };
        if call.kind == CallKind::Ask {
            log.asked(call, parse_questions(args));
        } else {
            log.called(call);
        }
    }
}

/// A result names no call. They come in the order of the calls of their turn.
fn generic_result(log: &mut LogBuilder, record: &Value, at: Option<SystemTime>) {
    let Some(call) = log.next_open() else {
        return;
    };
    let content = content_of(record);
    let output = record
        .get("error")
        .and_then(Value::as_str)
        .filter(|error| !error.is_empty())
        .unwrap_or(content);
    let took = elapsed(call.started, at);
    call.output = clip(output, OUTPUT);
    call.state = match record.get("status").and_then(Value::as_str) {
        Some("RUNNING") => CallState::Running,
        Some("ERROR") => log::failed(output, took).0,
        _ => log::done(content, took).0,
    };
}
