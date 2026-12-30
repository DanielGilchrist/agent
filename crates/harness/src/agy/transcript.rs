use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::path::Path;
use std::time::{Duration, SystemTime};

use agent_core::activity::{ToolId, TranscriptRef};
use agent_core::ports::{
    ActivityDetail, ActivityMark, Asked, Call, CallKind, CallState, Choice, ConversationHistory,
    Log, LogEntry, Outcome, Progress, Question, Target, TranscriptSpeaker, TranscriptTurn,
};
use serde_json::Value;

use crate::shared::{INPUT, LOG_ENTRIES, OUTPUT, SAID, SUMMARY, TARGET, clip, excerpt, summary_of};
use crate::transcript::parse_time;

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

fn elapsed(start: Option<SystemTime>, end: Option<SystemTime>) -> Option<Duration> {
    end?.duration_since(start?).ok()
}

fn string_arg(args: Option<&BTreeMap<String, Value>>, keys: &[&str]) -> Option<String> {
    let args = args?;
    keys.iter()
        .find_map(|key| args.get(*key).and_then(Value::as_str))
        .filter(|s| !s.trim().is_empty())
        .map(|s| clip(s, TARGET))
}

pub(super) fn tool_target(name: &str, args: Option<&BTreeMap<String, Value>>) -> Target {
    match name {
        "run_command" => string_arg(args, &["CommandLine"]).map_or(Target::None, Target::Command),
        "read_file" | "edit_file" | "write_file" => string_arg(args, &["Path"])
            .map_or(Target::None, |path| Target::Path { path, range: None }),
        "search_web" => string_arg(args, &["query"]).map_or(Target::None, Target::Query),
        "invoke_subagent" => {
            string_arg(args, &["Role", "Prompt"]).map_or(Target::None, Target::Task)
        }
        _ => string_arg(args, FALLBACK_TARGET_KEYS).map_or(Target::None, Target::Other),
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

pub(super) fn first_question(args: Option<&BTreeMap<String, Value>>) -> Option<String> {
    let questions = args?.get("questions")?.as_array()?;
    let text = questions.first()?.get("question")?.as_str()?.trim();
    (!text.is_empty()).then(|| clip(text, SUMMARY))
}

fn parse_questions(args: Option<&BTreeMap<String, Value>>) -> Vec<Question> {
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
            let multi = item
                .get("is_multi_select")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let options = item
                .get("options")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .take(8)
                .filter_map(|opt| {
                    let label = opt.as_str()?;
                    Some(Choice {
                        label: label.to_owned(),
                        description: String::new(),
                    })
                })
                .collect();
            Some(Question {
                header: String::new(),
                text,
                options,
                multi,
            })
        })
        .collect()
}

pub(super) fn last_assistant_message(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    text.lines().rev().find_map(|line| {
        let obj: Value = serde_json::from_str(line).ok()?;
        if obj.get("type").and_then(Value::as_str) != Some("PLANNER_RESPONSE") {
            return None;
        }
        let content = obj.get("content").and_then(Value::as_str)?.trim();
        (!content.is_empty()).then(|| clip(content, crate::LONG))
    })
}

pub(super) fn read_activity(path: &Path) -> io::Result<Option<ActivityDetail>> {
    let text = std::fs::read_to_string(path)?;
    let records: Vec<Value> = text
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    if records.is_empty() {
        return Ok(None);
    }

    let last_user_idx = records
        .iter()
        .rposition(|r| r.get("type").and_then(Value::as_str) == Some("USER_INPUT"));
    let slice = match last_user_idx {
        Some(idx) => &records[idx..],
        None => &records[..],
    };

    let (log, mark, asked, finished) = build_log(path, slice);
    let took = elapsed(log.started, log.last_heard);
    let progress = match (finished, asked) {
        (true, _) => Progress::Finished { took },
        (false, asked) => Progress::Running { asked },
    };
    Ok(Some(ActivityDetail {
        log,
        mark,
        progress,
    }))
}

pub(super) fn read_subagent(path: &Path) -> io::Result<Option<Log>> {
    let text = std::fs::read_to_string(path)?;
    let records: Vec<Value> = text
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    if records.is_empty() {
        return Ok(None);
    }
    let (log, _, _, _) = build_log(path, &records);
    Ok(Some(log))
}

pub(super) fn read_conversation(path: &Path) -> io::Result<Option<ConversationHistory>> {
    let text = std::fs::read_to_string(path)?;
    let mut turns = Vec::new();
    for line in text.lines() {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match record.get("type").and_then(Value::as_str) {
            Some("USER_INPUT") => {
                if let Some(content) = record.get("content").and_then(Value::as_str) {
                    let text = strip_user_request(content);
                    if !text.is_empty() {
                        turns.push(TranscriptTurn {
                            speaker: TranscriptSpeaker::User,
                            text,
                        });
                    }
                }
            }
            Some("PLANNER_RESPONSE") => {
                if let Some(content) = record.get("content").and_then(Value::as_str) {
                    let text = content.trim();
                    if !text.is_empty() {
                        turns.push(TranscriptTurn {
                            speaker: TranscriptSpeaker::Assistant,
                            text: text.to_owned(),
                        });
                    }
                }
            }
            _ => {}
        }
    }
    Ok(ConversationHistory::new(turns, false))
}

