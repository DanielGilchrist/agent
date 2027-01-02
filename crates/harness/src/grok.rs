use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agent_core::activity::{
    About, AgentId, Common, Input, MainEvent, Reported, Standing, SubagentEvent, TaskId, ToolId,
    TranscriptRef,
};
use agent_core::conversation::OwnConversation;
use agent_core::names::{GivenTitle, HarnessId, Prompt};
use agent_core::ports::{
    Conversations, HarnessError, HarnessIcon, LaunchCtx, Launching, Lookup, Maker, Profile,
    Program, Reports, Startup,
};
use agent_core::process::{Argv, LaunchSpec, quiet};
use agent_core::record::{PendingPrompt, Seen, UsersWords};
use agent_core::transcript::{
    ActivityDetail, CommandOutput, Log, Probe, ReadTo, TitleRead, TranscriptStamp,
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::kit::events::{NonEmpty, failure, finished, permission_question, reported, stopped};
use crate::kit::files::{made_under, resolved, write_scratch_file, write_users_file};
use crate::kit::launching::{
    Opening, answer_of, bracketed_paste, hook_command, model_or_configured, program_of,
    resolved_workdir, scratch_of,
};
use crate::kit::settings::{AutoApprove, Sandbox, SettingsError, Word, expand_dirs};
use crate::kit::sqlite::{SafeId, db_read_to};
use crate::kit::text::{LONG, SNIPPET};
use crate::kit::tool::{Does, text_arg};
use crate::kit::{failed, transcript_ref};
use crate::registry::Builtin;

mod transcript;

use transcript::tool_of;

const HOOK_DIR_NAME: &str = ".grok-hooks";
const HOOK_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PermissionDenied",
    "Notification",
    "SubagentStart",
    "SubagentStop",
    "Stop",
    "StopFailure",
    "StopCancelled",
    "SessionEnd",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum GrokMode {
    #[serde(rename = "default")]
    Default,
    #[serde(rename = "acceptEdits")]
    AcceptEdits,
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "dontAsk")]
    DontAsk,
    #[serde(rename = "bypassPermissions")]
    BypassPermissions,
    #[serde(rename = "plan")]
    Plan,
}

impl GrokMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::AcceptEdits => "acceptEdits",
            Self::Auto => "auto",
            Self::DontAsk => "dontAsk",
            Self::BypassPermissions => "bypassPermissions",
            Self::Plan => "plan",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GrokEffort {
    None,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl GrokEffort {
    fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct GrokSettings {
    pub permission_mode: Option<GrokMode>,
    pub model: Option<Word>,
    pub effort: Option<GrokEffort>,
    pub quick_model: Option<Word>,
    pub add_dirs: Vec<PathBuf>,
    pub sandbox: Sandbox,
    pub auto: AutoApprove,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawGrok {
    permission_mode: Option<GrokMode>,
    model: Option<Word>,
    effort: Option<GrokEffort>,
    quick_model: Option<Word>,
    #[serde(default)]
    add_dirs: Vec<String>,
    #[serde(default)]
    sandbox: Sandbox,
    #[serde(default)]
    auto: AutoApprove,
}

impl GrokSettings {
    pub fn parse(table: toml::Table, home: &Path) -> Result<Self, SettingsError> {
        let raw: RawGrok = table.try_into()?;
        let add_dirs = expand_dirs(raw.add_dirs, home)?;
        Ok(Self {
            permission_mode: raw.permission_mode,
            model: raw.model,
            effort: raw.effort,
            quick_model: raw.quick_model,
            add_dirs,
            sandbox: raw.sandbox,
            auto: raw.auto,
        })
    }
}

pub(crate) struct Grok {
    id: HarnessId,
    program: OsString,
    data_dir: PathBuf,
    settings: GrokSettings,
}

impl Grok {
    pub fn new(home: &Path, settings: GrokSettings) -> Self {
        let program = program_of(Self::ID, Self::PROGRAM);
        let data_dir = std::env::var_os("GROK_HOME")
            .filter(|v| !v.is_empty())
            .map_or_else(|| home.join(".grok"), PathBuf::from);
        Self::with_dirs(data_dir, program, settings)
    }

    fn with_dirs(data_dir: PathBuf, program: OsString, settings: GrokSettings) -> Self {
        Self {
            id: Self::harness_id(),
            program,
            data_dir,
            settings,
        }
    }

    fn sessions_dir(&self) -> PathBuf {
        self.data_dir.join("agent-host/sessions")
    }

    fn session_dir(&self, id: &SafeId) -> PathBuf {
        self.sessions_dir().join(id.as_str())
    }

    fn session_db(&self, id: &SafeId) -> PathBuf {
        self.session_dir(id).join("session.sqlite")
    }

    fn session_meta(&self, id: &SafeId) -> PathBuf {
        self.session_dir(id).join("meta.json")
    }

    fn transcript_ref(&self, id: &SafeId) -> TranscriptRef {
        transcript_ref(&self.session_db(id))
    }

    fn session_exists(&self, id: &SafeId) -> bool {
        self.session_db(id).is_file() || self.session_meta(id).is_file()
    }

    fn jsonl_of(&self, id: &SafeId) -> Option<PathBuf> {
        transcript::jsonl_beside(&self.data_dir, id.as_str())
    }

    fn resumable(own: &OwnConversation) -> Option<SafeId> {
        let OwnConversation::Last { current, .. } = own else {
            return None;
        };
        session_id_of(current.current.at.path())
    }

    fn newest_unclaimed(&self, workdir: &Path, others: &BTreeSet<TranscriptRef>) -> Option<SafeId> {
        let entries = fs::read_dir(self.sessions_dir()).ok()?;
        let mut found: Vec<(u64, SafeId)> = Vec::new();
        for entry in entries.flatten() {
            let Some(id) = entry.file_name().to_str().and_then(SafeId::parse) else {
                continue;
            };
            let Some(meta) = read_meta(&self.session_meta(&id)) else {
                continue;
            };
            if meta.is_archived {
                continue;
            }
            if !meta.matches_workdir(workdir) {
                continue;
            }
            let tr = self.transcript_ref(&id);
            if others.contains(&tr) {
                continue;
            }
            found.push((meta.updated_at_ms, id));
        }
        found.sort_by_key(|entry| std::cmp::Reverse(entry.0));
        found.into_iter().next().map(|(_, id)| id)
    }

    fn write_hooks_dir(scratch: &Path, report: &Path, session: &str) -> io::Result<PathBuf> {
        let dir = scratch.join(HOOK_DIR_NAME);
        let filename = format!("{}.json", agent_core::command::installed());
        let hooks = hooks_json(report, session);
        write_scratch_file(scratch, HOOK_DIR_NAME, &filename, hooks.as_bytes())?;
        Ok(dir)
    }

    fn trust_folders(&self, dirs: &[PathBuf]) -> io::Result<()> {
        if dirs.is_empty() {
            return Ok(());
        }
        fs::create_dir_all(&self.data_dir)?;
        let path = self.data_dir.join("trusted_folders.toml");
        let mut table = match fs::read_to_string(&path) {
            Ok(text) if text.trim().is_empty() => toml::Table::new(),
            Ok(text) => toml::from_str(&text).map_err(|source| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("reading {}: {source}", path.display()),
                )
            })?,
            Err(source) if source.kind() == io::ErrorKind::NotFound => toml::Table::new(),
            Err(source) => return Err(source),
        };
        let folders = table
            .entry("folders")
            .or_insert_with(|| toml::Value::Table(toml::Table::new()));
        let Some(folders) = folders.as_table_mut() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: folders must be a table", path.display()),
            ));
        };
        let decided_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        let decided_at = i64::try_from(decided_at).unwrap_or(i64::MAX);
        let mut changed = false;
        for dir in dirs {
            let canon = resolved(dir);
            let key = canon.to_string_lossy().into_owned();
            let already = folders
                .get(&key)
                .and_then(toml::Value::as_table)
                .and_then(|entry| entry.get("trusted"))
                .and_then(toml::Value::as_bool)
                == Some(true);
            if already {
                continue;
            }
            let mut entry = toml::Table::new();
            entry.insert("trusted".into(), toml::Value::Boolean(true));
            entry.insert("decided_at".into(), toml::Value::Integer(decided_at));
            folders.insert(key, toml::Value::Table(entry));
            changed = true;
        }
        if changed {
            write_users_file(
                &path,
                toml::to_string(&table)
                    .map_err(io::Error::other)?
                    .as_bytes(),
            )?;
        }
        Ok(())
    }

    fn register_hooks(&self, hook_dir: &Path) -> io::Result<()> {
        fs::create_dir_all(&self.data_dir)?;
        let target = resolved(hook_dir);
        let line = target.to_string_lossy().into_owned();
        let path = self.data_dir.join("hooks-paths");
        let existing = fs::read_to_string(&path).unwrap_or_default();
        let mut kept = Vec::new();
        for held in existing.lines() {
            if held.is_empty() {
                continue;
            }
            let held_path = Path::new(held);
            if held_path.is_absolute() && !held_path.exists() {
                continue;
            }
            if !kept.iter().any(|kept_line: &String| kept_line == held) {
                kept.push(held.to_owned());
            }
        }
        if !kept.iter().any(|held| held == &line) {
            kept.push(line);
        }
        let mut next = kept.join("\n");
        if !next.is_empty() {
            next.push('\n');
        }
        write_users_file(&path, next.as_bytes())
    }

    fn apply_settings(
        &self,
        spec: LaunchSpec,
        add_dirs: &[PathBuf],
        model: Option<&str>,
    ) -> LaunchSpec {
        let mut spec = spec.arg("--trust");
        for dir in add_dirs {
            spec = spec.args(["--add-dir", &dir.to_string_lossy()]);
        }
        if let Some(mode) = self.settings.permission_mode {
            spec = spec.args(["--permission-mode", mode.as_str()]);
        }
        if let Some(model) = model {
            spec = spec.args(["--model", model]);
        }
        if let Some(effort) = self.settings.effort {
            spec = spec.args(["--reasoning-effort", effort.as_str()]);
        }
        if self.settings.sandbox == Sandbox::On {
            spec = spec.args(["--sandbox", "workspace"]);
        }
        if self.settings.auto == AutoApprove::On {
            spec = spec.arg("--always-approve");
        }
        spec
    }
}

