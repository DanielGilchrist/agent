use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use agent_core::activity::{
    About, AgentId, Common, Input, MainEvent, Reported, Standing, SubagentEvent, Talk, TaskId,
    ToolId, TranscriptRef,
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
use crate::kit::files::{made_under, resolved, write_scratch_file};
use crate::kit::launching::{
    Opening, answer_of, bracketed_paste, model_or_configured, program_of, resolved_workdir,
    scratch_of,
};
use crate::kit::output::tail_bytes;
use crate::kit::settings::{AutoApprove, SettingsError, Word, expand_dirs};
use crate::kit::sqlite::{SafeId, db_read_to, sqlite_query_json};
use crate::kit::text::{LONG, SNIPPET, clip};
use crate::kit::{failed, transcript_ref};
use crate::registry::Builtin;

mod transcript;

use transcript::tool_of;

const PLUGIN_DIR_NAME: &str = ".opencode-plugin";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct OpenCodeSettings {
    pub model: Option<Word>,
    pub agent: Option<Word>,
    pub quick_model: Option<Word>,
    pub add_dirs: Vec<PathBuf>,
    pub auto: AutoApprove,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawOpenCode {
    model: Option<Word>,
    agent: Option<Word>,
    quick_model: Option<Word>,
    #[serde(default)]
    add_dirs: Vec<String>,
    #[serde(default)]
    auto: AutoApprove,
}

impl OpenCodeSettings {
    pub fn parse(table: toml::Table, home: &Path) -> Result<Self, SettingsError> {
        let raw: RawOpenCode = table.try_into()?;
        let add_dirs = expand_dirs(raw.add_dirs, home)?;
        Ok(Self {
            model: raw.model,
            agent: raw.agent,
            quick_model: raw.quick_model,
            add_dirs,
            auto: raw.auto,
        })
    }
}

pub(crate) struct OpenCode {
    id: HarnessId,
    program: OsString,
    data_dir: PathBuf,
    settings: OpenCodeSettings,
}

impl OpenCode {
    pub fn new(home: &Path, settings: OpenCodeSettings) -> Self {
        let program = program_of(Self::ID, Self::PROGRAM);
        let data_dir = std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map_or_else(|| home.join(".local/share"), PathBuf::from)
            .join("opencode");
        Self::with_dirs(data_dir, program, settings)
    }

    fn with_dirs(data_dir: PathBuf, program: OsString, settings: OpenCodeSettings) -> Self {
        Self {
            id: Self::harness_id(),
            program,
            data_dir,
            settings,
        }
    }

    fn db_path(&self) -> PathBuf {
        self.data_dir.join("opencode.db")
    }

    fn session_ref(&self, session_id: &SafeId) -> PathBuf {
        self.data_dir.join("sessions").join(session_id.as_str())
    }

    fn resumable(own: &OwnConversation) -> Option<(SafeId, Talk)> {
        let OwnConversation::Last { current, .. } = own else {
            return None;
        };
        let id = session_id_of(current.current.at.path())?;
        Some((id, current.current.talk))
    }

    fn newest_unclaimed(&self, workdir: &Path, others: &BTreeSet<TranscriptRef>) -> Option<SafeId> {
        #[derive(Deserialize)]
        struct Row {
            id: String,
            directory: String,
        }
        let sql = "SELECT id, directory FROM session_v2 \
                   WHERE parent_id IS NULL AND time_archived IS NULL \
                   ORDER BY time_updated DESC;";
        let rows = sqlite_query_json::<Row>(&self.db_path(), sql).ok()??;
        for row in rows {
            let dir = Path::new(&row.directory);
            if resolved(dir) != workdir {
                continue;
            }
            let Some(id) = SafeId::parse(&row.id) else {
                continue;
            };
            let tr = transcript_ref(&self.session_ref(&id));
            if !others.contains(&tr) {
                return Some(id);
            }
        }
        None
    }

    /// Whether the session is there, or may be because the database couldn't
    /// be read.
    fn may_have(&self, id: &SafeId) -> bool {
        #[derive(Deserialize)]
        struct Found {}
        let sql = format!(
            "SELECT id FROM session_v2 WHERE id = '{}' LIMIT 1;",
            id.as_str()
        );
        match sqlite_query_json::<Found>(&self.db_path(), &sql) {
            Ok(rows) => rows.is_some_and(|rows| !rows.is_empty()),
            Err(_) => true,
        }
    }

    fn known_parents(&self) -> Vec<(String, String)> {
        #[derive(Deserialize)]
        struct ParentRow {
            id: String,
            parent_id: String,
        }
        let sql = "SELECT id, parent_id FROM session_v2 WHERE parent_id IS NOT NULL;";
        sqlite_query_json::<ParentRow>(&self.db_path(), sql)
            .ok()
            .flatten()
            .unwrap_or_default()
            .into_iter()
            .map(|r| (r.id, r.parent_id))
            .collect()
    }

    fn write_plugin_dir(
        &self,
        scratch: &Path,
        report: &Path,
        session: &str,
        target_session: &SafeId,
    ) -> io::Result<PathBuf> {
        let dir = scratch.join(PLUGIN_DIR_NAME);
        let parents = self.known_parents();
        write_scratch_file(
            scratch,
            PLUGIN_DIR_NAME,
            "index.js",
            plugin_js(report, session, target_session.as_str(), &parents).as_bytes(),
        )?;
        Ok(dir)
    }

    fn config_content(&self, plugin_dir: Option<&Path>, scratch: Option<&Path>) -> String {
        let mut doc = serde_json::Map::new();
        if let Some(dir) = plugin_dir {
            doc.insert("plugins".into(), json!([dir.to_string_lossy()]));
        }
        if let Some(model) = &self.settings.model {
            doc.insert("model".into(), json!(model.as_str()));
        }
        if let Some(agent) = &self.settings.agent {
            doc.insert("default_agent".into(), json!(agent.as_str()));
        }
        let extra_dirs: Vec<&Path> = scratch
            .into_iter()
            .chain(self.settings.add_dirs.iter().map(PathBuf::as_path))
            .collect();
        if !extra_dirs.is_empty() {
            let permissions: Vec<Value> = extra_dirs
                .into_iter()
                .map(|dir| {
                    let pattern = format!("{}/**", dir.to_string_lossy().trim_end_matches('/'));
                    json!({
                        "action": "external_directory",
                        "resource": pattern,
                        "effect": "allow",
                    })
                })
                .collect();
            doc.insert("permissions".into(), Value::Array(permissions));
        }
        Value::Object(doc).to_string()
    }

    fn opencode_event(&self, payload: &str) -> Option<Reported> {
        let env: RawEnvelope = serde_json::from_str(payload).ok()?;
        let session = SafeId::parse(&env.session_id)?;
        let root_raw = env.root_session_id.as_deref().or(env.parent_id.as_deref());
        let origin = match root_raw {
            Some(raw) => {
                let root = SafeId::parse(raw)?;
                if root == session {
                    EventOrigin::Main(session)
                } else {
                    EventOrigin::Subagent {
                        root,
                        child: session,
                    }
                }
            }
            None => EventOrigin::Main(session),
        };
        let transcript = transcript_ref(&self.session_ref(origin.root()));
        let reported = convert_event(env.kind, origin.subagent())?;
        Some(reported.at_transcript(Some(transcript)))
    }
}

enum EventOrigin {
    Main(SafeId),
    Subagent { root: SafeId, child: SafeId },
}

impl EventOrigin {
    fn root(&self) -> &SafeId {
        match self {
            Self::Main(id) | Self::Subagent { root: id, .. } => id,
        }
    }

    fn subagent(&self) -> Option<AgentId> {
        match self {
            Self::Main(_) => None,
            Self::Subagent { child, .. } => Some(AgentId::new(child.as_str().to_owned())),
        }
    }
}

fn convert_event(event: RawEventKind, subagent: Option<AgentId>) -> Option<Reported> {
    let reported = match event {
        RawEventKind::Ready => match subagent {
            Some(_) => return None,
            None => Reported::main(MainEvent::Ready),
        },
        RawEventKind::SessionCreated => match subagent {
            Some(agent) => Reported::subagent(
                agent,
                SubagentEvent::Started {
                    kind: "subagent".into(),
                },
            ),
            None => Reported::main(MainEvent::Started),
        },
        RawEventKind::Prompt { text } => {
            if subagent.is_some() || text.trim().is_empty() {
                return None;
            }
            Reported::main(MainEvent::Prompted(Input::User(
                UsersWords::from(text.as_str()).cut_to(LONG),
            )))
        }
        RawEventKind::ToolBefore { id, tool, input } => reported(
            subagent,
            tool_before_common(ToolId::new(id), tool.as_str(), input.as_ref()),
        ),
        RawEventKind::ToolAfter { id } => reported(
            subagent,
            Common::ToolFinished {
                id: ToolId::new(id),
            },
        ),
        RawEventKind::PermissionAsked {
            id,
            action,
            resources,
            message,
            source,
        } => permission_asked_event(
            subagent,
            id,
            &action,
            &resources,
            message.as_deref(),
            source,
        ),
        RawEventKind::PermissionReplied { request_id, reply } => {
            permission_replied_event(subagent, request_id, &reply)?
        }
        RawEventKind::FormCreated { id, title } => {
            form_created_event(subagent, id, title.as_deref())
        }
        RawEventKind::FormReplied { id } => {
            let id = id.filter(|s| !s.is_empty())?;
            reported(
                subagent,
                Common::ToolFinished {
                    id: ToolId::new(id),
                },
            )
        }
        RawEventKind::FormCancelled { id } => {
            let common =
                id.filter(|s| !s.is_empty())
                    .map_or(Common::Declined, |id| Common::ToolFinished {
                        id: ToolId::new(id),
                    });
            reported(subagent, common)
        }
        RawEventKind::ExecutionSucceeded { text } => stopped(subagent, finished(text.as_deref())),
        RawEventKind::ExecutionFailed { message } => {
            stopped(subagent, MainEvent::Failed(failure(&message)))
        }
        RawEventKind::ExecutionInterrupted { reason } => {
            if subagent.is_none() && reason != "user" {
                return None;
            }
            stopped(subagent, MainEvent::Interrupted)
        }
    };
    Some(reported)
}

fn permission_asked_event(
    subagent: Option<AgentId>,
    id: Option<String>,
    action: &str,
    resources: &[String],
    message: Option<&str>,
    source: Option<RawPermissionSource>,
) -> Reported {
    let question = permission_question(action, resources, message);
    let about = source
        .and_then(|s| s.id)
        .filter(|s| !s.is_empty())
        .or_else(|| id.filter(|s| !s.is_empty()))
        .map_or(About::Unknown, |s| About::Tool(ToolId::new(s)));
    reported(subagent, Common::Asked { question, about })
}

fn permission_replied_event(
    subagent: Option<AgentId>,
    request_id: Option<String>,
    reply: &str,
) -> Option<Reported> {
    if reply == "reject" {
        return Some(reported(subagent, Common::Declined));
    }
    let id = request_id.filter(|s| !s.is_empty())?;
    Some(reported(
        subagent,
        Common::ToolFinished {
            id: ToolId::new(id),
        },
    ))
}

fn form_created_event(
    subagent: Option<AgentId>,
    id: Option<String>,
    title: Option<&str>,
) -> Reported {
    let question = title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| "has a question".into(), |s| clip(s, SNIPPET));
    let about = id
        .filter(|s| !s.is_empty())
        .map_or(About::Unknown, |s| About::Tool(ToolId::new(s)));
    reported(subagent, Common::Asked { question, about })
}

fn tool_before_common(id: ToolId, name: &str, input: Option<&Value>) -> Common {
    let input = input.and_then(Value::as_object);
    tool_of(name).called(id, input)
}

fn session_id_of(path: &Path) -> Option<SafeId> {
    let mut components = path.components().rev();
    let id = components.next()?.as_os_str().to_str()?;
    if components.next()?.as_os_str() != "sessions" {
        return None;
    }
    SafeId::parse(id)
}

fn new_session_id() -> SafeId {
    SafeId::parse(&format!("ses_{}", Uuid::new_v4().simple())).expect("valid session id")
}

const PLUGIN_BODY: &str = r#"
function send(payload) {
  try {
    const child = spawn(REPORT, ["event", SESSION], { stdio: ["pipe", "ignore", "ignore"] });
    child.on("error", () => {});
    child.stdin.on("error", () => {});
    child.stdin.end(JSON.stringify(payload));
    child.unref();
  } catch {}
}

export default {
  id: PLUGIN_ID,
  async setup(ctx) {
    const parentOf = new Map(INITIAL_PARENTS);
    const lastText = new Map();
    const isTracked = (id) => {
      if (!id) return false;
      if (id === TARGET_SESSION) return true;
      let cur = id;
      for (let depth = 0; depth < 16; depth++) {
        const p = parentOf.get(cur);
        if (!p) return false;
        if (p === TARGET_SESSION) return true;
        cur = p;
      }
      return false;
    };
    const rootFor = (id) => (id === TARGET_SESSION ? null : TARGET_SESSION);
    const controller = new AbortController();

    void (async () => {
      try {
        for await (const event of ctx.event.subscribe({
          types: [
            "session.created",
            "session.inbox.enqueued",
            "session.text.ended",
            "session.execution.succeeded",
            "session.execution.failed",
            "session.execution.interrupted",
            "permission.asked",
            "permission.replied",
            "form.created",
            "form.replied",
            "form.cancelled",
          ],
          signal: controller.signal,
        })) {
          const data = event.data ?? {};
          switch (event.type) {
            case "session.created":
              if (data.parentID && data.sessionID) parentOf.set(data.sessionID, data.parentID);
              if (data.sessionID && data.sessionID !== TARGET_SESSION && isTracked(data.sessionID)) {
                send({ kind: "session.created", sessionID: data.sessionID, rootSessionID: TARGET_SESSION });
              }
              break;
            case "session.inbox.enqueued":
              if (isTracked(data.sessionID) && data.item?.type === "user" && typeof data.item?.payload?.text === "string") {
                send({ kind: "prompt", sessionID: data.sessionID, rootSessionID: rootFor(data.sessionID), text: data.item.payload.text });
              }
              break;
            case "session.text.ended":
              if (isTracked(data.sessionID) && typeof data.text === "string" && data.text.trim()) {
                lastText.set(data.sessionID, data.text);
              }
              break;
            case "session.execution.succeeded":
              if (isTracked(data.sessionID)) {
                send({ kind: "execution.succeeded", sessionID: data.sessionID, rootSessionID: rootFor(data.sessionID), text: lastText.get(data.sessionID) ?? null });
              }
              break;
            case "session.execution.failed":
              if (isTracked(data.sessionID)) {
                send({ kind: "execution.failed", sessionID: data.sessionID, rootSessionID: rootFor(data.sessionID), message: data.error?.message ?? "" });
              }
              break;
            case "session.execution.interrupted":
              if (isTracked(data.sessionID)) {
                send({ kind: "execution.interrupted", sessionID: data.sessionID, rootSessionID: rootFor(data.sessionID), reason: data.reason ?? "" });
              }
              break;
            case "permission.asked":
              if (isTracked(data.sessionID)) {
                send({
                  kind: "permission.asked",
                  sessionID: data.sessionID,
                  rootSessionID: rootFor(data.sessionID),
                  id: data.id ?? null,
                  action: data.action ?? "",
                  resources: Array.isArray(data.resources) ? data.resources : [],
                  message: data.message ?? null,
                  source: data.source ?? null,
                });
              }
              break;
            case "permission.replied":
              if (isTracked(data.sessionID)) {
                send({
                  kind: "permission.replied",
                  sessionID: data.sessionID,
                  rootSessionID: rootFor(data.sessionID),
                  requestID: data.requestID ?? null,
                  reply: data.reply ?? "",
                });
              }
              break;
            case "form.created":
              if (data.form?.sessionID && isTracked(data.form.sessionID)) {
                send({
                  kind: "form.created",
                  sessionID: data.form.sessionID,
                  rootSessionID: rootFor(data.form.sessionID),
                  id: data.form.id ?? null,
                  title: data.form.title ?? null,
                });
              }
              break;
            case "form.replied":
              if (isTracked(data.sessionID)) {
                send({
                  kind: "form.replied",
                  sessionID: data.sessionID,
                  rootSessionID: rootFor(data.sessionID),
                  id: data.id ?? null,
                });
              }
              break;
            case "form.cancelled":
              if (isTracked(data.sessionID)) {
                send({
                  kind: "form.cancelled",
                  sessionID: data.sessionID,
                  rootSessionID: rootFor(data.sessionID),
                  id: data.id ?? null,
                });
              }
              break;
          }
        }
      } catch {}
    })();

    await ctx.tool.hook("execute.before", (event) => {
      if (!isTracked(event.sessionID)) return;
      send({
        kind: "tool.before",
        sessionID: event.sessionID,
        rootSessionID: rootFor(event.sessionID),
        id: event.id ?? "",
        tool: event.tool ?? "",
        input: event.input ?? null,
      });
    });

    await ctx.tool.hook("execute.after", (event) => {
      if (!isTracked(event.sessionID)) return;
      send({
        kind: "tool.after",
        sessionID: event.sessionID,
        rootSessionID: rootFor(event.sessionID),
        id: event.id ?? "",
      });
    });

    send({ kind: "ready", sessionID: TARGET_SESSION, rootSessionID: null });

    return () => controller.abort();
  },
};
"#;

fn plugin_js(
    report: &Path,
    session: &str,
    target_session: &str,
    initial_parents: &[(String, String)],
) -> String {
    let report_json =
        serde_json::to_string(&report.to_string_lossy().into_owned()).expect("json string");
    let session_json = serde_json::to_string(session).expect("json string");
    let target_json = serde_json::to_string(target_session).expect("json string");
    let plugin_id =
        serde_json::to_string(&format!("{}-opencode", agent_core::command::installed()))
            .expect("json string");
    let parents_json = serde_json::to_string(initial_parents).expect("json array");
    format!(
        "import {{ spawn }} from \"node:child_process\";\n\
         const REPORT = {report_json};\n\
         const SESSION = {session_json};\n\
         const TARGET_SESSION = {target_json};\n\
         const PLUGIN_ID = {plugin_id};\n\
         const INITIAL_PARENTS = {parents_json};\n\
         {PLUGIN_BODY}"
    )
}

#[derive(Deserialize)]
struct RawPermissionSource {
    id: Option<String>,
}

#[derive(Deserialize)]
struct RawEnvelope {
    #[serde(rename = "sessionID")]
    session_id: String,
    #[serde(rename = "rootSessionID")]
    root_session_id: Option<String>,
    #[serde(rename = "parentID")]
    parent_id: Option<String>,
    #[serde(flatten)]
    kind: RawEventKind,
}

#[derive(Deserialize)]
#[serde(tag = "kind")]
enum RawEventKind {
    #[serde(rename = "ready")]
    Ready,
    #[serde(rename = "session.created")]
    SessionCreated,
    #[serde(rename = "prompt")]
    Prompt { text: String },
    #[serde(rename = "tool.before")]
    ToolBefore {
        id: NonEmpty,
        tool: NonEmpty,
        input: Option<Value>,
    },
    #[serde(rename = "tool.after")]
    ToolAfter { id: NonEmpty },
    #[serde(rename = "permission.asked")]
    PermissionAsked {
        id: Option<String>,
        #[serde(default)]
        action: String,
        #[serde(default)]
        resources: Vec<String>,
        message: Option<String>,
        source: Option<RawPermissionSource>,
    },
    #[serde(rename = "permission.replied")]
    PermissionReplied {
        #[serde(rename = "requestID")]
        request_id: Option<String>,
        #[serde(default)]
        reply: String,
    },
    #[serde(rename = "form.created")]
    FormCreated {
        id: Option<String>,
        title: Option<String>,
    },
    #[serde(rename = "form.replied")]
    FormReplied { id: Option<String> },
    #[serde(rename = "form.cancelled")]
    FormCancelled { id: Option<String> },
    #[serde(rename = "execution.succeeded")]
    ExecutionSucceeded { text: Option<String> },
    #[serde(rename = "execution.failed")]
    ExecutionFailed {
        #[serde(default)]
        message: String,
    },
    #[serde(rename = "execution.interrupted")]
    ExecutionInterrupted {
        #[serde(default)]
        reason: String,
    },
}

fn parse_run_json_text(stdout: &str) -> String {
    let mut text = String::new();
    for line in stdout.lines() {
        let Ok(obj) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if obj.get("type").and_then(Value::as_str) == Some("text")
            && let Some(chunk) = obj
                .get("part")
                .and_then(|p| p.get("text"))
                .and_then(Value::as_str)
        {
            text.push_str(chunk);
        }
    }
    text
}

impl Builtin for OpenCode {
    const ID: &'static str = "opencode";

    fn configured(home: &Path, table: toml::Table) -> Result<Self, SettingsError> {
        Ok(Self::new(home, OpenCodeSettings::parse(table, home)?))
    }

    fn outlives_its_agent(_: &Argv) -> bool {
        false
    }

    #[cfg(test)]
    fn bench(home: &Path) -> Box<dyn crate::contract::Bench> {
        Box::new(Self::with_dirs(
            home.join("opencode"),
            Self::PROGRAM.into(),
            OpenCodeSettings::default(),
        ))
    }
}

impl Profile for OpenCode {
    fn id(&self) -> &HarnessId {
        &self.id
    }

    fn label(&self) -> &'static str {
        "OpenCode"
    }

    fn tag(&self) -> agent_core::ports::HarnessTag {
        agent_core::ports::HarnessTag::new(*b"opc")
    }

    fn icon(&self) -> Option<HarnessIcon> {
        Some(HarnessIcon {
            dark_active: include_bytes!("../icons/opencode.png"),
            dark_dim: include_bytes!("../icons/opencode_dim.png"),
            light_active: include_bytes!("../icons/opencode_light.png"),
            light_dim: include_bytes!("../icons/opencode_light_dim.png"),
        })
    }
}

