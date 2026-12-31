use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use agent_core::activity::{
    About, AgentId, CommandListing, Common, Current, Input, MainEvent, Reported, SubagentEvent,
    Talk, TaskId, ToolId, TranscriptRef,
};
use agent_core::conversation::OwnConversation;
use agent_core::names::{GivenTitle, Prompt};
use agent_core::ports::{
    ActivityDetail, CommandOutput, Harness, HarnessError, HarnessIcon, HarnessId, LaunchCtx,
    Launching, Log, Maker, PendingPrompt, ReadTo, Seen, TitleRead, UsersWords,
};
use agent_core::process::{LaunchSpec, output_within, quiet};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::output::{Refusal, tail_regular};
use crate::settings::{Word, expand_dirs};
use crate::shared::{
    SafeId, bracketed_paste, clip, db_read_to, failure, first_question, hook_command, lost_note,
    reported, sqlite_query_json, sqlite_query_text, write_atomic,
};
use crate::{LONG, SNIPPET};

mod transcript;

const ASK_TIMEOUT: Duration = Duration::from_secs(30);
const HOOK_DIR_NAME: &str = ".agy-hooks";
const DEFAULT_QUICK_MODEL: &str = "gemini-helium-low";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgyMode {
    AcceptEdits,
    Auto,
    Plan,
}