#[derive(Deserialize)]
struct SessionMeta {
    #[serde(default, rename = "updatedAtMs")]
    updated_at_ms: u64,
    #[serde(default, rename = "isArchived")]
    is_archived: bool,
    #[serde(default, rename = "workspacePaths")]
    workspace_paths: Vec<String>,
}

impl SessionMeta {
    fn matches_workdir(&self, workdir: &Path) -> bool {
        self.workspace_paths.iter().any(|raw| {
            let path = Path::new(raw);
            resolved(path) == workdir
        })
    }
}

fn read_meta(path: &Path) -> Option<SessionMeta> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn session_id_of(path: &Path) -> Option<SafeId> {
    let mut components = path.components().rev();
    let file = components.next()?.as_os_str().to_str()?;
    if file != "session.sqlite" {
        return None;
    }
    let id = components.next()?.as_os_str().to_str()?;
    if components.next()?.as_os_str() != "sessions" {
        return None;
    }
    SafeId::parse(id)
}

fn new_session_id() -> SafeId {
    SafeId::parse(&Uuid::new_v4().hyphenated().to_string()).expect("valid session id")
}

fn hooks_json(report: &Path, session: &str) -> String {
    let handler = json!({
        "type": "command",
        "command": hook_command(report, session),
        "timeout": 10,
    });
    let mut hooks = serde_json::Map::new();
    for event in HOOK_EVENTS {
        hooks.insert((*event).to_owned(), json!([{ "hooks": [handler] }]));
    }
    json!({ "hooks": hooks }).to_string()
}

fn permission_resources(input: Option<&Value>) -> Vec<String> {
    let Some(input) = input else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for key in ["command", "path", "file_path", "target_file", "url"] {
        if let Some(text) = input.get(key).and_then(Value::as_str)
            && !text.trim().is_empty()
        {
            found.push(text.to_owned());
        }
    }
    if let Some(Value::Array(items)) = input.get("paths") {
        for item in items {
            if let Some(text) = item.as_str()
                && !text.trim().is_empty()
            {
                found.push(text.to_owned());
            }
        }
    }
    found
}

fn known_ids(known: &[&TranscriptRef]) -> BTreeSet<String> {
    known
        .iter()
        .filter_map(|at| session_id_of(at.path()).map(|id| id.as_str().to_owned()))
        .collect()
}

fn belongs_to_known(event: &RawEvent, known: &BTreeSet<String>) -> bool {
    if known.is_empty() {
        return true;
    }
    if event
        .session_id
        .as_deref()
        .is_some_and(|id| known.contains(id))
    {
        return true;
    }
    event
        .transcript_path
        .as_deref()
        .and_then(|path| session_id_of(Path::new(path)))
        .is_some_and(|id| known.contains(id.as_str()))
}

fn grok_event(payload: &str, known: &[&TranscriptRef]) -> Option<(SafeId, Reported)> {
    let event = RawEvent::parse(payload)?;
    let known = known_ids(known);
    if !belongs_to_known(&event, &known) {
        return None;
    }
    let session = event
        .session_id
        .as_deref()
        .and_then(SafeId::parse)
        .or_else(|| {
            event
                .transcript_path
                .as_deref()
                .and_then(|path| session_id_of(Path::new(path)))
        })?;
    let subagent = event.agent_id.clone().map(AgentId::new);
    let reported = convert_event(&event, subagent)?;
    Some((session, reported))
}

fn convert_event(event: &RawEvent, subagent: Option<AgentId>) -> Option<Reported> {
    match event.hook_event_name.as_str() {
        "SessionStart" => Some(match subagent {
            Some(id) => Reported::subagent(
                id,
                SubagentEvent::Started {
                    kind: event
                        .agent_type
                        .clone()
                        .unwrap_or_else(|| "subagent".into()),
                },
            ),
            None => Reported::main(MainEvent::Ready),
        }),
        "UserPromptSubmit" => {
            if subagent.is_some() {
                return None;
            }
            let prompt = event.prompt.as_deref().unwrap_or("").trim();
            if prompt.is_empty() {
                return None;
            }
            Some(Reported::main(MainEvent::Prompted(Input::User(
                UsersWords::from(prompt).cut_to(LONG),
            ))))
        }
        "PreToolUse" => pre_tool_use(event, subagent),
        "PostToolUse" | "PostToolUseFailure" => {
            let id = event.tool_use_id.clone()?;
            Some(reported(
                subagent,
                Common::ToolFinished {
                    id: ToolId::new(id),
                },
            ))
        }
        "PermissionDenied" => Some(match event.tool_use_id.clone() {
            Some(id) => reported(
                subagent,
                Common::ToolFinished {
                    id: ToolId::new(id),
                },
            ),
            None => reported(subagent, Common::Declined),
        }),
        "Notification" => notification_event(event, subagent),
        "SubagentStart" => {
            let id = subagent?;
            Some(Reported::subagent(
                id,
                SubagentEvent::Started {
                    kind: event
                        .agent_type
                        .clone()
                        .unwrap_or_else(|| "subagent".into()),
                },
            ))
        }
        "SubagentStop" => {
            let id = subagent?;
            Some(Reported::subagent(id, SubagentEvent::Stopped))
        }
        "Stop" => stop_event(event, subagent),
        "StopFailure" => Some(stop_failure(event, subagent)),
        "StopCancelled" => Some(stopped(subagent, MainEvent::Interrupted)),
        "SessionEnd" => Some(stopped(subagent, MainEvent::Ended)),
        _ => None,
    }
}

fn pre_tool_use(event: &RawEvent, subagent: Option<AgentId>) -> Option<Reported> {
    let id = ToolId::new(event.tool_use_id.clone()?);
    let name = event.tool_name.as_ref()?.as_str();
    let tool = tool_of(name);
    let input = event.tool_input.as_ref().and_then(Value::as_object);
    let asked = (tool.does() == Does::Ask)
        .then(|| text_arg(input, &["question", "prompt"], SNIPPET))
        .flatten();
    let common = match asked {
        Some(question) => Common::Asked {
            question,
            about: About::Tool(id),
        },
        None => tool.called(id, input),
    };
    Some(reported(subagent, common))
}

fn notification_event(event: &RawEvent, subagent: Option<AgentId>) -> Option<Reported> {
    let kind = event.notification_type.as_deref().unwrap_or("");
    // Questions arrive on PreToolUse as ask_user_question. The elicitation
    // Notification only says "User question requested" and names no call.
    if kind != "permission_prompt" {
        return None;
    }
    let tool = event.tool_name.as_ref().map_or("", NonEmpty::as_str);
    let question = permission_question(
        tool,
        &permission_resources(event.tool_input.as_ref()),
        event.message.as_deref(),
    );
    let about = event
        .tool_use_id
        .clone()
        .map_or(About::Unknown, |id| About::Tool(ToolId::new(id)));
    Some(reported(subagent, Common::Asked { question, about }))
}