impl Program for OpenCode {
    fn program(&self) -> &OsStr {
        &self.program
    }

    fn launch(&self, ctx: &LaunchCtx<'_>) -> Result<Launching, HarnessError> {
        let workdir = resolved_workdir(ctx)?;
        let scratch = scratch_of(ctx);
        let opening = Opening::of(
            ctx.conversation,
            |last| {
                let id = session_id_of(last.at.path())?;
                (last.talk == Talk::Unspoken || self.may_have(&id)).then_some((id, last.talk))
            },
            |others| self.newest_unclaimed(&workdir, others),
            new_session_id,
        );
        let plugin_dir = match scratch.as_deref() {
            Some(scratch) => Some(
                self.write_plugin_dir(scratch, ctx.report, ctx.session.as_str(), opening.id())
                    .map_err(failed(format!(
                        "writing opencode plugin under {}",
                        scratch.display()
                    )))?,
            ),
            None => None,
        };

        let mut spec = LaunchSpec::new(self.program.as_os_str())
            .cwd(&workdir)
            .arg("--standalone")
            .env(
                "OPENCODE_CONFIG_CONTENT",
                self.config_content(plugin_dir.as_deref(), scratch.as_deref()),
            );
        if self.settings.auto == AutoApprove::On {
            spec = spec.arg("--auto");
        }
        if let Some(model) = model_or_configured(ctx, self.settings.model.as_ref()) {
            spec = spec.args(["--model", model]);
        }
        spec = spec.args(["--session", opening.id().as_str()]);
        if let Some(prompt) = ctx.bootstrap {
            spec = spec.args(["--prompt", prompt.as_str()]);
        }

        Ok(
            opening.launching(spec, ctx.session, Startup::Reports, |id| {
                transcript_ref(&self.session_ref(id))
            }),
        )
    }