#[derive(Default)]
struct LogBuilder {
    prompt: Option<String>,
    mark: Option<ActivityMark>,
    model: Option<String>,
    started: Option<SystemTime>,
    last_heard: Option<SystemTime>,
    entries: Vec<LogEntry>,
    pending_calls: VecDeque<(usize, Option<BTreeMap<String, Value>>)>,
    last_said: Option<String>,
    last_has_tools: bool,
}

impl LogBuilder {
    fn push(&mut self, record: &Value) {
        let at = record
            .get("created_at")
            .and_then(Value::as_str)
            .and_then(parse_time);
        if self.started.is_none() {
            self.started = at;
        }
        if at.is_some() {
            self.last_heard = at;
        }
        match record.get("type").and_then(Value::as_str) {
            Some("USER_INPUT") => self.user_input(record),
            Some("PLANNER_RESPONSE") => self.planner_response(record, at),
            Some("GENERIC") => self.generic_result(record, at),
            _ => {}
        }
    }

    fn user_input(&mut self, record: &Value) {
        if self.prompt.is_none() {
            self.prompt = record
                .get("content")
                .and_then(Value::as_str)
                .map(strip_user_request)
                .filter(|s| !s.is_empty());
        }
        if self.mark.is_none() {
            self.mark = record
                .get("step_index")
                .and_then(Value::as_u64)
                .map(|idx| ActivityMark::new(idx.to_string()));
        }
        self.last_has_tools = false;
    }

    fn planner_response(&mut self, record: &Value, at: Option<SystemTime>) {
        if let Some(m) = record.get("model").and_then(Value::as_str) {
            self.model = Some(m.to_owned());
        }
        if let Some(content) = record.get("content").and_then(Value::as_str)
            && !content.trim().is_empty()
        {
            self.last_said = Some(clip(content, crate::LONG));
            self.entries.push(LogEntry::Said {
                text: clip(content, SAID),
                at,
            });
        }
        let step = record
            .get("step_index")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let tool_calls = record
            .get("tool_calls")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        self.last_has_tools = !tool_calls.is_empty();
        for (i, tc) in tool_calls.into_iter().enumerate() {
            let Some(name) = tc.get("name").and_then(Value::as_str) else {
                continue;
            };
            let args: Option<BTreeMap<String, Value>> = tc
                .get("args")
                .and_then(|v| serde_json::from_value(v.clone()).ok());
            let input = args
                .as_ref()
                .map(|a| clip(&serde_json::to_string(a).unwrap_or_default(), INPUT))
                .unwrap_or_default();
            let call = Call {
                id: ToolId::new(format!("step-{step}-{i}")),
                tool: name.to_owned(),
                kind: tool_kind(name),
                target: tool_target(name, args.as_ref()),
                state: CallState::Running,
                started: at,
                input,
                output: String::new(),
            };
            self.entries.push(LogEntry::Called(Box::new(call)));
            self.pending_calls.push_back((self.entries.len() - 1, args));
        }
    }

    fn generic_result(&mut self, record: &Value, at: Option<SystemTime>) {
        let status = record.get("status").and_then(Value::as_str).unwrap_or("");
        let entry_idx = if status == "RUNNING" {
            let Some(&(idx, _)) = self.pending_calls.front() else {
                return;
            };
            idx
        } else {
            let Some((idx, _)) = self.pending_calls.pop_front() else {
                return;
            };
            idx
        };
        let Some(LogEntry::Called(call)) = self.entries.get_mut(entry_idx) else {
            return;
        };
        let content = record.get("content").and_then(Value::as_str).unwrap_or("");
        let err = record.get("error").and_then(Value::as_str).unwrap_or("");
        let took = elapsed(call.started, at);
        call.output = clip(if err.is_empty() { content } else { err }, OUTPUT);
        call.state = match status {
            "RUNNING" => CallState::Running,
            "ERROR" => CallState::Failed {
                code: None,
                excerpt: excerpt(if err.is_empty() { content } else { err }),
                took,
            },
            _ => CallState::Done {
                summary: summary_of(content),
                took,
            },
        };
    }

    fn finish(mut self, path: &Path) -> (Log, Option<ActivityMark>, Option<Asked>, bool) {
        let asked = self.pending_calls.iter().find_map(|(idx, args)| {
            let Some(LogEntry::Called(call)) = self.entries.get(*idx) else {
                return None;
            };
            if !matches!(call.kind, CallKind::Ask) {
                return None;
            }
            Some(Asked {
                call: call.id.clone(),
                questions: parse_questions(args.as_ref()),
            })
        });
        let finished =
            !self.last_has_tools && self.pending_calls.is_empty() && self.last_said.is_some();
        let outcome = if finished {
            Outcome::Finished {
                report: self.last_said,
            }
        } else {
            Outcome::Running
        };
        let truncated = self.entries.len() > LOG_ENTRIES;
        if truncated {
            let drop = self.entries.len() - LOG_ENTRIES;
            self.entries.drain(..drop);
        }
        (
            Log {
                prompt: self.prompt,
                log: self.entries,
                transcript: TranscriptRef::new(path.to_string_lossy()),
                outcome,
                model: self.model,
                started: self.started,
                last_heard: self.last_heard,
                truncated,
            },
            self.mark,
            asked,
            finished,
        )
    }
}

fn build_log(path: &Path, records: &[Value]) -> (Log, Option<ActivityMark>, Option<Asked>, bool) {
    let mut builder = LogBuilder::default();
    for record in records {
        builder.push(record);
    }
    builder.finish(path)
}