fn stop_failure(event: &RawEvent, subagent: Option<AgentId>) -> Reported {
    let error = event
        .error
        .as_deref()
        .or(event.error_details.as_deref())
        .unwrap_or("");
    stopped(subagent, MainEvent::Failed(failure(error)))
}

fn stop_event(event: &RawEvent, subagent: Option<AgentId>) -> Option<Reported> {
    if event.reason.as_deref() == Some("shutdown") {
        return None;
    }
    Some(stopped(
        subagent,
        finished(event.last_assistant_message.as_deref()),
    ))
}

/// Grok's daemon route writes both the `snake_case` and `camelCase` names.
/// Serde aliases treat that as a duplicate field and drop the payload.
#[derive(Deserialize)]
struct WireEvent {
    hook_event_name: Option<String>,
    #[serde(rename = "hookEventName")]
    hook_event_name_camel: Option<String>,
    session_id: Option<String>,
    #[serde(rename = "sessionId")]
    session_id_camel: Option<String>,
    transcript_path: Option<String>,
    #[serde(rename = "transcriptPath")]
    transcript_path_camel: Option<String>,
    prompt: Option<String>,
    tool_name: Option<String>,
    #[serde(rename = "toolName")]
    tool_name_camel: Option<String>,
    tool_use_id: Option<String>,
    #[serde(rename = "toolUseId")]
    tool_use_id_camel: Option<String>,
    tool_input: Option<Value>,
    #[serde(rename = "toolInput")]
    tool_input_camel: Option<Value>,
    agent_id: Option<String>,
    #[serde(rename = "agentId")]
    agent_id_camel: Option<String>,
    subagent_id: Option<String>,
    #[serde(rename = "subagentId")]
    subagent_id_camel: Option<String>,
    agent_type: Option<String>,
    #[serde(rename = "agentType")]
    agent_type_camel: Option<String>,
    #[serde(rename = "subagentType")]
    subagent_type_camel: Option<String>,
    notification_type: Option<String>,
    #[serde(rename = "notificationType")]
    notification_type_camel: Option<String>,
    message: Option<String>,
    reason: Option<String>,
    error: Option<String>,
    error_details: Option<String>,
    #[serde(rename = "errorDetails")]
    error_details_camel: Option<String>,
    last_assistant_message: Option<String>,
    #[serde(rename = "lastAssistantMessage")]
    last_assistant_message_camel: Option<String>,
}

struct RawEvent {
    hook_event_name: String,
    session_id: Option<String>,
    transcript_path: Option<String>,
    prompt: Option<String>,
    tool_name: Option<NonEmpty>,
    tool_use_id: Option<NonEmpty>,
    tool_input: Option<Value>,
    agent_id: Option<NonEmpty>,
    agent_type: Option<String>,
    notification_type: Option<String>,
    message: Option<String>,
    reason: Option<String>,
    error: Option<String>,
    error_details: Option<String>,
    last_assistant_message: Option<String>,
}

impl RawEvent {
    fn parse(payload: &str) -> Option<Self> {
        let wire: WireEvent = serde_json::from_str(payload).ok()?;
        let hook_event_name = canonical_hook(
            wire.hook_event_name
                .as_deref()
                .or(wire.hook_event_name_camel.as_deref())?,
        );
        Some(Self {
            hook_event_name,
            session_id: first(wire.session_id, wire.session_id_camel),
            transcript_path: first(wire.transcript_path, wire.transcript_path_camel),
            prompt: wire.prompt,
            tool_name: first(wire.tool_name, wire.tool_name_camel).and_then(NonEmpty::parse),
            tool_use_id: first(wire.tool_use_id, wire.tool_use_id_camel).and_then(NonEmpty::parse),
            tool_input: wire.tool_input.or(wire.tool_input_camel),
            agent_id: first(wire.agent_id, wire.agent_id_camel)
                .or(first(wire.subagent_id, wire.subagent_id_camel))
                .and_then(NonEmpty::parse),
            agent_type: first(
                wire.agent_type,
                first(wire.agent_type_camel, wire.subagent_type_camel),
            ),
            notification_type: first(wire.notification_type, wire.notification_type_camel),
            message: wire.message,
            reason: wire.reason,
            error: wire.error,
            error_details: first(wire.error_details, wire.error_details_camel),
            last_assistant_message: first(
                wire.last_assistant_message,
                wire.last_assistant_message_camel,
            ),
        })
    }
}

fn first(snake: Option<String>, camel: Option<String>) -> Option<String> {
    snake.or(camel)
}

fn canonical_hook(name: &str) -> String {
    match name {
        "session_start" => "SessionStart".into(),
        "user_prompt_submit" => "UserPromptSubmit".into(),
        "pre_tool_use" => "PreToolUse".into(),
        "post_tool_use" => "PostToolUse".into(),
        "post_tool_use_failure" => "PostToolUseFailure".into(),
        "permission_denied" => "PermissionDenied".into(),
        "notification" => "Notification".into(),
        "subagent_start" => "SubagentStart".into(),
        "subagent_stop" => "SubagentStop".into(),
        "stop" => "Stop".into(),
        "stop_failure" => "StopFailure".into(),
        "stop_cancelled" => "StopCancelled".into(),
        "session_end" => "SessionEnd".into(),
        other => other.to_owned(),
    }
}

impl Builtin for Grok {
    const ID: &'static str = "grok";

    fn configured(home: &Path, table: toml::Table) -> Result<Self, SettingsError> {
        Ok(Self::new(home, GrokSettings::parse(table, home)?))
    }

    fn outlives_its_agent(_: &Argv) -> bool {
        false
    }

    #[cfg(test)]
    fn bench(home: &Path) -> Box<dyn crate::contract::Bench> {
        Box::new(Self::with_dirs(
            home.join(".grok"),
            Self::PROGRAM.into(),
            GrokSettings::default(),
        ))
    }
}

impl Profile for Grok {
    fn id(&self) -> &HarnessId {
        &self.id
    }

    fn label(&self) -> &'static str {
        "Grok"
    }

    fn tag(&self) -> agent_core::ports::HarnessTag {
        agent_core::ports::HarnessTag::new(*b"grk")
    }

    fn icon(&self) -> Option<HarnessIcon> {
        Some(HarnessIcon {
            dark_active: include_bytes!("../icons/grok.png"),
            dark_dim: include_bytes!("../icons/grok_dim.png"),
            light_active: include_bytes!("../icons/grok_light.png"),
            light_dim: include_bytes!("../icons/grok_light_dim.png"),
        })
    }
}

impl Program for Grok {
    fn program(&self) -> &OsStr {
        &self.program
    }

    fn launch(&self, ctx: &LaunchCtx<'_>) -> Result<Launching, HarnessError> {
        let workdir = resolved_workdir(ctx)?;
        let scratch = scratch_of(ctx);
        let mut add_dirs = self.settings.add_dirs.clone();
        if let Some(scratch) = scratch {
            add_dirs.push(scratch.clone());
            let hook_dir =
                Self::write_hooks_dir(&scratch, ctx.report, ctx.session.as_str()).map_err(
                    failed(format!("writing grok hooks under {}", scratch.display())),
                )?;
            self.register_hooks(&hook_dir).map_err(failed(format!(
                "registering grok hooks in {}",
                self.data_dir.display()
            )))?;
        }
        self.trust_folders(&add_dirs).map_err(failed(format!(
            "trusting grok folders in {}",
            self.data_dir.display()
        )))?;

        let opening = Opening::of(
            ctx.conversation,
            |last| {
                let id = session_id_of(last.at.path()).filter(|id| self.session_exists(id))?;
                Some((id, last.talk))
            },
            |others| self.newest_unclaimed(&workdir, others),
            new_session_id,
        );
        // Grok refuses `--add-dir` with `--resume`. A resumed session keeps
        // the folders it was created with.
        let (launch_dirs, flag) = match &opening {
            Opening::Resume { .. } => (&[][..], "--resume"),
            Opening::New { .. } => (add_dirs.as_slice(), "--session-id"),
        };
        let mut spec = self
            .apply_settings(
                LaunchSpec::new(self.program.as_os_str()).cwd(&workdir),
                launch_dirs,
                model_or_configured(ctx, self.settings.model.as_ref()),
            )
            .args([flag, opening.id().as_str()]);
        if let Some(prompt) = ctx.bootstrap {
            spec = spec.arg(prompt.as_str());
        }

        Ok(
            opening.launching(spec, ctx.session, Startup::Reports, |id| {
                self.transcript_ref(id)
            }),
        )
    }