    fn submit(&self, prompt: &Prompt) -> Vec<u8> {
        bracketed_paste(prompt)
    }

    fn paste_image(&self) -> Option<Vec<u8>> {
        None
    }

    fn ask(&self, question: &Prompt) -> Result<Option<String>, HarnessError> {
        let mut cmd = quiet(&self.program);
        cmd.args(["--standalone", "run", "--archived", "--format", "json"]);
        if let Some(model) = &self.settings.quick_model {
            cmd.args(["--model", model.as_str()]);
        }
        cmd.arg("--").arg(question.as_str());
        let printed = answer_of(&mut cmd, Self::ID)?;
        Ok(printed
            .map(|lines| parse_run_json_text(&lines))
            .filter(|text| !text.trim().is_empty()))
    }

    fn maker(&self, inside: &Path) -> Maker {
        made_under(inside, PLUGIN_DIR_NAME)
    }

    fn survivor(&self, _: Option<&Path>, _: &OwnConversation) -> Result<Lookup, HarnessError> {
        Ok(Lookup::Gone)
    }
}

impl Reports for OpenCode {
    fn event(&self, payload: &str, _known: &[&TranscriptRef]) -> Option<Reported> {
        self.opencode_event(payload)
    }

    fn acknowledged(
        &self,
        _workdir: &Path,
        own: &OwnConversation,
        pending: &PendingPrompt,
    ) -> Result<Option<Seen>, HarnessError> {
        #[derive(Deserialize)]
        struct LatestRow {
            latest: Option<u64>,
        }
        let Some((id, _)) = Self::resumable(own) else {
            return Ok(None);
        };
        let sql = format!(
            "SELECT MAX(time_created) AS latest FROM session_message \
             WHERE session_id = '{}' AND type = 'user';",
            id.as_str()
        );
        let Some(rows) = sqlite_query_json::<LatestRow>(&self.db_path(), &sql)
            .map_err(failed("checking opencode prompt acknowledgement"))?
        else {
            return Ok(None);
        };
        let Some(ms) = rows.into_iter().next().and_then(|r| r.latest) else {
            return Ok(None);
        };
        let since_ms = pending
            .since
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        if ms < since_ms {
            return Ok(None);
        }
        let at = transcript::epoch_ms_to_system_time(ms).max(pending.since);
        Ok(Some(Seen::at(at)))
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

impl Conversations for OpenCode {
    fn continued(&self, _: &TranscriptRef, _: &TranscriptRef) -> bool {
        false
    }

    fn conversation(
        &self,
        _workdir: &Path,
        own: &OwnConversation,
    ) -> Result<Option<agent_core::transcript::ConversationHistory>, HarnessError> {
        let Some((session_id, _)) = Self::resumable(own) else {
            return Ok(None);
        };
        transcript::read_conversation(&self.db_path(), &session_id)
            .map_err(failed("reading opencode conversation"))
    }

    fn activity_detail(
        &self,
        _workdir: &Path,
        own: &OwnConversation,
    ) -> Result<Option<ActivityDetail>, HarnessError> {
        let Some((session_id, _)) = Self::resumable(own) else {
            return Ok(None);
        };
        transcript::read_activity(&self.db_path(), &self.session_ref(&session_id), &session_id)
            .map_err(failed("reading opencode activity detail"))
    }

    fn title(
        &self,
        at: &TranscriptRef,
        from: Option<&ReadTo>,
    ) -> Result<Option<TitleRead>, HarnessError> {
        #[derive(Deserialize)]
        struct TitleRow {
            title: Option<String>,
        }
        let db = self.db_path();
        let Some(to) = db_read_to(&db) else {
            return Ok(None);
        };
        if from == Some(&to) {
            return Ok(Some(TitleRead { newest: None, to }));
        }
        let Some(id) = session_id_of(at.path()) else {
            return Ok(None);
        };
        let sql = format!(
            "SELECT title FROM session_v2 WHERE id = '{}' LIMIT 1;",
            id.as_str()
        );
        let Some(rows) = sqlite_query_json::<TitleRow>(&db, &sql)
            .map_err(failed("reading opencode session title"))?
        else {
            return Ok(None);
        };
        let Some(row) = rows.into_iter().next() else {
            return Ok(None);
        };
        let newest: Option<GivenTitle> = row.title.and_then(|t| t.trim().parse().ok());
        Ok(Some(TitleRead { newest, to }))
    }

    fn subagent(
        &self,
        _workdir: &Path,
        _own: &OwnConversation,
        id: &AgentId,
    ) -> Result<Option<Log>, HarnessError> {
        let Some(session_id) = SafeId::parse(id.as_str()) else {
            return Ok(None);
        };
        transcript::read_subagent(&self.db_path(), &self.session_ref(&session_id), &session_id)
            .map_err(failed(format!("reading opencode subagent {}", id.as_str())))
    }

    fn command_output(
        &self,
        _workdir: &Path,
        _scratch: Option<&Path>,
        own: &OwnConversation,
        task: &TaskId,
    ) -> Result<CommandOutput, HarnessError> {
        #[derive(Deserialize)]
        struct JobRow {
            output: Option<String>,
            error: Option<String>,
            time_updated: u64,
        }
        let Some((session_id, _)) = Self::resumable(own) else {
            return Ok(CommandOutput::Unlocated);
        };
        let Some(task_id) = SafeId::parse(task.as_str()) else {
            return Ok(CommandOutput::Unlocated);
        };
        let sql = format!(
            "SELECT output, error, time_updated FROM job \
             WHERE id = '{}' AND session_id = '{}' LIMIT 1;",
            task_id.as_str(),
            session_id.as_str()
        );
        let Some(rows) = sqlite_query_json::<JobRow>(&self.db_path(), &sql).map_err(failed(
            format!("reading opencode command output {}", task.as_str()),
        ))?
        else {
            return Ok(CommandOutput::Unlocated);
        };
        let Some(row) = rows.into_iter().next() else {
            return Ok(CommandOutput::Unlocated);
        };
        let text = match (row.output, row.error) {
            (Some(out), _) if !out.is_empty() => out,
            (_, Some(err)) if !err.is_empty() => err,
            _ => String::new(),
        };
        Ok(tail_bytes(text.as_bytes())
            .changed_at(transcript::epoch_ms_to_system_time(row.time_updated)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_core::activity::Current;
    use std::time::Duration;

    use crate::contract::{Bench, Held, create_db};
    use agent_core::activity::Event;
    use agent_core::names::SessionName;

    fn parse_settings(text: &str) -> Result<OpenCodeSettings, SettingsError> {
        OpenCodeSettings::parse(text.parse().expect("toml"), Path::new("/h"))
    }

    impl Bench for OpenCode {
        fn hold(&self, workdir: &Path, held: &Held) -> TranscriptRef {
            let id = SafeId::parse(&format!("ses_{}", held.hour)).expect("safe");
            let (ses, at) = (id.as_str(), held.millis());
            let asked = json!({ "text": held.prompt });
            let answered = json!({ "text": held.answer });
            create_db(
                &self.db_path(),
                &format!(
                    r#"
CREATE TABLE IF NOT EXISTS session_v2 (id text PRIMARY KEY, parent_id text, directory text NOT NULL, title text, time_updated integer NOT NULL, time_archived integer);
CREATE TABLE IF NOT EXISTS session_message (id text PRIMARY KEY, session_id text NOT NULL, type text NOT NULL, seq integer NOT NULL, time_created integer NOT NULL, time_updated integer NOT NULL, data text NOT NULL);
CREATE TABLE IF NOT EXISTS session_part (message_id text NOT NULL, session_id text NOT NULL, ordinal integer NOT NULL, type text NOT NULL, call_id text, time_created integer NOT NULL, time_updated integer NOT NULL, data text NOT NULL);
CREATE TABLE IF NOT EXISTS job (id text NOT NULL, session_id text NOT NULL, output text, error text, time_updated integer NOT NULL);
INSERT INTO session_v2 VALUES ('{ses}', NULL, '{}', '{}', {at}, NULL);
INSERT INTO session_message VALUES ('{ses}_u', '{ses}', 'user', 0, {at}, {at}, '{asked}');
INSERT INTO session_message VALUES ('{ses}_a', '{ses}', 'assistant', 1, {at}, {at}, '{{"finish":"stop"}}');
INSERT INTO session_part VALUES ('{ses}_a', '{ses}', 0, 'text', NULL, {at}, {at}, '{answered}');
"#,
                    workdir.display(),
                    held.title,
                ),
            );
            TranscriptRef::new(self.session_ref(&id).to_string_lossy())
        }

        fn prompted(&self, at: &TranscriptRef, prompt: &str) -> String {
            json!({
                "kind": "prompt",
                "sessionID": session_id_of(at.path()).expect("an id").as_str(),
                "text": prompt,
            })
            .to_string()
        }
    }

    #[test]
    fn settings_parse_defaults_and_options_and_reject_invalid_values() {
        let empty = parse_settings("").expect("parses");
        assert_eq!(empty, OpenCodeSettings::default());

        let full = parse_settings(
            "model = 'google/gemini-helium'\nagent = 'build'\nquick_model = 'anthropic/claude-haiku-4-5'\nadd_dirs = ['~/notes', '/tmp']\nauto = true",
        )
        .expect("parses");
        assert_eq!(
            full.model.as_ref().map(Word::as_str),
            Some("google/gemini-helium")
        );
        assert_eq!(full.agent.as_ref().map(Word::as_str), Some("build"));
        assert_eq!(
            full.quick_model.as_ref().map(Word::as_str),
            Some("anthropic/claude-haiku-4-5")
        );
        assert_eq!(
            full.add_dirs,
            [PathBuf::from("/h/notes"), PathBuf::from("/tmp")]
        );
        assert_eq!(full.auto, AutoApprove::On);

        for bad in [
            "model = '--session'",
            "agent = ''",
            "quick_model = 'a b'",
            "add_dirs = ['relative']",
            "unknown = 1",
        ] {
            assert!(parse_settings(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn launch_writes_plugin_in_scratch_passes_inline_config_and_resumes_session() {
        let temp = tempfile::tempdir().expect("temp dir");
        let work = temp.path().join("work");
        let scratch = temp.path().join("scratch");
        std::fs::create_dir_all(&work).expect("work");
        std::fs::create_dir_all(&scratch).expect("scratch");
        let oc = OpenCode::with_dirs(
            temp.path().join("opencode"),
            "opencode".into(),
            OpenCodeSettings {
                model: Some(Word::try_from("google/gemini-helium".to_owned()).expect("word")),
                agent: Some(Word::try_from("build".to_owned()).expect("word")),
                add_dirs: vec![PathBuf::from("/extra/dir")],
                auto: AutoApprove::On,
                ..OpenCodeSettings::default()
            },
        );
        let session: SessionName = "fix-auth".parse().expect("session");
        let existing = oc.hold(&work, &Held::at(1));
        let existing_id = session_id_of(existing.path()).expect("an id");
        let conversation = agent_core::testing::last_in(
            Current {
                at: existing,
                talk: Talk::Spoken,
            },
            [],
        );
        let prompt: Prompt = "fix it".parse().expect("prompt");
        let launched = oc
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

        let plugin_file = scratch.join(".opencode-plugin/index.js");
        assert!(plugin_file.is_file());
        let js = std::fs::read_to_string(&plugin_file).expect("read");
        assert!(js.contains(r#""/usr/local/bin/agent""#));
        assert!(js.contains(r#""fix-auth""#));
        assert!(js.contains(&format!(r#""{}""#, existing_id.as_str())));
        assert!(js.contains("send({ kind: \"ready\", sessionID: TARGET_SESSION"));
        assert!(js.contains("ctx.tool.hook(\"execute.before\""));
        assert!(js.contains("ctx.event.subscribe"));
        assert!(js.contains("\"permission.replied\""));
        assert!(js.contains("\"form.replied\""));
        assert!(js.contains("\"form.cancelled\""));

        let args = launched.spec().arguments();
        assert!(args.iter().any(|a| a == "--standalone"));
        assert!(args.iter().any(|a| a == "--auto"));
        assert!(args.iter().any(|a| a == "--session"));
        assert!(args.iter().any(|a| a == existing_id.as_str()));
        assert!(args.iter().any(|a| a == "--prompt"));
        assert!(args.iter().any(|a| a == "fix it"));

        let cfg = launched
            .spec()
            .environment()
            .iter()
            .find(|(k, _)| k == "OPENCODE_CONFIG_CONTENT")
            .expect("OPENCODE_CONFIG_CONTENT");
        let parsed: Value = serde_json::from_str(&cfg.1.to_string_lossy()).expect("json");
        assert_eq!(parsed["model"], "google/gemini-helium");
        assert_eq!(parsed["default_agent"], "build");
        assert_eq!(parsed["plugins"].as_array().expect("plugins").len(), 1);
        assert_eq!(
            parsed["permissions"].as_array().expect("permissions").len(),
            2
        );

        assert_eq!(
            oc.maker(Path::new(".opencode-plugin/index.js")),
            Maker::Harness
        );
        assert_eq!(oc.maker(Path::new("notes.txt")), Maker::Agent);
    }

    #[test]
    fn event_parser_handles_lifecycle_tools_subagents_asks_cancel_and_error() {
        let temp = tempfile::tempdir().expect("temp dir");
        let oc = OpenCode::with_dirs(
            temp.path().join("opencode"),
            "opencode".into(),
            OpenCodeSettings::default(),
        );

        let ready = r#"{"kind":"ready","sessionID":"ses_root","rootSessionID":null}"#;
        let parsed = oc.opencode_event(ready).expect("ready");
        assert!(matches!(parsed.event, Event::Main(MainEvent::Ready)));
        assert!(
            parsed
                .conversation
                .expect("conv")
                .at
                .as_str()
                .ends_with("sessions/ses_root")
        );

        let child =
            r#"{"kind":"session.created","sessionID":"ses_child","rootSessionID":"ses_root"}"#;
        let parsed = oc.opencode_event(child).expect("child");
        assert!(matches!(
            parsed.event,
            Event::Subagent(_, SubagentEvent::Started { .. })
        ));
        assert!(
            parsed
                .conversation
                .expect("conv")
                .at
                .as_str()
                .ends_with("sessions/ses_root")
        );

        let prompt =
            r#"{"kind":"prompt","sessionID":"ses_root","rootSessionID":null,"text":"hello"}"#;
        assert!(matches!(
            oc.opencode_event(prompt).expect("prompt").event,
            Event::Main(MainEvent::Prompted(Input::User(_)))
        ));

        let tool_before = r#"{"kind":"tool.before","sessionID":"ses_root","rootSessionID":null,"id":"call_1","tool":"shell","input":{"command":"cargo test"}}"#;
        assert!(matches!(
            oc.opencode_event(tool_before).expect("tool_before").event,
            Event::Main(MainEvent::Common(Common::ToolStarted { ref target, ref tool, .. }))
            if tool == "shell" && target.as_deref() == Some("cargo test")
        ));

        assert!(
            oc.opencode_event(
                r#"{"kind":"tool.before","sessionID":"ses_root","id":"","tool":"shell"}"#
            )
            .is_none()
        );
        assert!(
            oc.opencode_event(r#"{"kind":"tool.after","sessionID":"ses_root","id":""}"#)
                .is_none()
        );

        let tool_after =
            r#"{"kind":"tool.after","sessionID":"ses_root","rootSessionID":null,"id":"call_1"}"#;
        assert!(matches!(
            oc.opencode_event(tool_after).expect("tool_after").event,
            Event::Main(MainEvent::Common(Common::ToolFinished { .. }))
        ));

        let ask = r#"{"kind":"tool.before","sessionID":"ses_root","rootSessionID":null,"id":"call_q","tool":"question","input":{"questions":[{"question":"Which option?"}]}}"#;
        assert!(matches!(
            oc.opencode_event(ask).expect("ask").event,
            Event::Main(MainEvent::Common(Common::Asked { ref question, .. }))
            if question == "Which option?"
        ));

        let cancel = r#"{"kind":"execution.interrupted","sessionID":"ses_root","parentID":null,"reason":"user"}"#;
        assert!(matches!(
            oc.opencode_event(cancel).expect("cancel").event,
            Event::Main(MainEvent::Interrupted)
        ));

        let shutdown = r#"{"kind":"execution.interrupted","sessionID":"ses_root","parentID":null,"reason":"shutdown"}"#;
        assert!(oc.opencode_event(shutdown).is_none());

        let failed = r#"{"kind":"execution.failed","sessionID":"ses_root","parentID":null,"message":"rate limited"}"#;
        assert!(matches!(
            oc.opencode_event(failed).expect("failed").event,
            Event::Main(MainEvent::Failed(ref msg)) if msg == "rate limited"
        ));

        let done = r#"{"kind":"execution.succeeded","sessionID":"ses_root","parentID":null,"text":"All done."}"#;
        assert!(matches!(
            oc.opencode_event(done).expect("done").event,
            Event::Main(MainEvent::Finished { summary: Some(ref s), .. }) if s == "All done."
        ));
    }

    #[test]
    fn permission_and_form_asks_summarize_resources_and_resolve_on_reply() {
        let temp = tempfile::tempdir().expect("temp dir");
        let oc = OpenCode::with_dirs(
            temp.path().join("opencode"),
            "opencode".into(),
            OpenCodeSettings::default(),
        );

        let perm = r#"{"kind":"permission.asked","sessionID":"ses_root","id":"per_1","action":"shell","resources":["rm -rf dist","rm -rf build"],"message":null,"source":null}"#;
        assert!(matches!(
            oc.opencode_event(perm).expect("perm").event,
            Event::Main(MainEvent::Common(Common::Asked { ref question, about: About::Tool(ref id) }))
            if question == "shell rm -rf dist (+1 more)" && id.as_str() == "per_1"
        ));

        let perm_approved = r#"{"kind":"permission.replied","sessionID":"ses_root","requestID":"per_1","reply":"once"}"#;
        assert!(matches!(
            oc.opencode_event(perm_approved).expect("approved").event,
            Event::Main(MainEvent::Common(Common::ToolFinished { ref id })) if id.as_str() == "per_1"
        ));

        let perm_rejected = r#"{"kind":"permission.replied","sessionID":"ses_root","requestID":"per_1","reply":"reject"}"#;
        assert!(matches!(
            oc.opencode_event(perm_rejected).expect("rejected").event,
            Event::Main(MainEvent::Common(Common::Declined))
        ));

        let form = r#"{"kind":"form.created","sessionID":"ses_root","id":"frm_1","title":"Confirm deploy"}"#;
        assert!(matches!(
            oc.opencode_event(form).expect("form").event,
            Event::Main(MainEvent::Common(Common::Asked { ref question, about: About::Tool(ref id) }))
            if question == "Confirm deploy" && id.as_str() == "frm_1"
        ));

        let form_replied = r#"{"kind":"form.replied","sessionID":"ses_root","id":"frm_1"}"#;
        assert!(matches!(
            oc.opencode_event(form_replied).expect("replied").event,
            Event::Main(MainEvent::Common(Common::ToolFinished { ref id })) if id.as_str() == "frm_1"
        ));

        let form_cancelled = r#"{"kind":"form.cancelled","sessionID":"ses_root","id":"frm_1"}"#;
        assert!(matches!(
            oc.opencode_event(form_cancelled).expect("cancelled").event,
            Event::Main(MainEvent::Common(Common::ToolFinished { ref id })) if id.as_str() == "frm_1"
        ));
    }

    #[test]
    fn parse_run_json_text_extracts_only_text_chunks() {
        let out = r#"{"type":"step_start","part":{}}
{"type":"tool_use","part":{"tool":"shell"}}
{"type":"text","part":{"text":"fix-"}}
{"type":"text","part":{"text":"login"}}
{"type":"step_finish","part":{}}
"#;
        assert_eq!(parse_run_json_text(out), "fix-login");
    }

    fn sample_sqlite_db(oc: &OpenCode) {
        create_db(
            &oc.db_path(),
            r#"
CREATE TABLE session_v2 (id text PRIMARY KEY, parent_id text, title text, time_updated integer NOT NULL);
CREATE TABLE session_message (id text PRIMARY KEY, session_id text NOT NULL, type text NOT NULL, seq integer NOT NULL, time_created integer NOT NULL, time_updated integer NOT NULL, data text NOT NULL);
CREATE TABLE session_part (message_id text NOT NULL, session_id text NOT NULL, ordinal integer NOT NULL, type text NOT NULL, call_id text, time_created integer NOT NULL, time_updated integer NOT NULL, data text NOT NULL);
CREATE TABLE job (id text NOT NULL, session_id text NOT NULL, output text, error text, time_updated integer NOT NULL);

INSERT INTO session_v2 VALUES ('ses_main', NULL, 'Fix login redirect', 1798492005000);
INSERT INTO session_v2 VALUES ('ses_child', 'ses_main', 'Subtask', 1798492005000);
INSERT INTO session_message VALUES ('msg_u1', 'ses_main', 'user', 0, 1798492000000, 1798492000000, '{"text":"Fix login bug"}');
INSERT INTO session_message VALUES ('msg_a1', 'ses_main', 'assistant', 1, 1798492001000, 1798492003000, '{"model":{"providerID":"google","id":"gemini-helium"},"finish":"tool-calls"}');
INSERT INTO session_part VALUES ('msg_a1', 'ses_main', 0, 'tool', 'call_1', 1798492001000, 1798492002000, '{"name":"shell","state":{"status":"completed","input":{"command":"cat hi.txt"},"content":[{"type":"text","text":"hello\n"}]}}');
INSERT INTO session_message VALUES ('msg_a2', 'ses_main', 'assistant', 2, 1798492003000, 1798492005000, '{"model":{"providerID":"google","id":"gemini-helium"},"finish":"stop"}');
INSERT INTO session_part VALUES ('msg_a2', 'ses_main', 0, 'text', NULL, 1798492004000, 1798492005000, '{"text":"All fixed."}');
INSERT INTO job VALUES ('sh_123', 'ses_main', 'line 1\nline 2\n', NULL, 1798492002000);
"#,
        );
    }

    #[test]
    fn title_and_acknowledged_read_from_sqlite() {
        let temp = tempfile::tempdir().expect("temp dir");
        let oc = OpenCode::with_dirs(
            temp.path().join("opencode"),
            "opencode".into(),
            OpenCodeSettings::default(),
        );
        sample_sqlite_db(&oc);
        let main_id = SafeId::parse("ses_main").expect("safe");
        let session_ref = oc.session_ref(&main_id);
        let own = agent_core::testing::last_in(
            Current {
                at: TranscriptRef::new(session_ref.to_string_lossy()),
                talk: Talk::Spoken,
            },
            [],
        );

        let at = TranscriptRef::new(session_ref.to_string_lossy());
        let title = oc.title(&at, None).expect("reads").expect("some");
        assert_eq!(
            title.newest.as_ref().map(|t| t.title().as_str()),
            Some("Fix login redirect")
        );
        let cached = oc
            .title(&at, Some(&title.to))
            .expect("cached")
            .expect("some");
        assert_eq!((cached.newest, cached.to), (None, title.to));
        let missing = SafeId::parse("ses_missing").expect("safe");
        assert_eq!(
            oc.title(
                &TranscriptRef::new(oc.session_ref(&missing).to_string_lossy()),
                None
            )
            .expect("missing"),
            None
        );

        let pending_at = |secs| {
            serde_json::from_value::<PendingPrompt>(json!({
                "prompt": "Fix login bug",
                "since": std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(secs),
            }))
            .expect("pending")
        };
        assert!(
            oc.acknowledged(temp.path(), &own, &pending_at(1_798_492_000))
                .expect("reads")
                .is_some()
        );
        assert!(
            oc.acknowledged(temp.path(), &own, &pending_at(1_798_492_004))
                .expect("reads")
                .is_none()
        );
        assert_eq!(
            oc.known_parents(),
            vec![("ses_child".to_owned(), "ses_main".to_owned())]
        );
    }

    #[test]
    fn activity_subagent_and_command_output_read_from_sqlite() {
        let temp = tempfile::tempdir().expect("temp dir");
        let oc = OpenCode::with_dirs(
            temp.path().join("opencode"),
            "opencode".into(),
            OpenCodeSettings::default(),
        );
        sample_sqlite_db(&oc);
        let main_id = SafeId::parse("ses_main").expect("safe");
        let session_ref = oc.session_ref(&main_id);
        let own = agent_core::testing::last_in(
            Current {
                at: TranscriptRef::new(session_ref.to_string_lossy()),
                talk: Talk::Spoken,
            },
            [],
        );

        let detail = oc
            .activity_detail(temp.path(), &own)
            .expect("reads")
            .expect("some");
        assert_eq!(detail.log.prompt.as_deref(), Some("Fix login bug"));
        assert_eq!(detail.log.model.as_deref(), Some("google/gemini-helium"));
        assert!(matches!(
            detail.progress,
            agent_core::transcript::Progress::Finished { .. }
        ));
        assert_eq!(detail.log.log.len(), 2);

        let sub = oc
            .subagent(temp.path(), &own, &AgentId::new("ses_main".to_owned()))
            .expect("reads")
            .expect("some");
        assert_eq!(sub.prompt.as_deref(), Some("Fix login bug"));

        let out = oc
            .command_output(
                temp.path(),
                None,
                &own,
                &TaskId::try_from("sh_123".to_owned()).expect("id"),
            )
            .expect("reads");
        assert!(matches!(out, CommandOutput::Tail(ref tail) if tail.text().contains("line 2")));
        assert_eq!(
            oc.command_output(
                temp.path(),
                None,
                &own,
                &TaskId::try_from("../bad".to_owned()).expect("id")
            )
            .expect("refuses"),
            CommandOutput::Unlocated
        );
    }

    #[test]
    fn activity_detail_handles_idle_failure_and_non_stop_terminal_reasons() {
        let temp = tempfile::tempdir().expect("temp dir");
        let oc = OpenCode::with_dirs(
            temp.path().join("opencode"),
            "opencode".into(),
            OpenCodeSettings::default(),
        );
        let db = oc.db_path();
        create_db(
            &db,
            r#"
CREATE TABLE session_message (id text PRIMARY KEY, session_id text NOT NULL, type text NOT NULL, seq integer NOT NULL, time_created integer NOT NULL, time_updated integer NOT NULL, data text NOT NULL);
CREATE TABLE session_part (message_id text NOT NULL, session_id text NOT NULL, ordinal integer NOT NULL, type text NOT NULL, call_id text, time_created integer NOT NULL, time_updated integer NOT NULL, data text NOT NULL);

INSERT INTO session_message VALUES ('m1', 'ses_idle', 'user', 0, 1000, 1000, '{"text":"try"}');
INSERT INTO session_message VALUES ('m2', 'ses_idle', 'assistant', 1, 2000, 3000, '{"finish":"tool-calls"}');
INSERT INTO session_part VALUES ('m2', 'ses_idle', 0, 'tool', 'c1', 2000, 2500, '{"name":"shell","state":{"status":"running","input":{"command":"sleep 99"}}}');
INSERT INTO session_message VALUES ('m3', 'ses_idle', 'idle', 2, 4000, 4000, '{"outcome":"failed","error":{"message":"OAuth access token is invalid"}}');

INSERT INTO session_message VALUES ('l1', 'ses_len', 'user', 0, 1000, 1000, '{"text":"write essay"}');
INSERT INTO session_message VALUES ('l2', 'ses_len', 'assistant', 1, 2000, 3000, '{"finish":"length"}');
INSERT INTO session_part VALUES ('l2', 'ses_len', 0, 'text', NULL, 2000, 3000, '{"text":"partial"}');
"#,
        );

        let idle_id = SafeId::parse("ses_idle").expect("safe");
        let idle_own = agent_core::testing::last_in(
            Current {
                at: TranscriptRef::new(oc.session_ref(&idle_id).to_string_lossy()),
                talk: Talk::Spoken,
            },
            [],
        );
        let idle_detail = oc
            .activity_detail(temp.path(), &idle_own)
            .expect("reads")
            .expect("some");
        assert_eq!(
            idle_detail.progress,
            agent_core::transcript::Progress::Stopped
        );
        assert!(matches!(
            idle_detail.log.outcome,
            agent_core::transcript::Outcome::Stopped { ref reason }
            if reason == "OAuth access token is invalid"
        ));

        let len_id = SafeId::parse("ses_len").expect("safe");
        let len_own = agent_core::testing::last_in(
            Current {
                at: TranscriptRef::new(oc.session_ref(&len_id).to_string_lossy()),
                talk: Talk::Spoken,
            },
            [],
        );
        let len_detail = oc
            .activity_detail(temp.path(), &len_own)
            .expect("reads")
            .expect("some");
        assert!(matches!(
            len_detail.progress,
            agent_core::transcript::Progress::Finished { .. }
        ));
        assert!(matches!(
            len_detail.log.outcome,
            agent_core::transcript::Outcome::Finished { .. }
        ));
    }

    #[test]
    fn unrecorded_launch_resumes_newest_unclaimed_session_for_workdir() {
        let temp = tempfile::tempdir().expect("temp dir");
        let work = temp.path().join("repo");
        std::fs::create_dir_all(&work).expect("work");
        let work_canon = work.canonicalize().expect("canon");
        let oc = OpenCode::with_dirs(
            temp.path().join("opencode"),
            "opencode".into(),
            OpenCodeSettings::default(),
        );
        create_db(
            &oc.db_path(),
            &format!(
                "CREATE TABLE session_v2 (id text PRIMARY KEY, parent_id text, directory text NOT NULL, time_updated integer NOT NULL, time_archived integer); \
                 INSERT INTO session_v2 VALUES ('ses_old', NULL, '{}', 1000, NULL); \
                 INSERT INTO session_v2 VALUES ('ses_new', NULL, '{}', 2000, NULL); \
                 INSERT INTO session_v2 VALUES ('ses_child', 'ses_new', '{}', 3000, NULL); \
                 INSERT INTO session_v2 VALUES ('ses_arch', NULL, '{}', 4000, 4000);",
                work_canon.display(),
                work_canon.display(),
                work_canon.display(),
                work_canon.display(),
            ),
        );
        let new_id = SafeId::parse("ses_new").expect("safe");
        let old_id = SafeId::parse("ses_old").expect("safe");
        assert_eq!(
            oc.newest_unclaimed(&work_canon, &BTreeSet::new()),
            Some(new_id.clone())
        );
        let mut others = BTreeSet::new();
        others.insert(TranscriptRef::new(
            oc.session_ref(&new_id).to_string_lossy(),
        ));
        assert_eq!(oc.newest_unclaimed(&work_canon, &others), Some(old_id));
    }

    #[test]
    fn a_session_is_gone_without_a_database_and_kept_when_that_cannot_be_read() {
        let temp = tempfile::tempdir().expect("temp dir");
        let oc = OpenCode::with_dirs(
            temp.path().to_path_buf(),
            "opencode".into(),
            OpenCodeSettings::default(),
        );
        let id = SafeId::parse("ses_main").expect("safe");
        assert!(!oc.may_have(&id));
        std::fs::write(oc.db_path(), "not a database").expect("writes");
        assert!(oc.may_have(&id));
    }

    #[test]
    fn a_plugin_being_read_stays_whole_when_it_is_written_again() {
        let temp = tempfile::tempdir().expect("temp dir");
        let oc = OpenCode::with_dirs(
            temp.path().join("opencode"),
            "opencode".into(),
            OpenCodeSettings::default(),
        );
        let report = Path::new("/bin/agent");
        let id = SafeId::parse("ses_main").expect("safe");
        let write = |session| {
            oc.write_plugin_dir(temp.path(), report, session, &id)
                .expect("writes")
        };
        let file = write("first").join("index.js");
        let reading = std::fs::File::open(&file).expect("opens");
        write("second");
        assert_eq!(
            io::read_to_string(reading).expect("reads"),
            plugin_js(report, "first", "ses_main", &[])
        );
        assert_eq!(
            std::fs::read_to_string(&file).expect("reads"),
            plugin_js(report, "second", "ses_main", &[])
        );
    }
}