impl AgyMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::AcceptEdits => "accept-edits",
            Self::Auto => "auto",
            Self::Plan => "plan",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgyEffort {
    None,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl AgyEffort {
    fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Sandbox {
    #[default]
    Off,
    On,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgySettings {
    pub mode: Option<AgyMode>,
    pub model: Option<Word>,
    pub effort: Option<AgyEffort>,
    pub quick_model: Word,
    pub add_dirs: Vec<PathBuf>,
    pub sandbox: Sandbox,
}

impl Default for AgySettings {
    fn default() -> Self {
        Self {
            mode: None,
            model: None,
            effort: None,
            quick_model: Word::try_from(DEFAULT_QUICK_MODEL.to_owned()).expect("valid model"),
            add_dirs: Vec::new(),
            sandbox: Sandbox::Off,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AgySettingsError {
    #[error("harness.agy: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("harness.agy.add_dirs: {0:?} must be absolute, or start with ~/")]
    Dir(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAgy {
    mode: Option<AgyMode>,
    model: Option<Word>,
    effort: Option<AgyEffort>,
    quick_model: Option<Word>,
    #[serde(default)]
    add_dirs: Vec<String>,
    #[serde(default)]
    sandbox: bool,
}

impl AgySettings {
    pub fn parse(table: toml::Table, home: &Path) -> Result<Self, AgySettingsError> {
        let raw: RawAgy = table.try_into()?;
        let add_dirs = expand_dirs(raw.add_dirs, home).map_err(AgySettingsError::Dir)?;
        Ok(Self {
            mode: raw.mode,
            model: raw.model,
            effort: raw.effort,
            quick_model: raw
                .quick_model
                .unwrap_or_else(|| Self::default().quick_model),
            add_dirs,
            sandbox: if raw.sandbox {
                Sandbox::On
            } else {
                Sandbox::Off
            },
        })
    }
}

pub fn agy_id() -> HarnessId {
    "agy".parse().expect("valid id")
}

pub struct Agy {
    id: HarnessId,
    program: OsString,
    data_dir: PathBuf,
    settings: AgySettings,
}

impl Agy {
    pub fn new(home: &Path, settings: AgySettings) -> Self {
        let program =
            std::env::var_os(agent_core::command::variable("AGY")).unwrap_or_else(|| "agy".into());
        Self::with_program(home, program, settings)
    }

    fn with_program(home: &Path, program: OsString, settings: AgySettings) -> Self {
        Self {
            id: agy_id(),
            program,
            data_dir: home.join(".gemini/antigravity-cli"),
            settings,
        }
    }

    fn brain_dir(&self) -> PathBuf {
        self.data_dir.join("brain")
    }

    fn summaries_db(&self) -> PathBuf {
        self.data_dir.join("conversation_summaries.db")
    }

    fn transcript_path(&self, conversation_id: Uuid) -> PathBuf {
        self.brain_dir()
            .join(conversation_id.hyphenated().to_string())
            .join(".system_generated/logs/transcript_full.jsonl")
    }

    fn write_hooks_dir(scratch: &Path, report: &Path, session: &str) -> io::Result<PathBuf> {
        let hook_dir = scratch.join(HOOK_DIR_NAME);
        let agents_dir = hook_dir.join(".agents");
        std::fs::create_dir_all(&agents_dir)?;
        let content = hooks_json(report, session);
        write_atomic(&agents_dir.join("hooks.json"), content.as_bytes())?;
        Ok(hook_dir)
    }

    fn last_modified(own: &OwnConversation) -> Option<SystemTime> {
        let OwnConversation::Last { current, .. } = own else {
            return None;
        };
        std::fs::metadata(current.current.at.path())
            .and_then(|m| m.modified())
            .ok()
    }

    fn newest_unclaimed(&self, workdir: &Path, others: &BTreeSet<TranscriptRef>) -> Option<Uuid> {
        #[derive(Deserialize)]
        struct Row {
            conversation_id: String,
            workspace_uris: String,
        }
        let sql = "SELECT conversation_id, workspace_uris FROM conversation_summaries \
                   WHERE non_top_level = 0 ORDER BY last_modified_time DESC;";
        let rows = sqlite_query_json::<Row>(&self.summaries_db(), sql).ok()??;
        for row in rows {
            let Ok(uris) = serde_json::from_str::<Vec<String>>(&row.workspace_uris) else {
                continue;
            };
            let matches = uris.iter().any(|uri| {
                uri.strip_prefix("file://")
                    .map(percent_decode_path)
                    .is_some_and(|p| p.canonicalize().unwrap_or(p) == workdir)
            });
            if !matches {
                continue;
            }
            let Ok(uuid) = Uuid::try_parse(&row.conversation_id) else {
                continue;
            };
            let path = self.transcript_path(uuid);
            if !path.is_file() {
                continue;
            }
            let tr = TranscriptRef::new(path.to_string_lossy());
            if !others.contains(&tr) {
                return Some(uuid);
            }
        }
        None
    }
}

fn percent_decode_path(raw: &str) -> PathBuf {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    PathBuf::from(String::from_utf8_lossy(&out).into_owned())
}

fn hooks_json(report: &Path, session: &str) -> String {
    let handler = json!({
        "type": "command",
        "command": hook_command(report, session),
        "timeout": 10,
    });
    let grouped = json!([
        {
            "matcher": "*",
            "hooks": [handler],
        }
    ]);
    let hook_key = format!("{}-agy", agent_core::command::installed());
    let doc = json!({
        hook_key: {
            "SessionStart": [handler],
            "PreInvocation": [handler],
            "PreToolUse": grouped,
            "PostToolUse": grouped,
            "Stop": [handler],
        }
    });
    doc.to_string()
}

fn session_settings(trusted: &[PathBuf]) -> String {
    let paths: Vec<String> = trusted
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    json!({ "trustedWorkspaces": paths }).to_string()
}

fn conversation_id_of(path: &Path) -> Option<Uuid> {
    let mut components = path.components().rev();
    // .../<uuid>/.system_generated/logs/transcript[_full].jsonl
    let file = components.next()?.as_os_str().to_str()?;
    if file != "transcript_full.jsonl" && file != "transcript.jsonl" {
        return None;
    }
    if components.next()?.as_os_str() != "logs" {
        return None;
    }
    if components.next()?.as_os_str() != ".system_generated" {
        return None;
    }
    let id = components.next()?.as_os_str().to_str()?;
    Uuid::try_parse(id).ok()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawEvent {
    hook_event_name: String,
    conversation_id: Option<String>,
    root_conversation_id: Option<String>,
    transcript_path: Option<String>,
    last_user_input: Option<String>,
    invocation_num: Option<u64>,
    tool_call: Option<RawToolCall>,
    error: Option<String>,
    termination_reason: Option<String>,
}

#[derive(Deserialize)]
struct RawToolCall {
    id: Option<String>,
    name: Option<String>,
    args: Option<Map<String, Value>>,
}

fn tool_target(args: Option<&Map<String, Value>>) -> Option<String> {
    let args = args?;
    for key in transcript::FALLBACK_TARGET_KEYS {
        if let Some(value) = args.get(*key).and_then(Value::as_str)
            && !value.trim().is_empty()
        {
            return Some(clip(value, SNIPPET));
        }
    }
    None
}

fn agy_event(payload: &str) -> Option<Reported> {
    let event: RawEvent = serde_json::from_str(payload).ok()?;
    let transcript = event
        .transcript_path
        .as_deref()
        .filter(|p| !p.is_empty())
        .map(TranscriptRef::new);
    let subagent = match (&event.conversation_id, &event.root_conversation_id) {
        (Some(conv), Some(root)) if conv != root && !conv.is_empty() => {
            Some(AgentId::new(conv.clone()))
        }
        _ => None,
    };

    let reported = match event.hook_event_name.as_str() {
        "SessionStart" => match subagent {
            Some(id) => Reported::subagent(
                id,
                SubagentEvent::Started {
                    kind: "subagent".into(),
                },
            ),
            None => Reported::main(MainEvent::Started),
        },
        "PreInvocation" => {
            if subagent.is_some() || event.invocation_num != Some(0) {
                return None;
            }
            let input = event.last_user_input.as_deref()?;
            if input.trim().is_empty() {
                return None;
            }
            Reported::main(MainEvent::Prompted(Input::User(
                UsersWords::from(input).cut_to(LONG),
            )))
        }
        "PreToolUse" => {
            let call = event.tool_call?;
            let id = ToolId::new(call.id.filter(|id| !id.is_empty())?);
            let tool = call.name?;
            let common = if tool == "ask_question" {
                Common::Asked {
                    question: first_question(call.args.as_ref())
                        .unwrap_or_else(|| "has a question".into()),
                    about: About::Tool(id),
                }
            } else {
                Common::ToolStarted {
                    id,
                    target: tool_target(call.args.as_ref()),
                    tool,
                }
            };
            reported(subagent, common)
        }
        "PostToolUse" => {
            let call = event.tool_call?;
            let id = ToolId::new(call.id?);
            reported(subagent, Common::ToolFinished { id })
        }
        "Stop" => {
            if let Some(agent) = subagent {
                Reported::subagent(agent, SubagentEvent::Stopped)
            } else {
                let reason = event.termination_reason.as_deref().unwrap_or("");
                let error = event.error.as_deref().unwrap_or("").trim();
                let main = match reason {
                    "USER_CANCELED" => MainEvent::Interrupted,
                    "ERROR" => MainEvent::Failed(failure(error)),
                    _ if !error.is_empty() => MainEvent::Failed(failure(error)),
                    _ => MainEvent::Finished {
                        summary: event
                            .transcript_path
                            .as_deref()
                            .map(Path::new)
                            .and_then(transcript::last_assistant_message),
                        running: Vec::new(),
                        commands: CommandListing::Unknown,
                    },
                };
                Reported::main(main)
            }
        }
        _ => return None,
    };

    Some(reported.at_transcript(transcript))
}

impl Harness for Agy {
    fn id(&self) -> &HarnessId {
        &self.id
    }

    fn label(&self) -> &'static str {
        "Antigravity"
    }

    fn tag(&self) -> agent_core::ports::HarnessTag {
        agent_core::ports::HarnessTag::new(*b"agy")
    }

    fn icon(&self) -> Option<HarnessIcon> {
        const ACTIVE: &[u8] = include_bytes!("../icons/agy.png");
        const DIM: &[u8] = include_bytes!("../icons/agy_dim.png");
        Some(HarnessIcon {
            dark_active: ACTIVE,
            dark_dim: DIM,
            light_active: ACTIVE,
            light_dim: DIM,
        })
    }

    fn maker(&self, inside: &Path) -> Maker {
        if inside.starts_with(HOOK_DIR_NAME) {
            Maker::Harness
        } else {
            Maker::Agent
        }
    }

    fn program(&self) -> &OsStr {
        &self.program
    }

    fn launch(&self, ctx: &LaunchCtx<'_>) -> Result<Launching, HarnessError> {
        let workdir = ctx.workdir.canonicalize().map_err(|source| HarnessError {
            context: format!("resolving {}", ctx.workdir.display()),
            source,
        })?;
        let mut trusted = vec![workdir.clone()];
        let mut add_dirs = self.settings.add_dirs.clone();
        if let Some(scratch) = ctx.scratch {
            let scratch = scratch
                .canonicalize()
                .unwrap_or_else(|_| scratch.to_path_buf());
            trusted.push(scratch.clone());
            add_dirs.push(scratch.clone());
            let hook_dir = Self::write_hooks_dir(&scratch, ctx.report, ctx.session.as_str())
                .map_err(|source| HarnessError {
                    context: format!("writing agy hooks under {}", scratch.display()),
                    source,
                })?;
            trusted.push(hook_dir.clone());
            add_dirs.push(hook_dir);
        }

        let mut spec = LaunchSpec::new(self.program.as_os_str()).cwd(&workdir);
        for dir in &add_dirs {
            spec = spec.args(["--add-dir", &dir.to_string_lossy()]);
        }
        spec = spec.args(["--settings", &session_settings(&trusted)]);
        if let Some(mode) = self.settings.mode {
            spec = spec.args(["--mode", mode.as_str()]);
        }
        if let Some(model) = ctx
            .model
            .map(agent_core::names::ModelName::as_str)
            .or_else(|| self.settings.model.as_ref().map(Word::as_str))
        {
            spec = spec.args(["--model", model]);
        }
        if let Some(effort) = self.settings.effort {
            spec = spec.args(["--effort", effort.as_str()]);
        }
        if self.settings.sandbox == Sandbox::On {
            spec = spec.arg("--sandbox");
        }

        let opens = match ctx.conversation {
            OwnConversation::Last { current, .. } => {
                let path = current.current.at.path();
                if let Some(id) = conversation_id_of(path)
                    && path.is_file()
                {
                    spec = spec.args(["--conversation", &id.hyphenated().to_string()]);
                    Current {
                        at: TranscriptRef::new(self.transcript_path(id).to_string_lossy()),
                        talk: Talk::Spoken,
                    }
                } else {
                    if current.current.talk == Talk::Spoken {
                        spec = spec.noting(lost_note(ctx.session, &current.current.at));
                    }
                    let placeholder = Uuid::new_v4();
                    Current {
                        at: TranscriptRef::new(self.transcript_path(placeholder).to_string_lossy()),
                        talk: Talk::Unspoken,
                    }
                }
            }
            OwnConversation::Unrecorded { others, .. } => {
                if let Some(id) = self.newest_unclaimed(&workdir, others) {
                    spec = spec.args(["--conversation", &id.hyphenated().to_string()]);
                    Current {
                        at: TranscriptRef::new(self.transcript_path(id).to_string_lossy()),
                        talk: Talk::Spoken,
                    }
                } else {
                    let placeholder = Uuid::new_v4();
                    Current {
                        at: TranscriptRef::new(self.transcript_path(placeholder).to_string_lossy()),
                        talk: Talk::Unspoken,
                    }
                }
            }
            OwnConversation::NotYet { .. } => {
                let placeholder = Uuid::new_v4();
                Current {
                    at: TranscriptRef::new(self.transcript_path(placeholder).to_string_lossy()),
                    talk: Talk::Unspoken,
                }
            }
        };

        if let Some(prompt) = ctx.bootstrap {
            spec = spec.args(["-i", prompt.as_str()]);
        }

        let launching = Launching::new(spec, opens);
        Ok(if ctx.bootstrap.is_none() {
            launching.silent()
        } else {
            launching
        })
    }

    fn event(&self, payload: &str, _known: &[&TranscriptRef]) -> Option<Reported> {
        agy_event(payload)
    }

    fn acknowledged(
        &self,
        _workdir: &Path,
        own: &OwnConversation,
        pending: &PendingPrompt,
    ) -> Result<Option<Seen>, HarnessError> {
        Ok(Self::last_modified(own)
            .filter(|at| *at >= pending.since)
            .map(Seen::at))
    }

    fn ask(&self, question: &Prompt) -> Result<Option<String>, HarnessError> {
        let mut cmd = quiet(&self.program);
        cmd.args([
            "-p",
            "--model",
            self.settings.quick_model.as_str(),
            "--disable-slash-commands",
            "--print-timeout",
            "30s",
        ])
        .arg(question.as_str());
        let out = output_within(&mut cmd, ASK_TIMEOUT).map_err(|e| HarnessError {
            context: "asking agy".into(),
            source: io::Error::other(e),
        })?;
        Ok(out
            .status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned()))
    }

    fn subagent(
        &self,
        _workdir: &Path,
        _own: &OwnConversation,
        id: &AgentId,
    ) -> Result<Option<Log>, HarnessError> {
        let Ok(uuid) = Uuid::try_parse(id.as_str()) else {
            return Ok(None);
        };
        let path = self.transcript_path(uuid);
        if !path.is_file() {
            return Ok(None);
        }
        transcript::read_subagent(&path).map_err(|source| HarnessError {
            context: format!("reading agy subagent {}", id.as_str()),
            source,
        })
    }

    fn activity_detail(
        &self,
        _workdir: &Path,
        own: &OwnConversation,
    ) -> Result<Option<ActivityDetail>, HarnessError> {
        let OwnConversation::Last { current, .. } = own else {
            return Ok(None);
        };
        let path = current.current.at.path();
        if !path.is_file() {
            return Ok(None);
        }
        transcript::read_activity(path).map_err(|source| HarnessError {
            context: format!("reading agy transcript {}", path.display()),
            source,
        })
    }

    fn conversation(
        &self,
        _workdir: &Path,
        own: &OwnConversation,
    ) -> Result<Option<agent_core::ports::ConversationHistory>, HarnessError> {
        let OwnConversation::Last { current, .. } = own else {
            return Ok(None);
        };
        let path = current.current.at.path();
        if !path.is_file() {
            return Ok(None);
        }
        transcript::read_conversation(path).map_err(|source| HarnessError {
            context: format!("reading agy conversation {}", path.display()),
            source,
        })
    }

    fn command_output(
        &self,
        _workdir: &Path,
        _scratch: Option<&Path>,
        own: &OwnConversation,
        task: &TaskId,
    ) -> Result<CommandOutput, HarnessError> {
        let OwnConversation::Last { current, .. } = own else {
            return Ok(CommandOutput::Unlocated);
        };
        let Some(id) = conversation_id_of(current.current.at.path()) else {
            return Ok(CommandOutput::Unlocated);
        };
        let Some(name) = SafeId::parse(task.as_str()) else {
            return Ok(CommandOutput::Unlocated);
        };
        let log_path = self
            .brain_dir()
            .join(id.hyphenated().to_string())
            .join(".system_generated/tasks")
            .join(format!("{}.log", name.as_str()));
        match tail_regular(&log_path) {
            Ok(output) => Ok(output),
            Err(Refusal::Gone) => Ok(CommandOutput::Gone),
            Err(Refusal::NotRegular | Refusal::Outside | Refusal::Misnamed | Refusal::NotOurs) => {
                Ok(CommandOutput::Unlocated)
            }
            Err(Refusal::Unreadable(kind)) => Err(HarnessError {
                context: format!("reading agy task log {}", log_path.display()),
                source: io::Error::from(kind),
            }),
        }
    }

    fn title(
        &self,
        at: &TranscriptRef,
        from: Option<&ReadTo>,
    ) -> Result<Option<TitleRead>, HarnessError> {
        let db = self.summaries_db();
        let Some(to) = db_read_to(&db) else {
            return Ok(None);
        };
        if from == Some(&to) {
            return Ok(Some(TitleRead { newest: None, to }));
        }
        let Some(id) = conversation_id_of(at.path()) else {
            return Ok(None);
        };
        let sql = format!(
            "SELECT title FROM conversation_summaries WHERE conversation_id = '{}' LIMIT 1;",
            id.hyphenated()
        );
        let Some(text) = sqlite_query_text(&db, &sql).map_err(|source| HarnessError {
            context: "reading agy conversation title".into(),
            source,
        })?
        else {
            return Ok(None);
        };
        let newest: Option<GivenTitle> = text.trim().parse().ok();
        Ok(Some(TitleRead { newest, to }))
    }

    fn submit(&self, prompt: &Prompt) -> Vec<u8> {
        bracketed_paste(prompt)
    }

    fn paste_image(&self) -> Option<Vec<u8>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::create_db;
    use agent_core::activity::Event;
    use agent_core::names::SessionName;

    fn parse_settings(text: &str) -> Result<AgySettings, AgySettingsError> {
        AgySettings::parse(text.parse().expect("toml"), Path::new("/h"))
    }

    #[test]
    fn settings_parse_defaults_and_options_and_reject_invalid_values() {
        let empty = parse_settings("").expect("parses");
        assert_eq!(empty, AgySettings::default());
        let full = parse_settings(
            "mode = 'auto'\nmodel = 'gemini-helium-high'\neffort = 'high'\nquick_model = 'gemini-helium-low'\nadd_dirs = ['~/notes', '/tmp']\nsandbox = true",
        )
        .expect("parses");
        assert_eq!(full.mode, Some(AgyMode::Auto));
        assert_eq!(full.effort, Some(AgyEffort::High));
        assert_eq!(full.sandbox, Sandbox::On);
        assert_eq!(
            full.add_dirs,
            [PathBuf::from("/h/notes"), PathBuf::from("/tmp")]
        );
        for bad in [
            "mode = 'yolo'",
            "effort = 'turbo'",
            "add_dirs = ['relative']",
            "model = '--resume'",
            "unknown = 1",
        ] {
            assert!(parse_settings(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn launch_writes_hooks_in_scratch_trusts_paths_and_resumes_existing_transcript() {
        let temp = tempfile::tempdir().expect("temp dir");
        let work = temp.path().join("work");
        let scratch = temp.path().join("scratch");
        std::fs::create_dir_all(&work).expect("work");
        std::fs::create_dir_all(&scratch).expect("scratch");
        let agy = Agy::with_program(
            temp.path(),
            "agy".into(),
            AgySettings {
                mode: Some(AgyMode::Auto),
                effort: Some(AgyEffort::High),
                sandbox: Sandbox::On,
                ..AgySettings::default()
            },
        );
        let session: SessionName = "fix-login".parse().expect("session");
        let id = Uuid::new_v4();
        let transcript = agy.transcript_path(id);
        std::fs::create_dir_all(transcript.parent().expect("parent")).expect("logs dir");
        std::fs::write(&transcript, "{}\n").expect("transcript");

        let conversation = agent_core::testing::last_in(
            Current {
                at: TranscriptRef::new(transcript.to_string_lossy()),
                talk: Talk::Spoken,
            },
            [],
        );
        let prompt: Prompt = "fix it".parse().expect("prompt");
        let launched = agy
            .launch(&LaunchCtx {
                session: &session,
                workdir: &work,
                conversation: &conversation,
                bootstrap: Some(&prompt),
                report: Path::new("/usr/local/bin/agent"),
                scratch: Some(&scratch),
                model: None,
            })
            .expect("launch");

        let hook_file = scratch.join(".agy-hooks/.agents/hooks.json");
        assert!(hook_file.is_file());
        let hooks: Value =
            serde_json::from_str(&std::fs::read_to_string(hook_file).expect("read")).expect("json");
        assert!(
            hooks
                .to_string()
                .contains("/usr/local/bin/agent event fix-login")
        );
        assert!(hooks.to_string().contains("printf '{}'"));

        let args = launched.spec().arguments();
        assert!(args.iter().any(|a| a == "--mode"));
        assert!(args.iter().any(|a| a == "auto"));
        assert!(args.iter().any(|a| a == "--effort"));
        assert!(args.iter().any(|a| a == "high"));
        assert!(args.iter().any(|a| a == "--sandbox"));
        assert!(args.iter().any(|a| a == "--conversation"));
        assert!(
            args.iter()
                .any(|a| a == id.hyphenated().to_string().as_str())
        );
        assert!(args.iter().any(|a| a == "-i"));
        assert!(args.iter().any(|a| a == "fix it"));
        let settings_idx = args
            .iter()
            .position(|a| a == "--settings")
            .expect("settings");
        let settings_json: Value =
            serde_json::from_str(&args[settings_idx + 1].to_string_lossy()).expect("json");
        let trusted = settings_json["trustedWorkspaces"]
            .as_array()
            .expect("array");
        assert!(trusted.len() >= 3);
        assert_eq!(
            agy.maker(Path::new(".agy-hooks/.agents/hooks.json")),
            Maker::Harness
        );
        assert_eq!(agy.maker(Path::new("notes.txt")), Maker::Agent);
    }

    #[test]
    fn event_parser_handles_main_subagent_tool_cancel_and_error_payloads() {
        let start = r#"{"hookEventName":"SessionStart","conversationId":"c1","rootConversationId":"c1","transcriptPath":"/t/transcript_full.jsonl"}"#;
        let parsed = agy_event(start).expect("start");
        assert!(matches!(parsed.event, Event::Main(MainEvent::Started)));
        assert_eq!(
            parsed.conversation.expect("conv").at.as_str(),
            "/t/transcript_full.jsonl"
        );

        let prompt = r#"{"hookEventName":"PreInvocation","conversationId":"c1","rootConversationId":"c1","invocationNum":0,"lastUserInput":"hello world"}"#;
        assert!(matches!(
            agy_event(prompt).expect("prompt").event,
            Event::Main(MainEvent::Prompted(Input::User(_)))
        ));

        let mid_turn = r#"{"hookEventName":"PreInvocation","conversationId":"c1","rootConversationId":"c1","invocationNum":1,"lastUserInput":"hello world"}"#;
        assert!(agy_event(mid_turn).is_none());

        let pre_tool = r#"{"hookEventName":"PreToolUse","conversationId":"c1","rootConversationId":"c1","toolCall":{"id":"t1","name":"run_command","args":{"CommandLine":"cargo test"}}}"#;
        let parsed = agy_event(pre_tool).expect("pre_tool");
        assert!(matches!(
            parsed.event,
            Event::Main(MainEvent::Common(Common::ToolStarted { ref target, .. }))
            if target.as_deref() == Some("cargo test")
        ));

        let sub_tool = r#"{"hookEventName":"PreToolUse","conversationId":"sub1","rootConversationId":"c1","toolCall":{"id":"t2","name":"read_file","args":{"Path":"/a.rs"}}}"#;
        assert!(matches!(
            agy_event(sub_tool).expect("sub_tool").event,
            Event::Subagent(_, _)
        ));

        let cancel = r#"{"hookEventName":"Stop","conversationId":"c1","rootConversationId":"c1","terminationReason":"USER_CANCELED"}"#;
        assert!(matches!(
            agy_event(cancel).expect("cancel").event,
            Event::Main(MainEvent::Interrupted)
        ));

        let failed = r#"{"hookEventName":"Stop","conversationId":"c1","rootConversationId":"c1","terminationReason":"ERROR","error":"boom"}"#;
        assert!(matches!(
            agy_event(failed).expect("failed").event,
            Event::Main(MainEvent::Failed(ref msg)) if msg == "boom"
        ));

        let done = r#"{"hookEventName":"Stop","conversationId":"c1","rootConversationId":"c1","terminationReason":"NO_TOOL_CALL"}"#;
        assert!(matches!(
            agy_event(done).expect("done").event,
            Event::Main(MainEvent::Finished { .. })
        ));

        let ask = r#"{"hookEventName":"PreToolUse","conversationId":"c1","rootConversationId":"c1","toolCall":{"id":"q1","name":"ask_question","args":{"questions":[{"question":"Which layout?"}]}}}"#;
        assert!(matches!(
            agy_event(ask).expect("ask").event,
            Event::Main(MainEvent::Common(Common::Asked { ref question, .. }))
            if question == "Which layout?"
        ));
    }

    #[test]
    fn stop_reads_last_assistant_message_from_transcript_and_activity_pairs_tools() {
        let temp = tempfile::tempdir().expect("temp dir");
        let agy = Agy::with_program(temp.path(), "agy".into(), AgySettings::default());
        let id = Uuid::new_v4();
        let transcript = agy.transcript_path(id);
        std::fs::create_dir_all(transcript.parent().expect("parent")).expect("logs dir");
        let lines = [
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-12-28T19:44:06Z","content":"<USER_REQUEST>\nFix bug\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nmeta\n</ADDITIONAL_METADATA>"}"#,
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-28T19:44:06Z","model":"gemini-helium-high","tool_calls":[{"name":"read_file","args":{"Path":"/a.rs"}},{"name":"edit_file","args":{"Path":"/b.rs"}}]}"#,
            r#"{"step_index":2,"source":"MODEL","type":"GENERIC","status":"DONE","created_at":"2026-12-28T19:44:07Z","content":"line1\nline2"}"#,
            r#"{"step_index":3,"source":"MODEL","type":"GENERIC","status":"ERROR","error":"bad range","created_at":"2026-12-28T19:44:08Z","content":"failed"}"#,
            r#"{"step_index":4,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-28T19:44:09Z","model":"gemini-helium-high","content":"All fixed."}"#,
        ];
        std::fs::write(&transcript, lines.join("\n") + "\n").expect("writes");

        let stop = serde_json::json!({
            "hookEventName": "Stop",
            "conversationId": id.hyphenated().to_string(),
            "rootConversationId": id.hyphenated().to_string(),
            "terminationReason": "NO_TOOL_CALL",
            "transcriptPath": transcript.to_string_lossy(),
        })
        .to_string();
        assert!(matches!(
            agy_event(&stop).expect("stop").event,
            Event::Main(MainEvent::Finished { summary: Some(ref s), .. }) if s == "All fixed."
        ));

        let own = agent_core::testing::last_in(
            Current {
                at: TranscriptRef::new(transcript.to_string_lossy()),
                talk: Talk::Spoken,
            },
            [],
        );
        let detail = agy
            .activity_detail(temp.path(), &own)
            .expect("reads")
            .expect("some");
        assert_eq!(detail.log.prompt.as_deref(), Some("Fix bug"));
        assert_eq!(detail.log.model.as_deref(), Some("gemini-helium-high"));
        assert!(matches!(
            detail.progress,
            agent_core::ports::Progress::Finished { .. }
        ));
        assert_eq!(detail.log.log.len(), 3);
        assert!(matches!(
            &detail.log.log[0],
            agent_core::ports::LogEntry::Called(call)
                if matches!(call.kind, agent_core::ports::CallKind::Explore)
                && matches!(call.state, agent_core::ports::CallState::Done { .. })
        ));
        assert!(matches!(
            &detail.log.log[1],
            agent_core::ports::LogEntry::Called(call)
                if matches!(call.kind, agent_core::ports::CallKind::Edit)
                && matches!(call.state, agent_core::ports::CallState::Failed { .. })
        ));

        let sub_log = agy
            .subagent(
                temp.path(),
                &own,
                &AgentId::new(id.hyphenated().to_string()),
            )
            .expect("reads")
            .expect("some");
        assert_eq!(sub_log.prompt.as_deref(), Some("Fix bug"));
    }

    #[test]
    fn command_output_tails_task_logs_and_refuses_symlinks_and_traversal() {
        let temp = tempfile::tempdir().expect("temp dir");
        let agy = Agy::with_program(temp.path(), "agy".into(), AgySettings::default());
        let id = Uuid::new_v4();
        let transcript = agy.transcript_path(id);
        let tasks_dir = agy
            .brain_dir()
            .join(id.hyphenated().to_string())
            .join(".system_generated/tasks");
        std::fs::create_dir_all(&tasks_dir).expect("tasks dir");
        std::fs::write(tasks_dir.join("task-42.log"), "ok line 1\nok line 2\n").expect("log");
        let secret = temp.path().join("secret.log");
        std::fs::write(&secret, "nope").expect("secret");
        std::os::unix::fs::symlink(&secret, tasks_dir.join("task-link.log")).expect("symlink");

        let own = agent_core::testing::last_in(
            Current {
                at: TranscriptRef::new(transcript.to_string_lossy()),
                talk: Talk::Spoken,
            },
            [],
        );
        let out = agy
            .command_output(
                temp.path(),
                None,
                &own,
                &TaskId::try_from("task-42".to_owned()).expect("id"),
            )
            .expect("reads");
        assert!(matches!(
            out,
            CommandOutput::Tail(ref tail) if tail.text().contains("ok line 2")
        ));
        assert_eq!(
            agy.command_output(
                temp.path(),
                None,
                &own,
                &TaskId::try_from("../secret".to_owned()).expect("id"),
            )
            .expect("refuses"),
            CommandOutput::Unlocated
        );
        assert_eq!(
            agy.command_output(
                temp.path(),
                None,
                &own,
                &TaskId::try_from("task-link".to_owned()).expect("id"),
            )
            .expect("refuses"),
            CommandOutput::Unlocated
        );
    }

    #[test]
    fn title_reads_from_conversation_summaries_db() {
        let temp = tempfile::tempdir().expect("temp dir");
        let agy = Agy::with_program(temp.path(), "agy".into(), AgySettings::default());
        let id = Uuid::new_v4();
        let db = agy.summaries_db();
        create_db(
            &db,
            &format!(
                "CREATE TABLE conversation_summaries (conversation_id text PRIMARY KEY, title text NOT NULL DEFAULT ''); \
                 INSERT INTO conversation_summaries (conversation_id, title) VALUES ('{}', 'Fix auth redirect');",
                id.hyphenated()
            ),
        );
        let transcript = agy.transcript_path(id);
        let at = TranscriptRef::new(transcript.to_string_lossy());
        let read = agy.title(&at, None).expect("reads").expect("some");
        assert_eq!(
            read.newest.as_ref().map(|t| t.title().as_str()),
            Some("Fix auth redirect")
        );
        let cached = agy
            .title(&at, Some(&read.to))
            .expect("cached")
            .expect("some");
        assert_eq!(cached.newest, None);
        assert_eq!(cached.to, read.to);
    }

    #[test]
    fn pre_tool_use_without_id_is_ignored() {
        let payload = json!({
            "hook_event_name": "PreToolUse",
            "tool_call": { "name": "run_command", "args": { "CommandLine": "ls" } }
        })
        .to_string();
        assert!(agy_event(&payload).is_none());
    }

    #[test]
    fn running_generic_result_does_not_shift_subsequent_tool_results() {
        let temp = tempfile::tempdir().expect("temp dir");
        let path = temp.path().join("transcript_full.jsonl");
        let lines = [
            json!({
                "type": "USER_INPUT",
                "step_index": 1,
                "created_at": "2026-12-28T10:00:00Z",
                "content": "<USER_REQUEST>run two tools</USER_REQUEST>"
            }),
            json!({
                "type": "PLANNER_RESPONSE",
                "step_index": 2,
                "created_at": "2026-12-28T10:00:01Z",
                "tool_calls": [
                    { "name": "run_command", "args": { "CommandLine": "first" } },
                    { "name": "run_command", "args": { "CommandLine": "second" } }
                ]
            }),
            json!({
                "type": "GENERIC",
                "created_at": "2026-12-28T10:00:02Z",
                "status": "RUNNING",
                "content": "still running"
            }),
            json!({
                "type": "GENERIC",
                "created_at": "2026-12-28T10:00:03Z",
                "status": "DONE",
                "content": "first output"
            }),
            json!({
                "type": "GENERIC",
                "created_at": "2026-12-28T10:00:04Z",
                "status": "DONE",
                "content": "second output"
            }),
        ];
        let body = lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&path, body).expect("writes");
        let detail = transcript::read_activity(&path)
            .expect("reads")
            .expect("some");
        let calls: Vec<&agent_core::ports::Call> = detail
            .log
            .log
            .iter()
            .filter_map(|entry| match entry {
                agent_core::ports::LogEntry::Called(call) => Some(call.as_ref()),
                _ => None,
            })
            .collect();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].output, "first output");
        assert!(matches!(
            calls[0].state,
            agent_core::ports::CallState::Done { .. }
        ));
        assert_eq!(calls[1].output, "second output");
        assert!(matches!(
            calls[1].state,
            agent_core::ports::CallState::Done { .. }
        ));
    }

    #[test]
    fn unrecorded_launch_resumes_newest_unclaimed_conversation_for_workdir() {
        let temp = tempfile::tempdir().expect("temp dir");
        let work = temp.path().join("repo");
        std::fs::create_dir_all(&work).expect("work");
        let work_canon = work.canonicalize().expect("canon");
        let agy = Agy::with_program(temp.path(), "agy".into(), AgySettings::default());

        let older = Uuid::new_v4();
        let newer = Uuid::new_v4();
        for id in [older, newer] {
            let p = agy.transcript_path(id);
            std::fs::create_dir_all(p.parent().expect("parent")).expect("dir");
            std::fs::write(&p, "{}\n").expect("writes");
        }
        let db = agy.summaries_db();
        let uris =
            serde_json::to_string(&vec![format!("file://{}", work_canon.display())]).expect("json");
        create_db(
            &db,
            &format!(
                "CREATE TABLE conversation_summaries (conversation_id text PRIMARY KEY, workspace_uris text NOT NULL, non_top_level numeric NOT NULL DEFAULT 0, last_modified_time datetime NOT NULL); \
                 INSERT INTO conversation_summaries VALUES ('{}', '{}', 0, '2026-12-28 10:00:00+00:00'); \
                 INSERT INTO conversation_summaries VALUES ('{}', '{}', 0, '2026-12-28 11:00:00+00:00');",
                older.hyphenated(),
                uris.replace('\'', "''"),
                newer.hyphenated(),
                uris.replace('\'', "''"),
            ),
        );

        // With `newer` claimed by another agent, resumes `older`.
        let mut others = BTreeSet::new();
        others.insert(TranscriptRef::new(
            agy.transcript_path(newer).to_string_lossy(),
        ));
        assert_eq!(agy.newest_unclaimed(&work_canon, &others), Some(older));
        // With nothing claimed, resumes `newer`.
        assert_eq!(
            agy.newest_unclaimed(&work_canon, &BTreeSet::new()),
            Some(newer)
        );
    }

    #[test]
    fn idle_launch_is_silent_and_bootstrapped_launch_reports() {
        let temp = tempfile::tempdir().expect("temp dir");
        let work = temp.path().join("repo");
        std::fs::create_dir_all(&work).expect("work");
        let agy = Agy::with_program(temp.path(), "agy".into(), AgySettings::default());
        let session: SessionName = "api".parse().expect("session");
        let idle = agy
            .launch(&LaunchCtx {
                session: &session,
                workdir: &work,
                conversation: &agent_core::testing::never_launched(),
                bootstrap: None,
                report: Path::new("/bin/agent"),
                scratch: None,
                model: None,
            })
            .expect("idle launch");
        assert_eq!(idle.startup(), agent_core::ports::Startup::Silent);
        let prompt: Prompt = "hi".parse().expect("prompt");
        let prompted = agy
            .launch(&LaunchCtx {
                session: &session,
                workdir: &work,
                conversation: &agent_core::testing::never_launched(),
                bootstrap: Some(&prompt),
                report: Path::new("/bin/agent"),
                scratch: None,
                model: None,
            })
            .expect("prompted launch");
        assert_eq!(prompted.startup(), agent_core::ports::Startup::Reports);
    }

    #[test]
    fn a_second_prompt_with_no_answer_yet_is_still_going() {
        let temp = tempfile::tempdir().expect("temp dir");
        let path = temp.path().join("transcript_full.jsonl");
        let prompt = r#"{"type":"USER_INPUT","content":"go"}"#;
        let answer = r#"{"type":"PLANNER_RESPONSE","content":"done"}"#;
        let outcome = |lines: &[&str]| {
            std::fs::write(&path, lines.join("\n")).expect("writes");
            transcript::read_subagent(&path)
                .expect("reads")
                .expect("some")
                .outcome
        };
        let finished = agent_core::ports::Outcome::Finished {
            report: Some("done".into()),
        };
        assert_eq!(outcome(&[prompt, answer]), finished);
        assert_eq!(
            outcome(&[prompt, answer, prompt]),
            agent_core::ports::Outcome::Running
        );
        assert_eq!(outcome(&[prompt, answer, prompt, answer]), finished);
    }

    #[test]
    fn hooks_being_read_stay_whole_when_they_are_written_again() {
        let temp = tempfile::tempdir().expect("temp dir");
        let write = |session| {
            Agy::write_hooks_dir(temp.path(), Path::new("/bin/agent"), session).expect("writes")
        };
        let file = write("first").join(".agents/hooks.json");
        let reading = std::fs::File::open(&file).expect("opens");
        write("second");
        assert_eq!(
            io::read_to_string(reading).expect("reads"),
            hooks_json(Path::new("/bin/agent"), "first")
        );
        assert_eq!(
            std::fs::read_to_string(&file).expect("reads"),
            hooks_json(Path::new("/bin/agent"), "second")
        );
    }

    #[test]
    fn a_result_goes_to_a_call_of_its_own_turn() {
        let temp = tempfile::tempdir().expect("temp dir");
        let path = temp.path().join("transcript_full.jsonl");
        let prompt = r#"{"type":"USER_INPUT","content":"go"}"#;
        let call = r#"{"type":"PLANNER_RESPONSE","tool_calls":[{"name":"run_command","args":{"CommandLine":"ls"}}]}"#;
        let result = r#"{"type":"GENERIC","content":"ok"}"#;
        let answer = r#"{"type":"PLANNER_RESPONSE","content":"done"}"#;
        std::fs::write(
            &path,
            [prompt, call, prompt, call, result, answer].join("\n"),
        )
        .expect("writes");
        let log = transcript::read_subagent(&path)
            .expect("reads")
            .expect("some");
        assert_eq!(
            log.outcome,
            agent_core::ports::Outcome::Finished {
                report: Some("done".into())
            }
        );
        let outputs: Vec<&str> = log
            .log
            .iter()
            .filter_map(|entry| match entry {
                agent_core::ports::LogEntry::Called(call) => Some(call.output.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(outputs, ["", "ok"]);
    }
}