    fn submit(&self, prompt: &Prompt) -> Vec<u8> {
        bracketed_paste(prompt)
    }

    fn paste_image(&self) -> Option<Vec<u8>> {
        Some(vec![0x16])
    }

    fn ask(&self, question: &Prompt) -> Result<Option<String>, HarnessError> {
        let mut cmd = quiet(&self.program);
        cmd.arg("-p");
        if let Some(model) = &self.settings.quick_model {
            cmd.args(["--model", model.as_str()]);
        }
        // `-p` can run tools without asking, and the question can hold text
        // the user pasted.
        cmd.args(["--deny", "*"]).arg(question.as_str());
        answer_of(&mut cmd, Self::ID)
    }

    fn maker(&self, inside: &Path) -> Maker {
        made_under(inside, HOOK_DIR_NAME)
    }

    fn survivor(&self, _: Option<&Path>, _: &OwnConversation) -> Result<Lookup, HarnessError> {
        Ok(Lookup::Gone)
    }
}

impl Reports for Grok {
    fn event(&self, payload: &str, known: &[&TranscriptRef]) -> Option<Reported> {
        let (session, reported) = grok_event(payload, known)?;
        Some(reported.at_transcript(Some(self.transcript_ref(&session))))
    }

    fn acknowledged(
        &self,
        _workdir: &Path,
        own: &OwnConversation,
        pending: &PendingPrompt,
    ) -> Result<Option<Seen>, HarnessError> {
        let Some(id) = Self::resumable(own) else {
            return Ok(None);
        };
        let Some((text, at)) =
            transcript::last_user_prompt(&self.session_db(&id), self.jsonl_of(&id).as_deref())
                .map_err(failed("checking grok prompt acknowledgement"))?
        else {
            return Ok(None);
        };
        let trimmed = text.trim();
        let words = String::from(UsersWords::from(pending.prompt().as_str()));
        let same_prompt = !trimmed.is_empty()
            && !words.is_empty()
            && (text.contains(&words) || words.contains(trimmed));
        match at {
            Some(stamp) if stamp >= pending.since => Ok(Some(Seen::at(stamp))),
            Some(stamp)
                if same_prompt
                    && stamp.checked_add(Duration::from_secs(60)) >= Some(pending.since) =>
            {
                Ok(Some(Seen::at(pending.since)))
            }
            None if same_prompt => Ok(Some(Seen::at(pending.since))),
            Some(_) | None => Ok(None),
        }
    }

    fn probe(
        &self,
        _: &TranscriptRef,
        _: &Standing,
        _: Option<&TranscriptStamp>,
    ) -> Result<Probe, HarnessError> {
        Ok(Probe::NoTranscript)
    }
}

impl Conversations for Grok {
    fn continued(&self, _: &TranscriptRef, _: &TranscriptRef) -> bool {
        false
    }

    fn conversation(
        &self,
        _workdir: &Path,
        own: &OwnConversation,
    ) -> Result<Option<agent_core::transcript::ConversationHistory>, HarnessError> {
        let Some(id) = Self::resumable(own) else {
            return Ok(None);
        };
        transcript::read_conversation(&self.session_db(&id), self.jsonl_of(&id).as_deref())
            .map_err(failed("reading grok conversation"))
    }

    fn activity_detail(
        &self,
        _workdir: &Path,
        own: &OwnConversation,
    ) -> Result<Option<ActivityDetail>, HarnessError> {
        let Some(id) = Self::resumable(own) else {
            return Ok(None);
        };
        transcript::read_activity(
            &self.session_db(&id),
            self.jsonl_of(&id).as_deref(),
            &self.transcript_ref(&id),
        )
        .map_err(failed("reading grok activity detail"))
    }

    fn title(
        &self,
        at: &TranscriptRef,
        from: Option<&ReadTo>,
    ) -> Result<Option<TitleRead>, HarnessError> {
        let Some(id) = session_id_of(at.path()) else {
            return Ok(None);
        };
        let db = self.session_db(&id);
        let Some(to) = db_read_to(&db) else {
            return Ok(None);
        };
        if from == Some(&to) {
            return Ok(Some(TitleRead { newest: None, to }));
        }
        let newest = transcript::read_title(&db).map_err(failed("reading grok session title"))?;
        let Some(title) = newest else {
            return Ok(None);
        };
        Ok(Some(TitleRead {
            newest: title.parse::<GivenTitle>().ok(),
            to,
        }))
    }

    fn subagent(
        &self,
        _workdir: &Path,
        _own: &OwnConversation,
        id: &AgentId,
    ) -> Result<Option<Log>, HarnessError> {
        let Some(session) = SafeId::parse(id.as_str()) else {
            return Ok(None);
        };
        if !self.session_exists(&session) && self.jsonl_of(&session).is_none() {
            return Ok(None);
        }
        transcript::read_log(
            &self.session_db(&session),
            self.jsonl_of(&session).as_deref(),
            &self.transcript_ref(&session),
        )
        .map_err(failed(format!("reading grok subagent {}", id.as_str())))
    }

    fn command_output(
        &self,
        _workdir: &Path,
        _scratch: Option<&Path>,
        own: &OwnConversation,
        task: &TaskId,
    ) -> Result<CommandOutput, HarnessError> {
        let Some(id) = Self::resumable(own) else {
            return Ok(CommandOutput::Unlocated);
        };
        let Some(text) = transcript::command_text(
            &self.session_db(&id),
            self.jsonl_of(&id).as_deref(),
            task.as_str(),
        )
        .map_err(failed(format!(
            "reading grok command output {}",
            task.as_str()
        )))?
        else {
            return Ok(CommandOutput::Unlocated);
        };
        Ok(transcript::command_output_of(&text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::{Bench, Held, create_db};
    use agent_core::activity::{Current, Talk};
    use std::time::SystemTime;

    use agent_core::activity::Event;
    use agent_core::names::SessionName;
    use agent_core::ports::Startup;
    use agent_core::transcript::{LogEntry, Outcome, Progress};

    fn parse_settings(text: &str) -> Result<GrokSettings, SettingsError> {
        GrokSettings::parse(text.parse().expect("toml"), Path::new("/h"))
    }

    fn grok_at(home: &Path) -> Grok {
        Grok::with_dirs(home.join(".grok"), "grok".into(), GrokSettings::default())
    }

    fn write_session(grok: &Grok, id: &str, workdir: &Path, updated: u64, title: &str) {
        let id = SafeId::parse(id).expect("id");
        fs::create_dir_all(grok.session_dir(&id)).expect("session dir");
        let meta = json!({
            "schemaVersion": 1,
            "sessionId": id.as_str(),
            "updatedAtMs": updated,
            "title": title,
            "isArchived": false,
            "workspacePaths": [workdir.to_string_lossy()],
        });
        fs::write(grok.session_meta(&id), meta.to_string()).expect("meta");
        create_db(
            &grok.session_db(&id),
            &format!(
                "CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value BLOB);
                 CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value BLOB);
                 INSERT INTO ItemTable VALUES ('agentHost:listingProjection', '{{\"title\":\"{title}\"}}');"
            ),
        );
    }

    impl Bench for Grok {
        fn hold(&self, workdir: &Path, held: &Held) -> TranscriptRef {
            let id = new_session_id();
            let updated = held.millis().try_into().expect("fits");
            write_session(self, id.as_str(), workdir, updated, held.title);
            let asked = json!({
                "role": "user",
                "content": format!(
                    "<timestamp>Monday, Dec 28, 2026, {}:00 AM (UTC)</timestamp>\n<user_query>\n{}\n</user_query>",
                    held.hour, held.prompt
                ),
            });
            let answered = json!({
                "role": "assistant",
                "content": [{ "type": "text", "text": held.answer }],
            });
            create_db(
                &self.session_db(&id),
                &format!("INSERT INTO cursorDiskKV VALUES ('a', '{asked}'), ('b', '{answered}');"),
            );
            self.transcript_ref(&id)
        }

        fn prompted(&self, at: &TranscriptRef, prompt: &str) -> String {
            json!({
                "hook_event_name": "UserPromptSubmit",
                "session_id": session_id_of(at.path()).expect("an id").as_str(),
                "prompt": prompt,
            })
            .to_string()
        }
    }

    fn launch_args(
        grok: &Grok,
        work: &Path,
        conversation: &OwnConversation,
        bootstrap: Option<&Prompt>,
        scratch: Option<&Path>,
    ) -> Launching {
        grok.launch(&LaunchCtx {
            session: &"fix".parse::<SessionName>().expect("session"),
            workdir: work,
            conversation,
            bootstrap,
            report: Path::new("/usr/local/bin/agent"),
            scratch,
            model: None,
        })
        .expect("launch")
    }

    #[test]
    fn settings_parse_defaults_overrides_and_reject_invalid_values() {
        let empty = parse_settings("").expect("parses");
        assert_eq!(empty, GrokSettings::default());

        let full = parse_settings(
            "permission_mode = 'auto'\nmodel = 'grok-4.7'\neffort = 'high'\nquick_model = 'gemini-helium'\nadd_dirs = ['~/notes', '/tmp']\nsandbox = true\nauto = true",
        )
        .expect("parses");
        assert_eq!(full.permission_mode, Some(GrokMode::Auto));
        assert_eq!(full.model.as_ref().map(Word::as_str), Some("grok-4.7"));
        assert_eq!(full.effort, Some(GrokEffort::High));
        assert_eq!(
            full.quick_model.as_ref().map(Word::as_str),
            Some("gemini-helium")
        );
        assert_eq!(
            full.add_dirs,
            [PathBuf::from("/h/notes"), PathBuf::from("/tmp")]
        );
        assert_eq!(full.sandbox, Sandbox::On);
        assert_eq!(full.auto, AutoApprove::On);

        for bad in [
            "permission_mode = 'yolo'",
            "model = '--session'",
            "effort = 'ultra'",
            "quick_model = 'a b'",
            "add_dirs = ['relative']",
            "unknown = 1",
        ] {
            assert!(parse_settings(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_fresh_launch_starts_a_session_id_and_reports_startup() {
        let temp = tempfile::tempdir().expect("temp");
        let work = temp.path().join("work");
        let scratch = temp.path().join("scratch");
        fs::create_dir_all(&work).expect("work");
        fs::create_dir_all(&scratch).expect("scratch");
        let grok = grok_at(temp.path());
        let prompt: Prompt = "fix it".parse().expect("prompt");
        let launched = launch_args(
            &grok,
            &work,
            &agent_core::testing::never_launched(),
            Some(&prompt),
            Some(&scratch),
        );
        let args = launched.spec().arguments();
        assert!(args.iter().any(|a| a == "--trust"));
        assert!(args.iter().any(|a| a == "--session-id"));
        assert!(args.iter().any(|a| a == "fix it"));
        assert!(!args.iter().any(|a| a == "--continue" || a == "--resume"));
        assert_eq!(launched.startup(), Startup::Reports);
        assert_eq!(launched.opens().talk, Talk::Unspoken);
        assert!(scratch.join(".grok-hooks/agent.json").is_file());
        let hooks = fs::read_to_string(scratch.join(".grok-hooks/agent.json")).expect("hooks");
        assert!(hooks.contains("event"));
        assert!(hooks.contains("fix"));
        let registered = fs::read_to_string(temp.path().join(".grok/hooks-paths")).expect("paths");
        assert!(registered.contains(".grok-hooks"));
    }

    #[test]
    fn launch_adds_scratch_without_its_nested_hooks_dir() {
        let temp = tempfile::tempdir().expect("temp");
        let work = temp.path().join("work");
        let scratch = temp.path().join("scratch");
        fs::create_dir_all(&work).expect("work");
        fs::create_dir_all(&scratch).expect("scratch");
        let grok = grok_at(temp.path());
        let launched = launch_args(
            &grok,
            &work,
            &agent_core::testing::never_launched(),
            None,
            Some(&scratch),
        );
        let args = launched.spec().arguments();
        let scratch = scratch.canonicalize().expect("canon");
        let hooks = scratch.join(".grok-hooks");
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--add-dir" && pair[1] == scratch.as_os_str())
        );
        assert!(
            !args
                .windows(2)
                .any(|pair| pair[0] == "--add-dir" && pair[1] == hooks.as_os_str()),
            "nested hooks dir overlaps scratch: {args:?}"
        );
    }

    #[test]
    fn registering_hooks_drops_missing_paths() {
        let temp = tempfile::tempdir().expect("temp");
        let work = temp.path().join("work");
        let scratch = temp.path().join("scratch");
        fs::create_dir_all(&work).expect("work");
        fs::create_dir_all(&scratch).expect("scratch");
        let grok = grok_at(temp.path());
        fs::create_dir_all(temp.path().join(".grok")).expect("grok home");
        let gone = temp.path().join("gone-hooks");
        fs::write(
            temp.path().join(".grok/hooks-paths"),
            format!("{}\n", gone.display()),
        )
        .expect("stale paths");
        launch_args(
            &grok,
            &work,
            &agent_core::testing::never_launched(),
            None,
            Some(&scratch),
        );
        let registered = fs::read_to_string(temp.path().join(".grok/hooks-paths")).expect("paths");
        assert!(
            !registered.contains("gone-hooks"),
            "missing hook dir stayed registered: {registered}"
        );
        assert!(registered.contains(".grok-hooks"));
    }

    #[test]
    fn launch_trusts_scratch_before_adding_it() {
        let temp = tempfile::tempdir().expect("temp");
        let work = temp.path().join("work");
        let scratch = temp.path().join("scratch");
        fs::create_dir_all(&work).expect("work");
        fs::create_dir_all(&scratch).expect("scratch");
        let grok = grok_at(temp.path());
        launch_args(
            &grok,
            &work,
            &agent_core::testing::never_launched(),
            None,
            Some(&scratch),
        );
        let trusted = fs::read_to_string(temp.path().join(".grok/trusted_folders.toml"))
            .expect("trusted folders");
        let scratch = scratch.canonicalize().expect("canon");
        assert!(
            trusted.contains(&scratch.to_string_lossy().into_owned()),
            "scratch was not trusted: {trusted}"
        );
    }

    #[test]
    fn resume_does_not_pass_add_dir() {
        let temp = tempfile::tempdir().expect("temp");
        let work = temp.path().join("work");
        let scratch = temp.path().join("scratch");
        fs::create_dir_all(&work).expect("work");
        fs::create_dir_all(&scratch).expect("scratch");
        let grok = grok_at(temp.path());
        let id = "11111111-1111-4111-8111-111111111111";
        write_session(&grok, id, &work.canonicalize().expect("canon"), 10, "kept");
        let conversation = agent_core::testing::last_in(
            Current {
                at: grok.transcript_ref(&SafeId::parse(id).expect("id")),
                talk: Talk::Spoken,
            },
            [],
        );
        let launched = launch_args(&grok, &work, &conversation, None, Some(&scratch));
        let args = launched.spec().arguments();
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--resume" && pair[1] == id)
        );
        assert!(
            !args.iter().any(|a| a == "--add-dir"),
            "resume cannot take --add-dir: {args:?}"
        );
    }

    #[test]
    fn launch_resumes_a_known_session_and_notes_a_missing_transcript() {
        let temp = tempfile::tempdir().expect("temp");
        let work = temp.path().join("work");
        fs::create_dir_all(&work).expect("work");
        let grok = grok_at(temp.path());
        let id = "11111111-1111-4111-8111-111111111111";
        write_session(&grok, id, &work.canonicalize().expect("canon"), 10, "kept");
        let conversation = agent_core::testing::last_in(
            Current {
                at: grok.transcript_ref(&SafeId::parse(id).expect("id")),
                talk: Talk::Spoken,
            },
            [],
        );
        let launched = launch_args(&grok, &work, &conversation, None, None);
        let args = launched.spec().arguments();
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--resume" && pair[1] == id)
        );
        assert_eq!(launched.opens().talk, Talk::Spoken);

        let missing = agent_core::testing::last_in(
            Current {
                at: grok.transcript_ref(
                    &SafeId::parse("22222222-2222-4222-8222-222222222222").expect("id"),
                ),
                talk: Talk::Spoken,
            },
            [],
        );
        let launched = launch_args(&grok, &work, &missing, None, None);
        assert!(
            launched
                .spec()
                .arguments()
                .iter()
                .any(|a| a == "--session-id")
        );
        assert!(
            launched
                .spec()
                .notes()
                .iter()
                .any(|note| note.contains("can't be resumed"))
        );
    }

    #[test]
    fn unrecorded_resumes_the_newest_unclaimed_session_in_the_workdir() {
        let temp = tempfile::tempdir().expect("temp");
        let work = temp.path().join("work");
        fs::create_dir_all(&work).expect("work");
        let work = work.canonicalize().expect("canon");
        let grok = grok_at(temp.path());
        let older = "11111111-1111-4111-8111-111111111111";
        let newer = "22222222-2222-4222-8222-222222222222";
        let claimed = "33333333-3333-4333-8333-333333333333";
        write_session(&grok, older, &work, 10, "older");
        write_session(&grok, newer, &work, 30, "newer");
        write_session(&grok, claimed, &work, 40, "claimed");
        let others = [grok.transcript_ref(&SafeId::parse(claimed).expect("id"))];
        let launched = launch_args(
            &grok,
            &work,
            &agent_core::testing::unrecorded(others),
            None,
            None,
        );
        let args = launched.spec().arguments();
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--resume" && pair[1] == newer)
        );
        assert!(!args.iter().any(|a| a == claimed || a == "--continue"));
    }

    #[test]
    fn a_one_off_question_is_answered_without_tools() {
        let grok = Grok::with_dirs(
            "/h/.grok".into(),
            "/bin/echo".into(),
            GrokSettings {
                auto: AutoApprove::On,
                ..GrokSettings::default()
            },
        );
        let question = "Name this".parse().expect("a prompt");
        let passed = grok.ask(&question).expect("runs").expect("an answer");
        assert_eq!(passed.trim_end(), "-p --deny * Name this");
    }

    #[test]
    fn event_maps_lifecycle_tools_asks_and_filters_unrelated_sessions() {
        let grok = Grok::with_dirs("/h/.grok".into(), "grok".into(), GrokSettings::default());
        let id = "11111111-1111-4111-8111-111111111111";
        let known = grok.transcript_ref(&SafeId::parse(id).expect("id"));
        let known = [&known];
        let event = |payload: &str| grok.event(payload, &known);

        let start =
            format!(r#"{{"hook_event_name":"SessionStart","session_id":"{id}","source":"new"}}"#);
        assert!(matches!(
            event(&start).expect("start").event,
            Event::Main(MainEvent::Ready)
        ));

        let prompt = format!(
            r#"{{"hook_event_name":"UserPromptSubmit","session_id":"{id}","prompt":"hello"}}"#
        );
        assert!(matches!(
            event(&prompt).expect("prompt").event,
            Event::Main(MainEvent::Prompted(Input::User(_)))
        ));

        let tool = format!(
            r#"{{"hook_event_name":"PreToolUse","session_id":"{id}","tool_name":"run_terminal_command","tool_use_id":"t1","tool_input":{{"command":"cargo test"}}}}"#
        );
        assert!(matches!(
            event(&tool).expect("tool").event,
            Event::Main(MainEvent::Common(Common::ToolStarted { ref tool, ref target, .. }))
            if tool == "run_terminal_command" && target.as_deref() == Some("cargo test")
        ));

        let ask = format!(
            r#"{{"hook_event_name":"PreToolUse","session_id":"{id}","tool_name":"ask_question","tool_use_id":"q1","tool_input":{{"questions":[{{"question":"Which DB?"}}]}}}}"#
        );
        assert!(matches!(
            event(&ask).expect("ask").event,
            Event::Main(MainEvent::Common(Common::Asked { ref question, .. }))
            if question == "Which DB?"
        ));

        let permission = format!(
            r#"{{"hook_event_name":"Notification","session_id":"{id}","notification_type":"permission_prompt","tool_name":"run_terminal_command","tool_input":{{"command":"rm tmp","paths":["a","b"]}}}}"#
        );
        assert!(matches!(
            event(&permission).expect("permission").event,
            Event::Main(MainEvent::Common(Common::Asked { ref question, .. }))
            if question.contains("(+")
        ));

        let stop = format!(
            r#"{{"hook_event_name":"Stop","session_id":"{id}","reason":"end_turn","last_assistant_message":"OK"}}"#
        );
        assert!(matches!(
            event(&stop).expect("stop").event,
            Event::Main(MainEvent::Finished { .. })
        ));
        let shutdown =
            format!(r#"{{"hook_event_name":"Stop","session_id":"{id}","reason":"shutdown"}}"#);
        assert!(event(&shutdown).is_none());
        let cancelled = format!(
            r#"{{"hook_event_name":"StopCancelled","session_id":"{id}","reason":"user_interrupt"}}"#
        );
        assert!(matches!(
            event(&cancelled).expect("cancel").event,
            Event::Main(MainEvent::Interrupted)
        ));
        let failed = format!(
            r#"{{"hook_event_name":"StopFailure","session_id":"{id}","error":"rate_limit"}}"#
        );
        assert!(matches!(
            event(&failed).expect("fail").event,
            Event::Main(MainEvent::Failed(ref msg)) if msg == "rate_limit"
        ));
        let ended = format!(r#"{{"hook_event_name":"SessionEnd","session_id":"{id}"}}"#);
        assert!(matches!(
            event(&ended).expect("end").event,
            Event::Main(MainEvent::Ended)
        ));

        let child = format!(
            r#"{{"hook_event_name":"SubagentStart","session_id":"{id}","agent_id":"child-1","agent_type":"explore"}}"#
        );
        assert!(matches!(
            event(&child).expect("child").event,
            Event::Subagent(_, SubagentEvent::Started { .. })
        ));
        let child_tool = format!(
            r#"{{"hook_event_name":"PreToolUse","session_id":"{id}","agent_id":"child-1","tool_name":"read_file","tool_use_id":"t2","tool_input":{{"target_file":"README"}}}}"#
        );
        assert!(matches!(
            event(&child_tool).expect("child tool").event,
            Event::Subagent(_, _)
        ));

        let other = r#"{"hook_event_name":"SessionStart","session_id":"99999999-9999-4999-8999-999999999999","source":"new"}"#;
        assert!(event(other).is_none());
    }

    #[test]
    fn live_hook_payloads_with_both_spellings_are_accepted() {
        let grok = Grok::with_dirs("/h/.grok".into(), "grok".into(), GrokSettings::default());
        let id = "162568c8-1fbb-4833-985f-0ff8b1b4c455";
        let known = grok.transcript_ref(&SafeId::parse(id).expect("id"));
        let known = [&known];
        let event = |payload: &str| grok.event(payload, &known);

        let prompt = r#"{"hookEventName":"user_prompt_submit","sessionId":"162568c8-1fbb-4833-985f-0ff8b1b4c455","cwd":"/private/tmp/agentqa.GxEH/worktrees/repo/gqa","workspaceRoot":"/private/tmp/agentqa.GxEH/worktrees/repo/gqa","timestamp":"2026-12-29T00:22:44.907269+00:00","transcriptPath":"/private/tmp/agentqa.GxEH/home/.grok/agent-host/projects/private-tmp-agentqa-GxEH-worktrees-repo-gqa/agent-transcripts/162568c8-1fbb-4833-985f-0ff8b1b4c455/162568c8-1fbb-4833-985f-0ff8b1b4c455.jsonl","promptId":"391ed1e2-170a-41aa-adab-ecb7e9eca441","permissionMode":"bypassPermissions","prompt":"Reply with exactly the word yes and do nothing else.","hook_event_name":"UserPromptSubmit","session_id":"162568c8-1fbb-4833-985f-0ff8b1b4c455","transcript_path":"/private/tmp/agentqa.GxEH/home/.grok/agent-host/projects/private-tmp-agentqa-GxEH-worktrees-repo-gqa/agent-transcripts/162568c8-1fbb-4833-985f-0ff8b1b4c455/162568c8-1fbb-4833-985f-0ff8b1b4c455.jsonl","permission_mode":"bypassPermissions"}"#;
        assert!(matches!(
            event(prompt).expect("live prompt").event,
            Event::Main(MainEvent::Prompted(Input::User(_)))
        ));

        let stop = r#"{"hookEventName":"stop","sessionId":"162568c8-1fbb-4833-985f-0ff8b1b4c455","cwd":"/private/tmp/agentqa.GxEH/worktrees/repo/gqa","workspaceRoot":"/private/tmp/agentqa.GxEH/worktrees/repo/gqa","timestamp":"2026-12-29T00:23:21.257416+00:00","transcriptPath":"/private/tmp/agentqa.GxEH/home/.grok/agent-host/projects/private-tmp-agentqa-GxEH-worktrees-repo-gqa/agent-transcripts/162568c8-1fbb-4833-985f-0ff8b1b4c455/162568c8-1fbb-4833-985f-0ff8b1b4c455.jsonl","promptId":"e29c5774-1d38-4fe4-90c7-d5b1f4b86726","permissionMode":"bypassPermissions","reason":"end_turn","stopHookActive":false,"lastAssistantMessage":"go","backgroundTasks":[],"sessionCrons":[],"hook_event_name":"Stop","session_id":"162568c8-1fbb-4833-985f-0ff8b1b4c455","transcript_path":"/private/tmp/agentqa.GxEH/home/.grok/agent-host/projects/private-tmp-agentqa-GxEH-worktrees-repo-gqa/agent-transcripts/162568c8-1fbb-4833-985f-0ff8b1b4c455/162568c8-1fbb-4833-985f-0ff8b1b4c455.jsonl","permission_mode":"bypassPermissions","stop_hook_active":false,"last_assistant_message":"go"}"#;
        assert!(matches!(
            event(stop).expect("live stop").event,
            Event::Main(MainEvent::Finished { .. })
        ));
    }

    #[test]
    fn live_ask_user_question_reports_the_prompt_and_drops_the_generic_dialog() {
        let grok = Grok::with_dirs("/h/.grok".into(), "grok".into(), GrokSettings::default());
        let id = "9dc7f208-5f70-45e5-89cf-70f4bbeef4ca";
        let known = grok.transcript_ref(&SafeId::parse(id).expect("id"));
        let known = [&known];
        let event = |payload: &str| grok.event(payload, &known);

        let ask = "{\"hookEventName\":\"pre_tool_use\",\"sessionId\":\"9dc7f208-5f70-45e5-89cf-70f4bbeef4ca\",\"toolName\":\"ask_user_question\",\"toolUseId\":\"call-267ba74b-5593-470a-a764-de9b6f44a9fb-3\\nfc_ec7a5724-299c-9b00-b406-13a84f141f55_0\",\"toolInput\":{\"questions\":[{\"id\":\"colour_preference\",\"prompt\":\"Which colour do you prefer?\",\"options\":[{\"id\":\"red\",\"label\":\"red\"},{\"id\":\"blue\",\"label\":\"blue\"}]}]},\"hook_event_name\":\"PreToolUse\",\"session_id\":\"9dc7f208-5f70-45e5-89cf-70f4bbeef4ca\",\"tool_name\":\"ask_user_question\",\"tool_input\":{\"questions\":[{\"id\":\"colour_preference\",\"prompt\":\"Which colour do you prefer?\",\"options\":[{\"id\":\"red\",\"label\":\"red\"},{\"id\":\"blue\",\"label\":\"blue\"}]}]},\"tool_use_id\":\"call-267ba74b-5593-470a-a764-de9b6f44a9fb-3\\nfc_ec7a5724-299c-9b00-b406-13a84f141f55_0\"}";
        assert!(matches!(
            event(ask).expect("live ask").event,
            Event::Main(MainEvent::Common(Common::Asked { ref question, .. }))
            if question == "Which colour do you prefer?"
        ));

        let dialog = r#"{"hookEventName":"notification","sessionId":"9dc7f208-5f70-45e5-89cf-70f4bbeef4ca","notificationType":"elicitation_dialog","message":"User question requested","hook_event_name":"Notification","session_id":"9dc7f208-5f70-45e5-89cf-70f4bbeef4ca","notification_type":"elicitation_dialog"}"#;
        assert!(event(dialog).is_none());
    }

    #[test]
    fn transcript_reads_jsonl_sqlite_title_and_command_output() {
        let temp = tempfile::tempdir().expect("temp");
        let grok = grok_at(temp.path());
        let id = "11111111-1111-4111-8111-111111111111";
        let work = temp.path().join("work");
        fs::create_dir_all(&work).expect("work");
        write_session(&grok, id, &work, 10, "Named");
        let sid = SafeId::parse(id).expect("id");
        create_db(
            &grok.session_db(&sid),
            r#"DELETE FROM cursorDiskKV;
               INSERT INTO cursorDiskKV VALUES ('a', '{"role":"user","content":"<timestamp>Monday, Dec 28, 2026, 11:41 PM (UTC)</timestamp>\n<user_query>\nhello\n</user_query>"}');
               INSERT INTO cursorDiskKV VALUES ('b', '{"role":"assistant","content":[{"type":"tool-call","toolCallId":"t1","toolName":"run_terminal_command","args":{"command":"ls"}}]}');
               INSERT INTO cursorDiskKV VALUES ('c', '{"role":"tool","content":[{"type":"tool-result","toolCallId":"t1","toolName":"run_terminal_command","result":"ok"}]}');
               INSERT INTO cursorDiskKV VALUES ('d', '{"role":"assistant","content":[{"type":"text","text":"done"}]}');"#,
        );
        let own = agent_core::testing::last_in(
            Current {
                at: grok.transcript_ref(&sid),
                talk: Talk::Spoken,
            },
            [],
        );
        let detail = grok
            .activity_detail(&work, &own)
            .expect("read")
            .expect("detail");
        assert_eq!(detail.log.prompt.as_deref(), Some("hello"));
        assert!(matches!(
            grok.command_output(&work, None, &own, &"t1".parse().expect("task"))
                .expect("output"),
            CommandOutput::Tail(_)
        ));

        let title = grok
            .title(&grok.transcript_ref(&sid), None)
            .expect("title")
            .expect("read");
        assert_eq!(
            title
                .newest
                .as_ref()
                .map(GivenTitle::title)
                .map(agent_core::names::Title::as_str),
            Some("Named")
        );
        let again = grok
            .title(&grok.transcript_ref(&sid), Some(&title.to))
            .expect("again")
            .expect("skip");
        assert!(again.newest.is_none());

        create_db(&grok.session_db(&sid), "DELETE FROM ItemTable;");
        assert!(
            grok.title(&grok.transcript_ref(&sid), None)
                .expect("missing")
                .is_none()
        );
    }

    #[test]
    fn jsonl_nested_message_content_is_read_when_sqlite_is_empty() {
        let temp = tempfile::tempdir().expect("temp");
        let grok = grok_at(temp.path());
        let id = "11111111-1111-4111-8111-111111111111";
        let sid = SafeId::parse(id).expect("id");
        let projects = grok
            .data_dir
            .join("agent-host/projects/slug/agent-transcripts")
            .join(id);
        fs::create_dir_all(&projects).expect("jsonl dir");
        fs::write(
            projects.join(format!("{id}.jsonl")),
            concat!(
                r#"{"role":"user","message":{"content":[{"type":"text","text":"<user_query>\nfrom jsonl\n</user_query>"}]}}"#,
                "\n",
                r#"{"role":"assistant","message":{"content":[{"type":"text","text":"OK"}]}}"#,
                "\n",
            ),
        )
        .expect("jsonl");
        let own = agent_core::testing::last_in(
            Current {
                at: grok.transcript_ref(&sid),
                talk: Talk::Spoken,
            },
            [],
        );
        let detail = grok
            .activity_detail(temp.path(), &own)
            .expect("read")
            .expect("detail");
        assert_eq!(detail.log.prompt.as_deref(), Some("from jsonl"));
    }

    #[test]
    fn acknowledged_rejects_a_title_change_before_the_pending_prompt() {
        let temp = tempfile::tempdir().expect("temp");
        let grok = grok_at(temp.path());
        let id = "11111111-1111-4111-8111-111111111111";
        let work = temp.path().join("work");
        fs::create_dir_all(&work).expect("work");
        write_session(&grok, id, &work, 10, "old");
        let sid = SafeId::parse(id).expect("id");
        create_db(
            &grok.session_db(&sid),
            r#"INSERT INTO cursorDiskKV VALUES ('a', '{"role":"user","content":"<timestamp>Monday, Dec 28, 2026, 10:00 AM (UTC)</timestamp>\n<user_query>\nearlier\n</user_query>"}');"#,
        );
        let own = agent_core::testing::last_in(
            Current {
                at: grok.transcript_ref(&sid),
                talk: Talk::Spoken,
            },
            [],
        );
        let pending = serde_json::from_value::<PendingPrompt>(json!({
            "prompt": "later",
            "since": SystemTime::UNIX_EPOCH + Duration::from_secs(1_798_501_000),
        }))
        .expect("pending");
        assert!(
            grok.acknowledged(&work, &own, &pending)
                .expect("ack")
                .is_none()
        );

        create_db(
            &grok.session_db(&sid),
            r#"INSERT INTO cursorDiskKV VALUES ('b', '{"role":"user","content":"<timestamp>Monday, Dec 28, 2026, 11:41 PM (UTC)</timestamp>\n<user_query>\nlater\n</user_query>"}');"#,
        );
        assert!(
            grok.acknowledged(&work, &own, &pending)
                .expect("seen")
                .is_some()
        );
    }

    fn read_lines(lines: &[&str]) -> (ActivityDetail, Log) {
        let temp = tempfile::tempdir().expect("temp");
        let grok = grok_at(temp.path());
        let id = "11111111-1111-4111-8111-111111111111";
        let sid = SafeId::parse(id).expect("id");
        let dir = grok
            .data_dir
            .join("agent-host/projects/slug/agent-transcripts")
            .join(id);
        fs::create_dir_all(&dir).expect("jsonl dir");
        fs::write(dir.join(format!("{id}.jsonl")), lines.join("\n")).expect("jsonl");
        let own = agent_core::testing::last_in(
            Current {
                at: grok.transcript_ref(&sid),
                talk: Talk::Spoken,
            },
            [],
        );
        let detail = grok
            .activity_detail(temp.path(), &own)
            .expect("reads")
            .expect("detail");
        let log = grok
            .subagent(temp.path(), &own, &AgentId::new(id))
            .expect("reads")
            .expect("log");
        (detail, log)
    }

    const PROMPT: &str = r#"{"role":"user","content":"<user_query>\ngo\n</user_query>"}"#;
    const CALL: &str = r#"{"role":"assistant","content":[{"type":"text","text":"looking"},{"type":"tool-call","toolCallId":"t1","toolName":"Shell","args":{"command":"ls"}}]}"#;
    const RESULT: &str = r#"{"role":"tool","content":[{"type":"tool-result","toolCallId":"t1","toolName":"Shell","result":"ok"}]}"#;
    const ANSWER: &str = r#"{"role":"assistant","content":"done"}"#;
    const CANCELLED: &str = r#"{"type":"cancelled"}"#;
    const FAILED: &str = r#"{"type":"error","error":"no credit"}"#;

    fn finished_with(report: &str) -> Outcome {
        Outcome::Finished {
            report: Some(report.into()),
        }
    }

    #[test]
    fn a_file_grok_edits_is_named_the_same_while_it_runs_and_in_its_transcript() {
        for tool in [
            "Write",
            "write",
            "write_file",
            "Edit",
            "StrReplace",
            "search_replace",
        ] {
            let record = format!(
                r#"{{"role":"assistant","content":[{{"type":"tool-call","toolCallId":"t1","toolName":"{tool}","args":{{"file_path":"src/main.rs"}}}}]}}"#
            );
            let (_, log) = read_lines(&[PROMPT, &record]);
            let touched = log.log.iter().find_map(|entry| match entry {
                LogEntry::Called(call) => call.touched(),
                _ => None,
            });
            assert_eq!(touched, Some("src/main.rs"), "{tool}");

            let hook = format!(
                r#"{{"hook_event_name":"PreToolUse","session_id":"s1","tool_name":"{tool}","tool_use_id":"t1","tool_input":{{"file_path":"src/main.rs"}}}}"#
            );
            let (_, live) = grok_event(&hook, &[]).expect("reported");
            let Event::Main(MainEvent::Common(Common::ToolStarted { target, .. })) = live.event
            else {
                panic!("{tool}: {live:?}");
            };
            assert_eq!(target.as_deref(), Some("src/main.rs"), "{tool}");
        }
    }

    fn stopped_by(reason: &str) -> Outcome {
        Outcome::Stopped {
            reason: reason.into(),
        }
    }

    #[test]
    fn a_turn_is_going_until_it_is_answered() {
        for lines in [
            &[PROMPT][..],
            &[PROMPT, CALL],
            &[PROMPT, CALL, RESULT],
            &[PROMPT, ANSWER, PROMPT],
        ] {
            let (detail, log) = read_lines(lines);
            assert_eq!(
                detail.progress,
                Progress::Running { asked: None },
                "{lines:?}"
            );
            assert_eq!(detail.log.outcome, Outcome::Running, "{lines:?}");
            assert_eq!(log.outcome, Outcome::Running, "{lines:?}");
        }
        let (detail, log) = read_lines(&[PROMPT, CALL, RESULT, ANSWER]);
        assert_eq!(detail.progress, Progress::Finished { took: None });
        assert_eq!(log.outcome, finished_with("done"));
    }

    #[test]
    fn a_turn_that_was_cut_short_does_not_stop_the_next() {
        for (cut, reason) in [(CANCELLED, "interrupted"), (FAILED, "no credit")] {
            let (detail, log) = read_lines(&[PROMPT, CALL, cut]);
            assert_eq!(detail.progress, Progress::Stopped);
            assert_eq!(log.outcome, stopped_by(reason));

            let (_, log) = read_lines(&[PROMPT, CALL, cut, PROMPT]);
            assert_eq!(log.outcome, Outcome::Running);

            let (_, log) = read_lines(&[PROMPT, CALL, cut, PROMPT, ANSWER]);
            assert_eq!(log.outcome, finished_with("done"));
        }
    }

    #[test]
    fn an_interrupt_is_the_reason_whatever_else_the_turn_ends_with() {
        for lines in [
            [PROMPT, CANCELLED, FAILED, ANSWER],
            [PROMPT, FAILED, CANCELLED, ANSWER],
        ] {
            assert_eq!(read_lines(&lines).1.outcome, stopped_by("interrupted"));
        }
    }

    #[test]
    fn each_prompt_has_a_mark_of_its_own_that_stays_as_the_turn_grows() {
        let mark = |lines: &[&str]| read_lines(lines).0.mark;
        let first = mark(&[PROMPT]);
        assert!(first.is_some());
        assert_eq!(mark(&[PROMPT, CALL, RESULT, ANSWER]), first);
        let second = mark(&[PROMPT, CALL, RESULT, ANSWER, PROMPT]);
        assert_ne!(second, first);
        assert_eq!(
            mark(&[PROMPT, CALL, RESULT, ANSWER, PROMPT, ANSWER]),
            second
        );
    }

    #[test]
    fn what_is_said_beside_a_call_without_an_id_is_no_answer() {
        let call = CALL.replace(r#""toolCallId":"t1","#, "");
        assert_eq!(
            read_lines(&[PROMPT, &call]).0.progress,
            Progress::Running { asked: None }
        );
        assert_eq!(
            read_lines(&[PROMPT, &call, ANSWER]).1.outcome,
            finished_with("done")
        );
    }

    #[test]
    fn the_first_question_still_open_is_the_one_asked() {
        let ask = |id: &str| {
            CALL.replace("t1", id)
                .replace(r#""Shell""#, r#""ask_user_question""#)
        };
        let asked = |lines: &[&str]| match read_lines(lines).0.progress {
            Progress::Running { asked } => asked.map(|asked| asked.call),
            other => panic!("not running: {other:?}"),
        };
        let (first, second) = (ask("t1"), ask("t2"));
        assert_eq!(
            asked(&[PROMPT, &first, &second]),
            Some(ToolId::new("t1".to_owned()))
        );
        assert_eq!(
            asked(&[PROMPT, &first, &second, RESULT]),
            Some(ToolId::new("t2".to_owned()))
        );
    }

    #[test]
    fn linked_files_of_grok_stay_links_and_keep_their_permissions() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let temp = tempfile::tempdir().expect("temp");
        let work = temp.path().join("work");
        let scratch = temp.path().join("scratch");
        let dotfiles = temp.path().join("dotfiles");
        for dir in [&work, &scratch, &dotfiles, &temp.path().join(".grok")] {
            fs::create_dir_all(dir).expect("dir");
        }
        let names = ["trusted_folders.toml", "hooks-paths"];
        for name in names {
            let file = dotfiles.join(name);
            fs::write(&file, "").expect("file");
            fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).expect("mode");
            symlink(
                Path::new("../dotfiles").join(name),
                temp.path().join(".grok").join(name),
            )
            .expect("link");
        }
        launch_args(
            &grok_at(temp.path()),
            &work,
            &agent_core::testing::never_launched(),
            None,
            Some(&scratch),
        );
        for name in names {
            assert!(temp.path().join(".grok").join(name).is_symlink(), "{name}");
            let file = dotfiles.join(name);
            let written = fs::read_to_string(&file).expect("file");
            assert!(written.contains("scratch"), "{name}: {written}");
            let mode = fs::metadata(&file).expect("file").permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "{name}");
        }
    }

    #[test]
    fn a_prompt_stamped_with_an_hour_no_clock_has_gives_no_time() {
        let started = |hour: &str| {
            let stamp = format!("<timestamp>Monday, Dec 28, 2026, {hour}:41 PM (UTC)</timestamp>");
            let prompt = PROMPT.replace("<user_query>", &format!("{stamp}<user_query>"));
            read_lines(&[&prompt]).0.log.started
        };
        assert!(started("11").is_some());
        for hour in ["13", "18446744073709551615"] {
            assert_eq!(started(hour), None, "{hour}");
        }
    }
}
