use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io::{self, BufRead, Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use agent_core::activity::{
    About, AgentId, Background, CommandLine, CommandListing, Common, Current, Input, ListedCommand,
    MainEvent, Reported, Standing, SubagentEvent, Talk, TaskId, ToolId, TranscriptRef,
};
use agent_core::config::HarnessTables;
use agent_core::conversation::OwnConversation;
use agent_core::names::{GivenTitle, Prompt};
use agent_core::ports::{
    ActivityDetail, CommandOutput, Harness, HarnessError, HarnessIcon, HarnessId, Harnesses,
    LaunchCtx, Launching, Log, Lookup, Maker, Outcome, PendingPrompt, Probe, ReadTo, Seen,
    TitleRead, TranscriptStamp, UsersWords, ends_with_report,
};
use agent_core::process::{LaunchSpec, quiet};
use serde::Deserialize;

use crate::agy::{Agy, AgySettings, AgySettingsError, agy_id};
use crate::background::{Found, JobId, ProcStart, Survivor};
use crate::conversation::{Chains, Conversation, SessionId};
use crate::grok::{Grok, GrokSettings, GrokSettingsError, grok_id};
use crate::opencode::{OpenCode, OpenCodeSettings, OpenCodeSettingsError, opencode_id};
use crate::output::{Located, Locations, OUTPUT_BYTES, OutputFile, Refusal, TaskFiles};
use crate::settings::{ClaudeSettings, SettingsError};
use crate::stopping::{Patience, Processes};

mod activity;
mod agy;
mod background;
mod conversation;
#[cfg(test)]
mod fixtures;
mod grok;
mod opencode;
mod output;
mod settings;
mod shared;
mod stopping;
mod transcript;

pub use background::is_background;

const ASK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const STOP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
const PS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// The hook events that move an agent's state. Notification only matters
/// for questions: permission prompts arrive as `PermissionRequest` with more
/// detail, and `idle_prompt` fires while background work still runs.
const HOOKS: &[(&str, Option<&str>)] = &[
    ("SessionStart", None),
    ("UserPromptSubmit", None),
    ("PreToolUse", None),
    ("PostToolUse", None),
    ("PostToolUseFailure", None),
    ("PermissionRequest", None),
    ("PermissionDenied", None),
    ("Notification", Some("elicitation_dialog")),
    ("SubagentStart", None),
    ("SubagentStop", None),
    ("Stop", None),
    ("StopFailure", None),
    ("SessionEnd", None),
];
/// How much of a tool's target or a message the TUI keeps.
const SNIPPET: usize = 160;
/// How much of a prompt or an agent's last message the TUI keeps, whole
/// lines and all, for [0] to show it in full.
const LONG: usize = 8000;
/// How much of the end of a subagent's transcript is read for its log, and
/// the most it widens to when that holds no whole record.
const TAIL_BYTES: u64 = 1024 * 1024;
const TAIL_BYTES_MAX: u64 = 8 * 1024 * 1024;
/// How much of its start is read for the prompt.
const HEAD_BYTES: u64 = 256 * 1024;

/// Variables an agent inherits when spawned from inside another Claude Code
/// session. They make Claude treat it as a child and stop writing its
/// transcript, which breaks resuming.
const INHERITED_SESSION_ENV: &[&str] = &[
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDECODE",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_PID",
    "CLAUDE_EFFORT",
];

/// Moves Claude Code's temporary root, `claude-<uid>/` with each session's
/// background command output, images and scratchpad, from `/tmp`. Only the
/// environment Claude Code starts in moves it, not `--settings`.
/// <https://code.claude.com/docs/en/env-vars>
const TEMP_ROOT_ENV: &str = "CLAUDE_CODE_TMPDIR";

/// Beside `claude-<uid>/` in the temporary root, seen under the scratch
/// directories of agents on Claude Code 2.1. The last is its security plugin's.
const OWN_TEMP: [&str; 4] = [
    "cc-socks",
    "cc-daemon",
    "claude-host",
    "claude-security-guidance",
];

/// `claude` of `claude-501`, for user 501.
fn for_user<'a>(name: &'a str, uid: &str) -> Option<&'a str> {
    name.strip_suffix(uid)?.strip_suffix('-')
}

fn is_session_uuid(name: &str) -> bool {
    uuid::Uuid::try_parse(name).is_ok_and(|id| id.hyphenated().to_string() == name)
}

/// Who made what is at `inside` a temporary root of the user `uid`:
///
/// ```text
/// cc-socks/  claude-host-<uid>/  claude-security-guidance-<uid>/
/// claude-<uid>/bash-edit-diff/
/// claude-<uid>/-<project>/<session uuid>/{started,tasks,images}
/// claude-<uid>/-<project>/<session uuid>/scratchpad/    the agent writes here
/// claude-<uid>/s/<12 digits>/scratchpad/                and here
/// ```
fn made_in_temp_root(inside: &Path, uid: &str) -> Maker {
    let parts: Vec<Cow<'_, str>> = inside.iter().map(OsStr::to_string_lossy).collect();
    let parts: Vec<&str> = parts.iter().map(AsRef::as_ref).collect();
    let own = match parts.as_slice() {
        [top, rest @ ..] if for_user(top, uid) == Some("claude") => match rest {
            ["bash-edit-diff", ..] => true,
            [project, session, "started" | "tasks" | "images", ..] => {
                project.starts_with('-') && is_session_uuid(session)
            }
            [file] => file.starts_with("cache-break-state-") || file.starts_with("fswatch-probe-"),
            _ => false,
        },
        [top, ..] => OWN_TEMP.contains(&for_user(top, uid).unwrap_or(top)),
        [] => false,
    };
    if own { Maker::Harness } else { Maker::Agent }
}

pub struct Claude {
    id: HarnessId,
    /// The `claude` executable: `$AGENT_CLAUDE` (see [`agent_core::command::variable`]), or `claude` on the PATH.
    program: Arc<OsString>,
    projects: PathBuf,
    /// Where Claude Code registers its live sessions, one JSON per process.
    sessions: PathBuf,
    /// Claude Code's temporary root when nothing moves it, holding a
    /// directory per user with background commands' output. Claude Code
    /// uses `/tmp`. An agent launched with a scratch directory has its
    /// temporary root there instead (see [`TEMP_ROOT_ENV`]), so this is
    /// where agents launched without one, or before scratch directories,
    /// keep theirs.
    tasks: PathBuf,
    outputs: Locations,
    task_files: TaskFiles,
    settings: ClaudeSettings,
    chains: Chains,
    processes: Arc<dyn Processes>,
}

impl Claude {
    pub fn new(home: &Path, settings: ClaudeSettings) -> Self {
        Self {
            settings,
            ..Self::with_program(
                home,
                std::env::var_os(agent_core::command::variable("CLAUDE"))
                    .unwrap_or_else(|| "claude".into()),
            )
        }
    }

    fn with_program(home: &Path, program: OsString) -> Self {
        let program = Arc::new(program);
        Self {
            id: claude_id(),
            program: Arc::clone(&program),
            projects: home.join(".claude/projects"),
            sessions: home.join(".claude/sessions"),
            tasks: PathBuf::from("/tmp"),
            outputs: Locations::default(),
            task_files: TaskFiles::default(),
            settings: ClaudeSettings::default(),
            chains: Chains::default(),
            processes: Arc::new(Machine { program }),
        }
    }

    /// A one-off `claude` invocation, outside any session this process is
    /// itself running in.
    fn command(&self) -> std::process::Command {
        command(&self.program)
    }

    /// The background session running `conversation`, if any. Registry
    /// entries of its sessions that can't be read are added to `notes`,
    /// since the worker may be among them. A process still in its terminal
    /// isn't one to attach to or stop.
    fn in_background(
        &self,
        conversation: &Conversation,
        workdir: &Path,
        notes: &mut Vec<String>,
    ) -> Result<Option<Joinable>, HarnessError> {
        let search = background::find(&self.sessions, conversation, Some(workdir))?;
        if !search.unreadable.is_empty() {
            notes.push(unreadable_registry(&search.unreadable));
        }
        Ok(match search.found {
            Some(Found::Attachable(survivor)) => Some(Joinable::Attach(survivor)),
            Some(Found::Unaddressable { pid, why }) => Some(Joinable::Unaddressable { pid, why }),
            Some(Found::Pending(_) | Found::Elsewhere) | None => None,
        })
    }

    /// Where Claude Code may keep the output of an agent with the scratch
    /// directory `scratch`: there first, then its default root.
    fn temp_roots<'a>(&'a self, scratch: Option<&'a Path>) -> Vec<&'a Path> {
        scratch.into_iter().chain([self.tasks.as_path()]).collect()
    }

    /// Where a session of `workdir`'s project has the output file of `task`,
    /// if one does. A task id is unique to a command, and Claude Code names
    /// its task directory after the session its process started under, which
    /// a `/clear` or a resume leaves behind, so this finds what no transcript
    /// of the conversation's chain names. A project that can't be listed has
    /// no such file as far as this can say.
    fn task_output_in_project(
        &self,
        workdir: &Path,
        roots: &[&Path],
        task: &TaskId,
    ) -> Option<PathBuf> {
        let project = self.project_dir(workdir);
        let slug = project.file_name()?;
        self.task_files
            .of(roots, nix::unistd::getuid(), slug, task)
            .ok()
            .flatten()
    }

    /// What the agent's transcript and its subagents' say of where `task`
    /// writes.
    fn output_named_by_transcripts(
        &self,
        workdir: &Path,
        own: &OwnConversation,
        task: &TaskId,
    ) -> io::Result<Located> {
        match self.activity_file(workdir, own)? {
            Some(transcript) => self.outputs.of(&transcript, task),
            None => Ok(Located::Nowhere),
        }
    }

    /// Claude Code stores transcripts under the working directory with every
    /// non-alphanumeric character replaced by `-`. The directory is named
    /// from `workdir` resolved through links when it can be, which is how
    /// the transcripts of the agents seen so far are named. Claude Code's rule
    /// for a path reached through a link, or one too long to be a directory
    /// name, is not verified.
    fn project_dir(&self, workdir: &Path) -> PathBuf {
        let workdir = workdir
            .canonicalize()
            .unwrap_or_else(|_| workdir.to_path_buf());
        let slug: String = workdir
            .to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        self.projects.join(slug)
    }

    /// Transcripts under `workdir`'s project dir.
    fn transcripts(&self, workdir: &Path) -> io::Result<Vec<(PathBuf, std::fs::Metadata)>> {
        let entries = match std::fs::read_dir(self.project_dir(workdir)) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut found = Vec::new();
        for entry in entries {
            let path = entry?.path();
            if is_transcript(&path) {
                let meta = std::fs::metadata(&path)?;
                found.push((path, meta));
            }
        }
        Ok(found)
    }

    /// The transcript of subagent `id` in any of `workdir`'s sessions.
    fn subagent_file(
        &self,
        workdir: &Path,
        own: &OwnConversation,
        id: &AgentId,
    ) -> io::Result<Option<PathBuf>> {
        let id = id.as_str();
        if id.is_empty()
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Ok(None);
        }
        let mut projects = BTreeSet::from([self.project_dir(workdir)]);
        // Those of an agent whose folder was moved stay where they were.
        if let OwnConversation::Last {
            current, earlier, ..
        } = own
        {
            let transcripts = std::iter::once(&current.current.at).chain(earlier.keys());
            let dirs = transcripts.filter_map(|at| at.path().parent());
            projects.extend(dirs.filter(|dir| self.is_project(dir)).map(PathBuf::from));
        }
        let mut newest: Option<(SystemTime, PathBuf)> = None;
        for project in projects {
            let entries = match std::fs::read_dir(project) {
                Ok(entries) => entries,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            for entry in entries {
                let candidate = entry?
                    .path()
                    .join("subagents")
                    .join(format!("agent-{id}.jsonl"));
                let Ok(modified) = std::fs::metadata(&candidate).and_then(|m| m.modified()) else {
                    continue;
                };
                if newest.as_ref().is_none_or(|(at, _)| modified > *at) {
                    newest = Some((modified, candidate));
                }
            }
        }
        Ok(newest.map(|(_, path)| path))
    }

    /// The conversation the transcript `at` names belongs to, followed to
    /// where it has moved on to, whether or not that transcript was ever
    /// written. `None` when it isn't one under the projects directory. Its
    /// directory stays spelled as `at` has it, so what a launch reports is
    /// what the hooks will.
    fn kept(&self, at: &TranscriptRef) -> io::Result<Option<Kept>> {
        let path = at.path();
        let Some(id) = session_of(path).filter(|_| is_transcript(path)) else {
            return Ok(None);
        };
        let Some(dir) = path.parent().filter(|dir| self.is_project(dir)) else {
            return Ok(None);
        };
        Ok(Some(Kept {
            dir: dir.to_path_buf(),
            conversation: self.chains.of(dir, id)?,
        }))
    }

    /// Whether `dir` is under the projects directory, or will be: Claude Code
    /// makes a project's with the first transcript in it.
    fn is_project(&self, dir: &Path) -> bool {
        match resolved_inside(&self.projects, dir) {
            Ok(found) => found.is_some(),
            Err(_) => {
                dir.parent() == Some(&self.projects) && dir.file_name().is_some() && !dir.exists()
            }
        }
    }

    /// `path` resolved, if it is a transcript file under the projects
    /// directory.
    fn transcript_file(&self, path: &Path) -> Option<PathBuf> {
        let (path, _) = resolved_inside(&self.projects, path).ok().flatten()?;
        (is_transcript(&path) && path.is_file()).then_some(path)
    }

    /// The transcript of the agent's own conversation, if it has been written.
    fn activity_file(&self, workdir: &Path, own: &OwnConversation) -> io::Result<Option<PathBuf>> {
        let kept = self.own(Some(workdir), own)?;
        Ok(kept.and_then(|kept| self.transcript_file(&kept.transcript())))
    }

    /// The agent's own conversation. One that isn't known can only be guessed
    /// from what is in `workdir`.
    fn own(&self, workdir: Option<&Path>, own: &OwnConversation) -> io::Result<Option<Kept>> {
        match own {
            OwnConversation::NotYet { .. } => Ok(None),
            OwnConversation::Last {
                current, earlier, ..
            } => self.last(&current.current.at, earlier),
            OwnConversation::Unrecorded { others, .. } => match workdir {
                Some(workdir) => self.newest_unclaimed(workdir, others),
                None => Ok(None),
            },
        }
    }

    /// The conversation at `at`. A fork made to run in the background reports
    /// its own transcript before it has any messages, and nothing in there
    /// says where it came from. The transcript the agent was in before does.
    fn last(
        &self,
        at: &TranscriptRef,
        earlier: &BTreeMap<TranscriptRef, SystemTime>,
    ) -> io::Result<Option<Kept>> {
        let Some(kept) = self.kept(at)? else {
            return Ok(None);
        };
        if kept.has_messages()? {
            return Ok(Some(kept));
        }
        for before in earlier.keys() {
            if let Some(origin) = self.kept(before)?
                && kept
                    .conversation
                    .ids()
                    .all(|id| origin.conversation.holds(id))
                && origin.has_messages()?
            {
                return Ok(Some(origin));
            }
        }
        Ok(Some(kept))
    }

    /// The newest conversation in `workdir`'s project that the user has
    /// spoken in and that isn't one of `others`, followed to where it has
    /// moved on to. A guess, for an agent launched before its conversation was
    /// recorded.
    fn newest_unclaimed(
        &self,
        workdir: &Path,
        others: &BTreeSet<TranscriptRef>,
    ) -> io::Result<Option<Kept>> {
        for found in self.unclaimed(workdir, others)? {
            let (_, path, kept) = found?;
            if has_user_prompt(&path)? {
                return Ok(Some(kept));
            }
        }
        Ok(None)
    }

    /// The transcripts in `workdir`'s project that aren't of one of `others`,
    /// the last written first, and the conversation each belongs to. One last
    /// written before the worktree was created belongs to a previous agent that
    /// used the same name.
    fn unclaimed(
        &self,
        workdir: &Path,
        others: &BTreeSet<TranscriptRef>,
    ) -> io::Result<impl Iterator<Item = io::Result<(SystemTime, PathBuf, Kept)>>> {
        let workdir = workdir.canonicalize()?;
        let born = std::fs::metadata(&workdir)?
            .created()
            .unwrap_or(SystemTime::UNIX_EPOCH);
        let mut recent: Vec<(SystemTime, PathBuf)> = self
            .transcripts(&workdir)?
            .into_iter()
            .map(|(path, meta)| Ok((meta.modified()?, path)))
            .collect::<io::Result<_>>()?;
        recent.retain(|(modified, _)| *modified >= born);
        recent.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
        let claimed = self.kept_all(others)?;
        let dir = self.project_dir(&workdir);
        Ok(recent.into_iter().filter_map(move |(modified, path)| {
            let conversation = match self.chains.of(&dir, session_of(&path)?) {
                Ok(conversation) => conversation,
                Err(e) => return Some(Err(e)),
            };
            let theirs = claimed.iter().any(|theirs| theirs.shares(&conversation));
            let dir = dir.clone();
            (!theirs).then_some(Ok((modified, path, Kept { dir, conversation })))
        }))
    }

    fn kept_all<'a>(
        &self,
        transcripts: impl IntoIterator<Item = &'a TranscriptRef>,
    ) -> io::Result<Vec<Kept>> {
        transcripts
            .into_iter()
            .filter_map(|at| self.kept(at).transpose())
            .collect()
    }

    /// When a conversation the agent has been in since `since` was last
    /// written to. Another agent can have gone on in one it left before that.
    fn last_written(
        &self,
        workdir: &Path,
        own: &OwnConversation,
        since: SystemTime,
    ) -> io::Result<Option<SystemTime>> {
        match own {
            OwnConversation::NotYet { .. } => Ok(None),
            OwnConversation::Last {
                current, earlier, ..
            } => {
                let been_in = earlier
                    .iter()
                    .filter(|(_, left)| **left >= since)
                    .map(|(at, _)| at);
                Ok(self
                    .kept_all(been_in.chain([&current.current.at]))?
                    .iter()
                    .flat_map(Kept::transcripts)
                    .filter_map(|path| std::fs::metadata(path).and_then(|m| m.modified()).ok())
                    .max())
            }
            OwnConversation::Unrecorded { others, .. } => {
                let newest = self.unclaimed(workdir, others)?.next().transpose()?;
                Ok(newest.map(|(modified, ..)| modified))
            }
        }
    }

    /// What a launch in `workdir` has to go on from. `kept` is where `own` was
    /// found.
    fn left_of(
        &self,
        workdir: &Path,
        own: &OwnConversation,
        kept: Option<Kept>,
    ) -> io::Result<Left> {
        let current = match own {
            OwnConversation::NotYet { .. } | OwnConversation::Unrecorded { .. } => None,
            OwnConversation::Last { current, .. } => Some(&current.current),
        };
        Ok(match (kept, current) {
            (Some(kept), _) if kept.has_messages()? => Left::Messages(kept),
            (_, None) => Left::Nothing,
            (Some(kept), Some(current)) if current.talk == Talk::Unspoken => {
                let id = kept.conversation.resumable().clone();
                if id.transcript_in(&self.project_dir(workdir)).exists() {
                    Left::Nothing
                } else {
                    Left::Unused(id)
                }
            }
            (_, Some(current)) => Left::Lost(current.at.clone()),
        })
    }
}

/// What is left of an agent's own conversation when it is launched again.
enum Left {
    Messages(Kept),
    /// Nothing was ever said in it, so its id is still free to start with.
    Unused(SessionId),
    /// There was none, or nothing was said in it and its id is taken.
    Nothing,
    /// It was spoken in and its messages are gone, or its transcript isn't one
    /// under the projects directory.
    Lost(TranscriptRef),
}

/// A conversation and the project directory its transcripts are in.
struct Kept {
    dir: PathBuf,
    conversation: Conversation,
}

impl Kept {
    /// Where its messages are, or will be.
    fn transcript(&self) -> PathBuf {
        self.conversation.transcript_in(&self.dir)
    }

    fn transcripts(&self) -> impl Iterator<Item = PathBuf> {
        self.conversation
            .ids()
            .map(|id| id.transcript_in(&self.dir))
    }

    fn has_messages(&self) -> io::Result<bool> {
        self.conversation.resumable().has_messages_in(&self.dir)
    }

    fn current(&self) -> io::Result<Current> {
        Ok(Current {
            at: transcript_ref(&self.transcript()),
            talk: if self.has_messages()? {
                Talk::Spoken
            } else {
                Talk::Unspoken
            },
        })
    }

    fn shares(&self, other: &Conversation) -> bool {
        self.conversation.ids().any(|id| other.holds(id))
    }
}

fn is_transcript(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "jsonl")
}

fn transcript_ref(path: &Path) -> TranscriptRef {
    TranscriptRef::new(path.to_string_lossy())
}

fn command(program: &OsStr) -> std::process::Command {
    let mut cmd = quiet(program);
    for key in INHERITED_SESSION_ENV {
        cmd.env_remove(key);
    }
    cmd
}

fn stop_command(program: &OsStr, job: &JobId) -> std::process::Command {
    let mut cmd = command(program);
    cmd.args(["stop", job.as_str()]);
    cmd
}

fn term_command(pid: agent_core::activity::Pid) -> std::process::Command {
    let mut cmd = quiet("kill");
    cmd.args(["-TERM", &pid.get().to_string()]);
    cmd
}

/// A background session a launch can do something about.
enum Joinable {
    Attach(Survivor),
    Unaddressable {
        pid: agent_core::activity::Pid,
        why: background::Unaddressed,
    },
}

fn unreadable_registry(files: &[PathBuf]) -> String {
    let files: Vec<_> = files.iter().map(|p| p.display().to_string()).collect();
    format!(
        "can't read Claude's registry entries {}, so a running background session may be missed",
        files.join(", ")
    )
}

fn session_of(transcript: &Path) -> Option<SessionId> {
    transcript
        .file_stem()
        .and_then(|stem| stem.to_str())
        .and_then(SessionId::parse)
}

/// The real processes: `claude stop`, `ps` and `kill`.
struct Machine {
    program: Arc<OsString>,
}

impl Processes for Machine {
    fn started(&self, pid: agent_core::activity::Pid) -> Option<ProcStart> {
        ProcStart::of(pid)
    }

    fn stop_job(&self, job: &JobId) -> io::Result<()> {
        let mut cmd = stop_command(&self.program, job);
        let out =
            agent_core::process::output_within(&mut cmd, STOP_TIMEOUT).map_err(io::Error::other)?;
        if out.status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "{}: {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            )))
        }
    }

    fn terminate(&self, pid: agent_core::activity::Pid) -> io::Result<()> {
        let mut cmd = term_command(pid);
        let out =
            agent_core::process::output_within(&mut cmd, PS_TIMEOUT).map_err(io::Error::other)?;
        if out.status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "kill: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )))
        }
    }
}

/// Stops one background session through `claude stop`, then SIGTERM.
struct ClaudeStop {
    processes: Arc<dyn Processes>,
    survivor: Survivor,
}

impl agent_core::ports::Stop for ClaudeStop {
    fn stop(self: Box<Self>) -> Result<(), HarnessError> {
        stopping::stop(
            self.processes.as_ref(),
            &self.survivor,
            Patience::STOP,
            Patience::TERM,
        )
    }
}

impl Harness for Claude {
    fn id(&self) -> &HarnessId {
        &self.id
    }

    fn label(&self) -> &'static str {
        "Claude Code"
    }

    fn tag(&self) -> agent_core::ports::HarnessTag {
        agent_core::ports::HarnessTag::new(*b"cld")
    }

    fn icon(&self) -> Option<HarnessIcon> {
        const ACTIVE: &[u8] = include_bytes!("../icons/claude.png");
        const DIM: &[u8] = include_bytes!("../icons/claude_dim.png");
        Some(HarnessIcon {
            dark_active: ACTIVE,
            dark_dim: DIM,
            light_active: ACTIVE,
            light_dim: DIM,
        })
    }

    fn new_repo_notice(&self) -> Option<&'static str> {
        Some("Claude Code will ask you to trust the new folder")
    }

    fn maker(&self, inside: &Path) -> Maker {
        made_in_temp_root(inside, &nix::unistd::getuid().to_string())
    }

    fn program(&self) -> &OsStr {
        &self.program
    }

    fn launch(&self, ctx: &LaunchCtx<'_>) -> Result<Launching, HarnessError> {
        let workdir = ctx.workdir.canonicalize().map_err(|source| HarnessError {
            context: format!("resolving {}", ctx.workdir.display()),
            source,
        })?;
        let looking = |source| HarnessError {
            context: "looking for a conversation to resume".into(),
            source,
        };
        let own = self
            .own(Some(&workdir), ctx.conversation)
            .map_err(looking)?;

        let mut notes = Vec::new();
        if let Some(own) = &own
            && let Some(found) = self.in_background(&own.conversation, &workdir, &mut notes)?
        {
            let survivor = match found {
                Joinable::Attach(survivor) => survivor,
                Joinable::Unaddressable { pid, why } => {
                    return Err(HarnessError {
                        context: format!(
                            "the background session of this conversation (pid {}) has {why} in Claude's registry, so it can't be attached or stopped",
                            pid.get()
                        ),
                        source: io::Error::other("unaddressable background session"),
                    });
                }
            };
            match ctx.bootstrap {
                // Joining keeps everything the session had, hooks
                // included, since this harness launched it.
                None => {
                    let spec = LaunchSpec::new(self.program.as_os_str())
                        .cwd(&workdir)
                        .env_remove(INHERITED_SESSION_ENV.iter().copied())
                        .args(["attach", survivor.job.as_str()])
                        .untraced();
                    return Ok(Launching::new(
                        notes.into_iter().fold(spec, LaunchSpec::noting),
                        own.current().map_err(looking)?,
                    ));
                }
                Some(_) => stopping::stop(
                    self.processes.as_ref(),
                    &survivor,
                    Patience::STOP,
                    Patience::TERM,
                )?,
            }
        }

        let left = self
            .left_of(&workdir, ctx.conversation, own)
            .map_err(looking)?;
        let new = |id| Kept {
            dir: self.project_dir(&workdir),
            conversation: Conversation::starting_at(id),
        };
        let (flag, opens) = match left {
            Left::Messages(kept) => ("--resume", kept),
            Left::Unused(id) => ("--session-id", new(id)),
            Left::Nothing => ("--session-id", new(SessionId::unused())),
            Left::Lost(at) => {
                notes.push(format!(
                    "{}: its conversation at {} can't be resumed, so it starts a new one",
                    ctx.session,
                    at.as_str()
                ));
                ("--session-id", new(SessionId::unused()))
            }
        };

        let mut spec = LaunchSpec::new(self.program.as_os_str())
            .cwd(&workdir)
            .env_remove(INHERITED_SESSION_ENV.iter().copied())
            .env("CLAUDE_CODE_FORCE_SESSION_PERSISTENCE", "1");
        if let Some(scratch) = ctx.scratch {
            spec = spec.env(TEMP_ROOT_ENV, scratch);
        }
        if let Some(mode) = &self.settings.permission_mode {
            spec = spec.args(["--permission-mode", mode.as_str()]);
        }
        if let Some(model) = ctx.model {
            spec = spec.args(["--model", model.as_str()]);
        }
        let dirs: Vec<PathBuf> = self
            .settings
            .add_dirs
            .iter()
            .cloned()
            .chain(ctx.scratch.map(Path::to_path_buf))
            .collect();
        spec = spec
            .arg("--settings")
            .arg(launch_settings(ctx.report, ctx.session.as_str(), &dirs))
            .args([flag, opens.conversation.resumable().as_str()]);
        let spec = notes.into_iter().fold(spec, LaunchSpec::noting);
        let spec = match ctx.bootstrap {
            Some(prompt) => spec.arg("--").arg(prompt.as_str()),
            None => spec,
        };
        Ok(Launching::new(spec, opens.current().map_err(looking)?))
    }

    fn survivor(
        &self,
        workdir: Option<&Path>,
        own: &OwnConversation,
    ) -> Result<Lookup, HarnessError> {
        let read = |source| HarnessError {
            context: "looking for the conversation's background session".into(),
            source,
        };
        let workdir = match workdir.map(Path::canonicalize) {
            Some(Ok(workdir)) => Some(workdir),
            Some(Err(e)) if e.kind() != io::ErrorKind::NotFound => return Err(read(e)),
            Some(Err(_)) | None => None,
        };
        let Some(own) = self.own(workdir.as_deref(), own).map_err(read)? else {
            return Ok(Lookup::Gone);
        };
        let search = background::find(&self.sessions, &own.conversation, workdir.as_deref())?;
        match search.found {
            Some(Found::Attachable(survivor)) => {
                Ok(Lookup::Survivor(agent_core::ports::Survivor::new(
                    survivor.state,
                    Box::new(ClaudeStop {
                        processes: Arc::clone(&self.processes),
                        survivor,
                    }),
                )))
            }
            Some(Found::Pending(state)) => Ok(Lookup::NotYet(state)),
            Some(Found::Elsewhere) => Ok(Lookup::Elsewhere),
            Some(Found::Unaddressable { pid, why }) => Err(HarnessError {
                context: format!(
                    "the background session of this conversation (pid {}) has {why} in Claude's registry, so it can't be stopped",
                    pid.get()
                ),
                source: io::Error::other("unaddressable background session"),
            }),
            None if search.unreadable.is_empty() => Ok(Lookup::Gone),
            None => Err(HarnessError {
                context: "reading Claude's session registry".into(),
                source: io::Error::other(unreadable_registry(&search.unreadable)),
            }),
        }
    }

    /// Claude Code resumes a session in another directory where its transcript
    /// is, but its `SessionStart` names one in the project of the new
    /// directory, which it never writes.
    fn event(&self, payload: &str, known: &[&TranscriptRef]) -> Option<Reported> {
        let mut reported = claude_event(payload)?.interrupted_in_transcript();
        if let Some(said) = &mut reported.conversation
            && !said.at.path().exists()
        {
            let session = session_of(said.at.path());
            let mut known = known.iter();
            if let Some(at) = known.find(|at| session_of(at.path()) == session) {
                said.at = (*at).clone();
            }
        }
        Some(reported)
    }

    fn continued(&self, from: &TranscriptRef, to: &TranscriptRef) -> bool {
        let Some(to) = session_of(to.path()) else {
            return false;
        };
        self.kept(from)
            .is_ok_and(|found| found.is_some_and(|kept| kept.conversation.holds(&to)))
    }

    fn acknowledged(
        &self,
        workdir: &Path,
        own: &OwnConversation,
        pending: &PendingPrompt,
    ) -> Result<Option<Seen>, HarnessError> {
        let context = || format!("reading transcripts for {}", workdir.display());
        let workdir = workdir.canonicalize().map_err(|source| HarnessError {
            context: context(),
            source,
        })?;
        let latest = self
            .last_written(&workdir, own, pending.since)
            .map_err(|source| HarnessError {
                context: context(),
                source,
            })?;
        Ok(latest.filter(|m| *m >= pending.since).map(Seen::at))
    }

    /// `claude -p` with the quick model: print one answer and exit.
    fn ask(&self, question: &Prompt) -> Result<Option<String>, HarnessError> {
        let mut cmd = self.command();
        cmd.args(["-p", "--model", self.settings.quick_model.as_str()])
            .arg(question.as_str());
        let out = agent_core::process::output_within(&mut cmd, ASK_TIMEOUT).map_err(|e| {
            HarnessError {
                context: "asking claude".into(),
                source: io::Error::other(e),
            }
        })?;
        Ok(out
            .status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned()))
    }

    /// Claude Code writes each subagent's transcript beside the session's,
    /// in `<session>/subagents/agent-<id>.jsonl`. The hooks name the
    /// subagent but not the session, so the project's sessions are searched.
    fn subagent(
        &self,
        workdir: &Path,
        own: &OwnConversation,
        id: &AgentId,
    ) -> Result<Option<Log>, HarnessError> {
        let workdir = workdir
            .canonicalize()
            .unwrap_or_else(|_| workdir.to_path_buf());
        let context = || format!("reading the transcript of subagent {}", id.as_str());
        let Some(file) = self
            .subagent_file(&workdir, own, id)
            .map_err(|source| HarnessError {
                context: context(),
                source,
            })?
        else {
            return Ok(None);
        };
        read_subagent(&file)
            .map(Some)
            .map_err(|source| HarnessError {
                context: context(),
                source,
            })
    }

    fn activity_detail(
        &self,
        workdir: &Path,
        own: &OwnConversation,
    ) -> Result<Option<ActivityDetail>, HarnessError> {
        let context = |source| HarnessError {
            context: "reading the transcript of the current activity".into(),
            source,
        };
        let Some(file) = self.activity_file(workdir, own).map_err(context)? else {
            return Ok(None);
        };
        activity::read(&file).map_err(context)
    }

    fn conversation(
        &self,
        workdir: &Path,
        own: &OwnConversation,
    ) -> Result<Option<agent_core::ports::ConversationHistory>, HarnessError> {
        let context = |source| HarnessError {
            context: "reading the conversation transcript".into(),
            source,
        };
        let Some(file) = self.activity_file(workdir, own).map_err(context)? else {
            return Ok(None);
        };
        activity::read_conversation(&file).map_err(context)
    }

    fn command_output(
        &self,
        workdir: &Path,
        scratch: Option<&Path>,
        own: &OwnConversation,
        task: &TaskId,
    ) -> Result<CommandOutput, HarnessError> {
        let context = |source| HarnessError {
            context: format!("reading the output of command {}", task.as_str()),
            source,
        };
        let me = nix::unistd::getuid();
        let roots = self.temp_roots(scratch);
        let named = self.task_output_in_project(workdir, &roots, task);
        let refused = match named
            .as_deref()
            .map(|path| OutputFile::open_under(&roots, path, task, me))
        {
            Some(Ok(file)) => return file.tail(OUTPUT_BYTES).map_err(context),
            Some(Err(refusal)) => {
                if let Some(slug) = self.project_dir(workdir).file_name() {
                    self.task_files.forget(slug, task);
                }
                Some(refusal)
            }
            None => None,
        };
        let claimed = match self.output_named_by_transcripts(workdir, own, task) {
            Ok(Located::At(claimed)) => claimed,
            Ok(Located::Nowhere) => {
                return match refused {
                    Some(Refusal::Gone) | None => Ok(CommandOutput::Unlocated),
                    Some(refusal) => Err(context(io::Error::other(refusal.to_string()))),
                };
            }
            Ok(Located::Searching) => return Ok(CommandOutput::Searching),
            Err(e) => return Err(context(e)),
        };
        let file = match OutputFile::open_under(&roots, &claimed, task, me) {
            Ok(file) => file,
            Err(Refusal::Gone) => return Ok(CommandOutput::Gone),
            Err(refusal) => return Err(context(io::Error::other(refusal.to_string()))),
        };
        file.tail(OUTPUT_BYTES).map_err(context)
    }

    fn probe(
        &self,
        at: &TranscriptRef,
        standing: &Standing,
        seen: Option<&TranscriptStamp>,
    ) -> Result<Probe, HarnessError> {
        let context = |source| HarnessError {
            context: "checking the transcript".into(),
            source,
        };
        let calls: BTreeSet<&ToolId> = standing.calls().collect();
        let kept = self.kept(at).map_err(context)?;
        let Some(path) = kept.and_then(|kept| self.transcript_file(&kept.transcript())) else {
            return Ok(Probe::NoTranscript);
        };
        let meta = std::fs::metadata(&path).map_err(context)?;
        let stamp = TranscriptStamp::new(meta.len(), meta.modified().ok());
        if seen == Some(&stamp) {
            return Ok(Probe::Unchanged);
        }
        let mut file = std::fs::File::open(&path).map_err(context)?;
        let mut window = PROBE_BYTES;
        loop {
            let tail = read_tail(&mut file, meta.len(), window, TAIL_BYTES).map_err(context)?;
            if transcript::unfinished(tail.text()) {
                return Ok(Probe::Unchanged);
            }
            let exhausted = tail.reaches_start() || window >= TAIL_BYTES;
            let last = transcript::last_conversational(tail.text())
                .map(|last| verdict(last, standing.after(), stamp.clone()));
            let seen = transcript::calls_seen(tail.text(), &calls);
            let found_all = seen.as_ref().is_some_and(|s| s.count() == calls.len());
            match (last, seen) {
                (Some(interrupted @ Probe::Interrupted(..)), _) => return Ok(interrupted),
                (_, Some(seen)) if found_all || exhausted => {
                    return Ok(Probe::Calls(stamp, seen));
                }
                (Some(last), None) if calls.is_empty() || exhausted => return Ok(last),
                (None, None) if tail.reaches_start() => return Ok(Probe::Older(stamp)),
                (None, None) if exhausted => return Ok(Probe::Unchanged),
                _ => window = (window * 4).min(TAIL_BYTES),
            }
        }
    }

    fn title(
        &self,
        at: &TranscriptRef,
        from: Option<&ReadTo>,
    ) -> Result<Option<TitleRead>, HarnessError> {
        let context = |source| HarnessError {
            context: "reading the conversation's title".into(),
            source,
        };
        let kept = self.kept(at).map_err(context)?;
        kept.and_then(|kept| self.transcript_file(&kept.transcript()))
            .map(|file| read_title(file, from).map_err(context))
            .transpose()
    }

    /// Bracketed paste keeps a multi-line prompt as one message. Enter submits it.
    fn submit(&self, prompt: &Prompt) -> Vec<u8> {
        shared::bracketed_paste(prompt)
    }

    /// Claude Code reads the clipboard's image itself on ctrl-v.
    fn paste_image(&self) -> Option<Vec<u8>> {
        Some(vec![0x16])
    }
}

fn claude_id() -> HarnessId {
    "claude".parse().expect("valid id")
}

/// Why the config's `[harness]` tables can't be used.
#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    #[error(transparent)]
    Claude(#[from] SettingsError),
    #[error(transparent)]
    Agy(#[from] AgySettingsError),
    #[error(transparent)]
    OpenCode(#[from] OpenCodeSettingsError),
    #[error(transparent)]
    Grok(#[from] GrokSettingsError),
    #[error("harness.{0} isn't a harness")]
    Unknown(HarnessId),
    #[error("harness.default: {0} isn't a harness")]
    UnknownDefault(HarnessId),
}

#[derive(Clone, Copy)]
enum Builtin {
    Claude,
    Agy,
    OpenCode,
    Grok,
}

pub struct Registry {
    claude: Claude,
    agy: Agy,
    opencode: OpenCode,
    grok: Grok,
    default: Builtin,
}

impl Registry {
    pub fn new(home: &Path, mut tables: HarnessTables) -> Result<Self, RegistryError> {
        let claude_id = claude_id();
        let agy_id = agy_id();
        let opencode_id = opencode_id();
        let grok_id = grok_id();
        let default = match tables.take_default() {
            None => Builtin::Claude,
            Some(id) if id == claude_id => Builtin::Claude,
            Some(id) if id == agy_id => Builtin::Agy,
            Some(id) if id == opencode_id => Builtin::OpenCode,
            Some(id) if id == grok_id => Builtin::Grok,
            Some(unknown) => return Err(RegistryError::UnknownDefault(unknown)),
        };
        let claude_settings = ClaudeSettings::parse(tables.take(&claude_id), home)?;
        let agy_settings = AgySettings::parse(tables.take(&agy_id), home)?;
        let opencode_settings = OpenCodeSettings::parse(tables.take(&opencode_id), home)?;
        let grok_settings = GrokSettings::parse(tables.take(&grok_id), home)?;
        if let Some(unknown) = tables.unclaimed() {
            return Err(RegistryError::Unknown(unknown.clone()));
        }
        Ok(Self {
            claude: Claude::new(home, claude_settings),
            agy: Agy::new(home, agy_settings),
            opencode: OpenCode::new(home, opencode_settings),
            grok: Grok::new(home, grok_settings),
            default,
        })
    }
}

impl Harnesses for Registry {
    fn get(&self, id: &HarnessId) -> Option<&dyn Harness> {
        self.all().into_iter().find(|h| h.id() == id)
    }

    fn default_harness(&self) -> &dyn Harness {
        match self.default {
            Builtin::Claude => &self.claude,
            Builtin::Agy => &self.agy,
            Builtin::OpenCode => &self.opencode,
            Builtin::Grok => &self.grok,
        }
    }

    fn all(&self) -> Vec<&dyn Harness> {
        vec![&self.claude, &self.agy, &self.opencode, &self.grok]
    }
}

/// What the newest conversational record says, if it is later than `after`.
fn verdict(last: transcript::Last, after: SystemTime, stamp: TranscriptStamp) -> Probe {
    match (last.beat, last.at) {
        (transcript::Beat::Interrupt, Some(at)) if at > after => Probe::Interrupted(stamp, at),
        (transcript::Beat::Work, Some(at)) if at > after => Probe::Going(stamp),
        _ => Probe::Older(stamp),
    }
}

/// How much of each transcript line is looked at. A record can hold a
/// whole file or tool result, and what is searched for comes first.
const LINE_PREFIX_BYTES: u64 = 64 * 1024;

/// The start of a line, and how it ended.
struct LinePrefix {
    text: Vec<u8>,
    /// The bytes of the whole line, with its line break.
    len: u64,
    ended: Ended,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ended {
    AtLineBreak,
    /// The file ended first, so it may still be being written.
    AtTheEnd,
}

/// The first `max` bytes of each line of `reader`, so a line of any length
/// costs at most that much memory.
struct LinePrefixes<R> {
    reader: R,
    max: u64,
}

impl<R: BufRead> LinePrefixes<R> {
    fn new(reader: R, max: u64) -> Self {
        Self { reader, max }
    }

    fn skip_rest_of_line(&mut self) -> io::Result<(u64, Ended)> {
        let mut skipped = 0;
        loop {
            let buf = self.reader.fill_buf()?;
            let end = buf.iter().position(|b| *b == b'\n').map(|at| at + 1);
            let used = end.unwrap_or(buf.len());
            self.reader.consume(used);
            skipped += used as u64;
            if end.is_some() {
                return Ok((skipped, Ended::AtLineBreak));
            }
            if used == 0 {
                return Ok((skipped, Ended::AtTheEnd));
            }
        }
    }

    fn read(&mut self) -> io::Result<LinePrefix> {
        let mut text = Vec::new();
        let read = (&mut self.reader)
            .take(self.max)
            .read_until(b'\n', &mut text)? as u64;
        let (skipped, ended) = if text.ends_with(b"\n") {
            (0, Ended::AtLineBreak)
        } else if read == self.max {
            self.skip_rest_of_line()?
        } else {
            (0, Ended::AtTheEnd)
        };
        Ok(LinePrefix {
            text,
            len: read + skipped,
            ended,
        })
    }
}

impl<R: BufRead> Iterator for LinePrefixes<R> {
    type Item = io::Result<LinePrefix>;

    fn next(&mut self) -> Option<Self::Item> {
        self.read()
            .map(|line| (line.len > 0).then_some(line))
            .transpose()
    }
}

/// Gives `each` the first `max` bytes of every whole line of `reader` that
/// starts in `within`, where `reader` is at its start. Returns where the first
/// line that wasn't read starts. One still being written is not read, nor is
/// anything written after it while this reads.
fn read_whole_lines(
    reader: impl BufRead,
    within: Range<u64>,
    max: u64,
    mut each: impl FnMut(&[u8]),
) -> io::Result<u64> {
    let mut lines = LinePrefixes::new(reader, max);
    let mut at = within.start;
    while at < within.end {
        match lines.next().transpose()? {
            Some(line) if line.ended == Ended::AtLineBreak => {
                each(&line.text);
                at += line.len;
            }
            Some(_) | None => break,
        }
    }
    Ok(at)
}

fn contains(line: &[u8], marker: &[u8]) -> bool {
    line.windows(marker.len()).any(|window| window == marker)
}

/// Whether the user has said anything in the transcript at `path`. The
/// first user prompt comes early, so this reads little of a long file.
fn has_user_prompt(path: &Path) -> io::Result<bool> {
    const MARKER: &[u8] = br#""type":"user""#;
    let file = std::fs::File::open(path)?;
    for line in LinePrefixes::new(io::BufReader::new(file), LINE_PREFIX_BYTES) {
        if contains(&line?.text, MARKER) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The newest title in the transcript `file` past `from`, or anywhere in it
/// when `from` is of another file or past the end. A last line still being
/// written is left for the next read.
fn read_title(file: PathBuf, from: Option<&ReadTo>) -> io::Result<TitleRead> {
    let mut opened = std::fs::File::open(&file)?;
    let len = opened.metadata()?.len();
    let start = match from {
        Some(ReadTo::Offset { file: prev, bytes }) if *prev == file && *bytes <= len => *bytes,
        _ => 0,
    };
    opened.seek(io::SeekFrom::Start(start))?;
    let session = session_of(&file);
    let mut newest = None;
    let lines = io::BufReader::new(opened);
    let bytes = read_whole_lines(lines, start..u64::MAX, LINE_PREFIX_BYTES, |line| {
        if let Some(title) = title_in(line, session.as_ref()) {
            newest = Some(title);
        }
    })?;
    Ok(TitleRead {
        newest,
        to: ReadTo::Offset { file, bytes },
    })
}

/// The title `line` gives the conversation of `session`. A transcript can hold
/// lines copied from another one.
fn title_in(line: &[u8], session: Option<&SessionId>) -> Option<GivenTitle> {
    #[derive(Deserialize)]
    #[serde(tag = "type")]
    enum Line {
        #[serde(rename = "ai-title", rename_all = "camelCase")]
        Title {
            ai_title: String,
            session_id: String,
        },
    }
    const MARKER: &[u8] = br#""ai-title""#;
    if !contains(line, MARKER) {
        return None;
    }
    let Line::Title {
        ai_title,
        session_id,
    } = serde_json::from_slice(line).ok()?;
    (SessionId::parse(&session_id).as_ref() == session)
        .then(|| ai_title.parse().ok())
        .flatten()
}

/// A subagent's prompt, log and outcome, from its transcript and the
/// `meta.json` beside it. A transcript still being written is read as far
/// as it goes.
fn read_subagent(transcript: &Path) -> io::Result<Log> {
    let mut file = std::fs::File::open(transcript)?;
    let len = file.metadata()?.len();
    let head = read_head(&file)?;
    let tail = read_tail(&mut file, len, TAIL_BYTES, TAIL_BYTES_MAX)?;
    let meta = read_meta(transcript);
    let mut parsed = transcript::parse(tail.text());
    let outcome = outcome_of(&mut parsed, meta.finished.get().copied().unwrap_or(false));
    Ok(Log {
        prompt: head.prompt,
        log: parsed.log,
        transcript: TranscriptRef::new(transcript.to_string_lossy()),
        outcome,
        model: meta.model.0,
        started: head.started,
        last_heard: parsed.last_heard,
        truncated: parsed.dropped || !tail.reaches_start(),
    })
}

/// What Claude Code records beside a subagent's transcript.
#[derive(Deserialize, Default)]
struct Meta {
    #[serde(default)]
    finished: Lenient<bool>,
    #[serde(default)]
    model: Lenient<String>,
}

fn read_meta(transcript: &Path) -> Meta {
    std::fs::read_to_string(transcript.with_extension("meta.json"))
        .ok()
        .and_then(|meta| serde_json::from_str(&meta).ok())
        .unwrap_or_default()
}

struct Head {
    prompt: Option<String>,
    started: Option<SystemTime>,
}

/// The first record of the transcript: the prompt and when it began.
fn read_head(file: &std::fs::File) -> io::Result<Head> {
    let mut first = Vec::new();
    io::BufReader::new(file.take(HEAD_BYTES)).read_until(b'\n', &mut first)?;
    let first = String::from_utf8_lossy(&first);
    let record: Option<serde_json::Value> = serde_json::from_str(first.trim()).ok();
    let started = record.as_ref().and_then(transcript::written_at);
    let prompt = record.as_ref().and_then(prompt_of);
    Ok(Head { prompt, started })
}

/// How the subagent stands: what it handed back, what it last said once
/// `finished` says it's done, or why it stopped, if it did.
fn outcome_of(parsed: &mut transcript::Parsed, finished: bool) -> Outcome {
    match (parsed.handed_back.take(), finished) {
        (Some(report), _) => Outcome::Finished {
            report: Some(report),
        },
        (None, true) => {
            let said = parsed.last_said.take();
            if said
                .as_deref()
                .is_some_and(|said| ends_with_report(&parsed.log, said))
            {
                parsed.log.pop();
            }
            Outcome::Finished { report: said }
        }
        (None, false) => match parsed.stopped.take() {
            Some(reason) => Outcome::Stopped { reason },
            None => Outcome::Running,
        },
    }
}

/// The whole records read from the end of a transcript.
#[derive(Debug, PartialEq, Eq)]
enum Tail {
    /// They reach the start of the file.
    FromStart(String),
    /// Older records were left unread.
    Partial(String),
}

impl Tail {
    fn text(&self) -> &str {
        match self {
            Self::FromStart(text) | Self::Partial(text) => text,
        }
    }

    fn reaches_start(&self) -> bool {
        matches!(self, Self::FromStart(_))
    }
}

/// The last `window` bytes of a `len` byte file, and one byte before them
/// when there is one, so a line starting exactly at the window's edge is known
/// to start there.
struct Window {
    bytes: Vec<u8>,
    /// Where in the file the last `window` bytes start.
    start: u64,
}

fn read_window(file: &mut std::fs::File, len: u64, window: u64) -> io::Result<Window> {
    let start = len.saturating_sub(window);
    let back = start.min(1);
    file.seek(SeekFrom::Start(start - back))?;
    let mut bytes = Vec::new();
    file.by_ref().take(window + back).read_to_end(&mut bytes)?;
    Ok(Window { bytes, start })
}

/// `path` resolved through links, with where it lies under `root` (resolved
/// too), or `None` when it isn't under it.
fn resolved_inside(root: &Path, path: &Path) -> io::Result<Option<(PathBuf, PathBuf)>> {
    let root = root.canonicalize()?;
    let path = path.canonicalize()?;
    Ok(path
        .strip_prefix(&root)
        .ok()
        .map(PathBuf::from)
        .map(|inside| (path, inside)))
}

/// The whole records in the last `window` bytes of a `len` byte file,
/// widening the window fourfold up to `max` while it holds none (one huge
/// record).
/// The window reaches one byte back so a record starting exactly at its edge
/// is kept, and the partial one before it is dropped.
fn read_tail(file: &mut std::fs::File, len: u64, mut window: u64, max: u64) -> io::Result<Tail> {
    loop {
        let Window { bytes, start } = read_window(file, len, window)?;
        let text = String::from_utf8_lossy(&bytes);
        let whole = match (start, text.find('\n')) {
            (0, _) => Some(&text[..]),
            (_, Some(newline)) => Some(&text[newline + 1..]),
            (_, None) => None,
        };
        match whole {
            Some(whole) if whole.contains('\n') || start == 0 || window >= max => {
                let whole = whole.to_string();
                return Ok(if start == 0 {
                    Tail::FromStart(whole)
                } else {
                    Tail::Partial(whole)
                });
            }
            None if window >= max => return Ok(Tail::Partial(String::new())),
            _ => window = (window * 4).min(max),
        }
    }
}

/// The prompt in a subagent transcript's first record.
fn prompt_of(record: &serde_json::Value) -> Option<String> {
    let text = text_of(record.pointer("/message/content")?);
    (!text.is_empty()).then_some(text)
}

/// Message content as text: a string, or the text parts of a list.
fn text_of(content: &serde_json::Value) -> String {
    match content {
        serde_json::Value::String(text) => text.trim().to_string(),
        serde_json::Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(serde_json::Value::as_str))
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_string(),
        _ => String::new(),
    }
}

/// `--settings` JSON adding hooks that report each event to the TUI with
/// `<report> event <session>`, and the directories the agent may write to.
/// Claude merges settings from every source, so the user's own hooks keep
/// running. The directories go here rather than on `--add-dir`, which asks
/// to trust them again on every launch, a resume included.
fn launch_settings(report: &Path, session: &str, add_dirs: &[PathBuf]) -> String {
    let command = shell_words::join([report.to_string_lossy().as_ref(), "event", session]);
    let hooks: serde_json::Map<String, serde_json::Value> = HOOKS
        .iter()
        .map(|(event, matcher)| {
            let mut group =
                serde_json::json!({ "hooks": [{ "type": "command", "command": command }] });
            if let Some(matcher) = matcher {
                group["matcher"] = serde_json::Value::from(*matcher);
            }
            ((*event).to_string(), serde_json::Value::Array(vec![group]))
        })
        .collect();
    serde_json::json!({
        "hooks": hooks,
        "permissions": { "additionalDirectories": add_dirs },
    })
    .to_string()
}

fn running_tasks(
    tasks: &[Lenient<BackgroundTask>],
    kind: TaskKind,
) -> impl Iterator<Item = &BackgroundTask> {
    tasks
        .iter()
        .filter_map(Lenient::get)
        .filter(move |task| task.kind == Some(kind))
        .filter(|task| {
            matches!(
                task.status,
                None | Some(TaskStatus::Running | TaskStatus::Pending)
            )
        })
}

/// The first line of `text`, cut to [`SNIPPET`] characters.
fn snippet(text: &str) -> String {
    text.lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or_default()
        .trim()
        .chars()
        .take(SNIPPET)
        .collect()
}

/// `text` trimmed and cut to [`LONG`] characters, keeping its lines.
fn long(text: &str) -> String {
    text.trim().chars().take(LONG).collect()
}

/// What the text of the record Claude Code writes for the user stopping a
/// turn starts with (`[Request interrupted by user]`, or `… for tool use]`).
pub(crate) const INTERRUPTED: &str = "[Request interrupted by user";

/// How much of the end of a transcript is read to see whether it ends in an
/// interrupt, widened while it holds no conversational record.
const PROBE_BYTES: u64 = 64 * 1024;

/// Prompts Claude Code writes to tell the agent something, like a
/// background subagent finishing.
const NOTIFICATION_PREFIXES: &[&str] = &["<agent-message", "<task-notification"];

/// An id or name Claude Code gave a tool call or a subagent. An empty one
/// would match every other empty one, so a payload carrying one is refused.
struct NonEmpty(String);

impl<'de> Deserialize<'de> for NonEmpty {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        if text.is_empty() {
            return Err(serde::de::Error::custom("empty id"));
        }
        Ok(Self(text))
    }
}

/// A background task's id. One with nothing visible in it can't be told
/// from another or shown, so a task carrying one is skipped.
struct VisibleId(String);

impl<'de> Deserialize<'de> for VisibleId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        if !agent_core::visible::has_visible(&text) {
            return Err(serde::de::Error::custom("id with nothing visible"));
        }
        Ok(Self(text))
    }
}

/// A field of a shape that varies by tool or version: the value if it has
/// the expected one, and nothing otherwise.
struct Lenient<T>(Option<T>);

impl<T> Default for Lenient<T> {
    fn default() -> Self {
        Self(None)
    }
}

impl<'de, T: serde::de::DeserializeOwned> Deserialize<'de> for Lenient<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(Self(serde_json::from_value(value).ok()))
    }
}

impl<T> Lenient<T> {
    fn get(&self) -> Option<&T> {
        self.0.as_ref()
    }
}

impl Lenient<String> {
    fn text(&self) -> Option<&str> {
        self.0.as_deref()
    }
}

/// A hook payload: who fired it, and which hook.
#[derive(Deserialize)]
struct Payload {
    /// Set when a subagent fired the hook.
    #[serde(default)]
    agent_id: Option<NonEmpty>,
    /// The agent's transcript file.
    #[serde(default)]
    transcript_path: Lenient<String>,
    #[serde(flatten)]
    hook: Hook,
}

/// The hooks that move an agent's state, with the fields read from each.
/// Ones that can't be told apart without an id or a tool name carry it as
/// a required field, so a payload without one fails to parse and is
/// dropped.
#[derive(Deserialize)]
#[serde(tag = "hook_event_name")]
enum Hook {
    SessionStart {
        #[serde(default)]
        source: Option<String>,
    },
    UserPromptSubmit {
        #[serde(default)]
        prompt: Option<String>,
    },
    PreToolUse {
        tool_use_id: NonEmpty,
        tool_name: NonEmpty,
        #[serde(default)]
        tool_input: Lenient<ToolInput>,
    },
    PostToolUse {
        tool_use_id: NonEmpty,
        #[serde(default)]
        tool_input: Lenient<ToolInput>,
        #[serde(default)]
        tool_response: Lenient<ToolResponse>,
    },
    PostToolUseFailure {
        tool_use_id: NonEmpty,
    },
    PermissionRequest {
        tool_name: NonEmpty,
        #[serde(default)]
        tool_input: Lenient<ToolInput>,
    },
    PermissionDenied {
        #[serde(default)]
        tool_use_id: Option<NonEmpty>,
    },
    Notification {
        #[serde(default)]
        message: Option<String>,
    },
    SubagentStart {
        #[serde(default)]
        agent_type: Option<String>,
    },
    SubagentStop {},
    Stop {
        #[serde(default)]
        last_assistant_message: Option<String>,
        #[serde(default)]
        background_tasks: Lenient<Vec<Lenient<BackgroundTask>>>,
    },
    StopFailure {
        #[serde(default)]
        error: Option<String>,
    },
    SessionEnd {},
}

#[derive(Deserialize, Default)]
struct ToolInput {
    #[serde(default)]
    command: Lenient<String>,
    #[serde(default)]
    file_path: Lenient<String>,
    #[serde(default)]
    pattern: Lenient<String>,
    #[serde(default)]
    url: Lenient<String>,
    #[serde(default)]
    description: Lenient<String>,
    #[serde(default)]
    subagent_type: Lenient<String>,
    #[serde(default)]
    questions: Lenient<Vec<Question>>,
}

impl ToolInput {
    /// What a tool is acting on: a command, a file, a search or a URL.
    fn target(&self) -> Option<String> {
        [
            &self.command,
            &self.file_path,
            &self.pattern,
            &self.url,
            &self.description,
        ]
        .into_iter()
        .find_map(Lenient::text)
        .map(snippet)
    }

    fn first_question(&self) -> Option<&str> {
        self.questions.get()?.first()?.question.text()
    }
}

#[derive(Deserialize)]
struct Question {
    #[serde(default)]
    question: Lenient<String>,
}

/// What a tool handed back. Only a backgrounded subagent's is read.
#[derive(Deserialize)]
struct ToolResponse {
    #[serde(default, rename = "agentId")]
    agent_id: Lenient<NonEmpty>,
    #[serde(default)]
    status: Lenient<String>,
    #[serde(default)]
    description: Lenient<String>,
}

impl ToolResponse {
    fn launched(&self) -> Option<&NonEmpty> {
        self.agent_id
            .get()
            .filter(|_| self.status.text() == Some("async_launched"))
    }
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum TaskKind {
    Subagent,
    Shell,
    #[serde(other)]
    Other,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum TaskStatus {
    Running,
    Pending,
    #[serde(other)]
    Settled,
}

#[derive(Deserialize)]
struct BackgroundTask {
    #[serde(default)]
    id: Option<VisibleId>,
    #[serde(default, rename = "type")]
    kind: Option<TaskKind>,
    #[serde(default)]
    status: Option<TaskStatus>,
    #[serde(default)]
    agent_type: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    command: Lenient<String>,
}

/// Who a hook speaks for: the agent, one of its subagents, or either.
enum Routed {
    Main(MainEvent),
    Subagent(SubagentEvent),
    /// The agent started the subagent named here, whoever reports it.
    Launched(AgentId, SubagentEvent),
    Common(Common),
}

/// A hook payload as a [`Reported`] event.
///
/// Claude Code fires no hook while a trust or resume dialog is up or when
/// the user interrupts with Esc, so the core leans on silence for both.
/// Hooks only the agent itself fires, like `Stop`, are dropped when they
/// name a subagent, and the other way round. So are payloads that aren't
/// one of the hooks above or lack an id or tool name they need.
fn claude_event(payload: &str) -> Option<Reported> {
    let Payload {
        agent_id,
        transcript_path,
        hook,
    } = serde_json::from_str(payload).ok()?;
    let agent = agent_id.map(|id| AgentId::new(id.0));
    let transcript = transcript_path
        .text()
        .filter(|path| !path.is_empty())
        .map(TranscriptRef::new);
    let routed = match hook {
        Hook::SessionStart { source } if source.as_deref() == Some("compact") => {
            Routed::Main(MainEvent::Compacted)
        }
        Hook::SessionStart { .. } => Routed::Main(MainEvent::Started),
        Hook::UserPromptSubmit { prompt } => {
            let prompt = prompt.unwrap_or_default();
            let notification = NOTIFICATION_PREFIXES
                .iter()
                .any(|p| prompt.trim_start().starts_with(p));
            Routed::Main(MainEvent::Prompted(if notification {
                Input::Notification
            } else {
                Input::User(UsersWords::from(&*prompt).cut_to(LONG))
            }))
        }
        Hook::PreToolUse {
            tool_use_id,
            tool_name,
            tool_input,
        } => pre_tool_use(ToolId::new(tool_use_id.0), tool_name.0, &tool_input),
        Hook::PostToolUse {
            tool_use_id,
            tool_input,
            tool_response,
        } => post_tool_use(ToolId::new(tool_use_id.0), &tool_input, tool_response.get()),
        Hook::PostToolUseFailure { tool_use_id }
        | Hook::PermissionDenied {
            tool_use_id: Some(tool_use_id),
        } => Routed::Common(Common::ToolFinished {
            id: ToolId::new(tool_use_id.0),
        }),
        Hook::PermissionDenied { tool_use_id: None } => Routed::Common(Common::Declined),
        // Its question already arrived with its PreToolUse.
        Hook::PermissionRequest { tool_name, .. } if tool_name.0 == "AskUserQuestion" => {
            return None;
        }
        Hook::PermissionRequest {
            tool_name,
            tool_input,
        } => permission_request(tool_name.0, &tool_input),
        Hook::Notification { message } => Routed::Common(Common::Asked {
            question: snippet(message.as_deref().unwrap_or("has a question")),
            about: About::Unknown,
        }),
        Hook::SubagentStart { agent_type } => Routed::Subagent(SubagentEvent::Started {
            kind: agent_type.unwrap_or_else(|| DEFAULT_SUBAGENT_KIND.to_string()),
        }),
        Hook::SubagentStop {} => Routed::Subagent(SubagentEvent::Stopped),
        Hook::Stop {
            last_assistant_message,
            background_tasks,
        } => {
            let commands = match background_tasks.get() {
                Some(tasks) => CommandListing::Listed(background_commands(tasks)),
                None => CommandListing::Unknown,
            };
            Routed::Main(MainEvent::Finished {
                summary: last_assistant_message.as_deref().map(long),
                running: background_subagents(
                    background_tasks.get().map_or(&[][..], Vec::as_slice),
                ),
                commands,
            })
        }
        Hook::StopFailure { error } => Routed::Main(MainEvent::Failed(
            error.as_deref().unwrap_or("error").replace('_', " "),
        )),
        Hook::SessionEnd {} => Routed::Main(MainEvent::Ended),
    };
    let reported = match (routed, agent) {
        (Routed::Launched(id, event), _) | (Routed::Subagent(event), Some(id)) => {
            Reported::subagent(id, event)
        }
        (Routed::Common(event), Some(id)) => Reported::subagent(id, event),
        (Routed::Main(event), None) => Reported::main(event),
        (Routed::Common(event), None) => Reported::main(event),
        (Routed::Main(_), Some(_)) | (Routed::Subagent(_), None) => return None,
    };
    Some(reported.at_transcript(transcript))
}

fn pre_tool_use(id: ToolId, tool: String, input: &Lenient<ToolInput>) -> Routed {
    let fallback = ToolInput::default();
    let input = input.get().unwrap_or(&fallback);
    if tool == "AskUserQuestion" {
        return Routed::Common(Common::Asked {
            question: snippet(input.first_question().unwrap_or("has a question")),
            about: About::Tool(id),
        });
    }
    Routed::Common(Common::ToolStarted {
        id,
        tool,
        target: input.target(),
    })
}

/// A finished tool call, or the launch of a background subagent, which
/// names the subagent in its response.
fn post_tool_use(
    tool: ToolId,
    input: &Lenient<ToolInput>,
    response: Option<&ToolResponse>,
) -> Routed {
    let Some((response, launched)) = response.and_then(|r| Some((r, r.launched()?))) else {
        return Routed::Common(Common::ToolFinished { id: tool });
    };
    let input = input.get();
    let description = response
        .description
        .text()
        .or(input.and_then(|i| i.description.text()));
    let kind = input
        .and_then(|i| i.subagent_type.text())
        .unwrap_or(DEFAULT_SUBAGENT_KIND);
    Routed::Launched(
        AgentId::new(launched.0.clone()),
        SubagentEvent::Launched {
            tool,
            kind: kind.to_string(),
            description: snippet(description.unwrap_or_default()),
        },
    )
}

fn permission_request(tool: String, input: &Lenient<ToolInput>) -> Routed {
    let target = input.get().and_then(ToolInput::target);
    Routed::Common(Common::Asked {
        question: match &target {
            Some(target) => format!("{tool}: {target}"),
            None => tool.clone(),
        },
        about: About::Call { tool, target },
    })
}

const DEFAULT_SUBAGENT_KIND: &str = "subagent";

/// The subagents a finished activity left running. Other background work
/// (monitors, workflows) isn't tracked. A task that can't be read is skipped
/// without hiding the others.
fn background_subagents(tasks: &[Lenient<BackgroundTask>]) -> Vec<Background> {
    running_tasks(tasks, TaskKind::Subagent)
        .filter_map(|task| {
            Some(Background {
                id: AgentId::new(task.id.as_ref()?.0.clone()),
                kind: task
                    .agent_type
                    .clone()
                    .unwrap_or_else(|| DEFAULT_SUBAGENT_KIND.to_string()),
                description: task.description.as_deref().map(snippet),
            })
        })
        .collect()
}

/// The commands a finished activity left running. A task without a command
/// line is skipped like an unreadable one.
fn background_commands(tasks: &[Lenient<BackgroundTask>]) -> Vec<ListedCommand> {
    running_tasks(tasks, TaskKind::Shell)
        .filter_map(|task| {
            Some(ListedCommand {
                id: TaskId::try_from(task.id.as_ref()?.0.clone()).ok()?,
                command: task.command.text()?.parse::<CommandLine>().ok()?,
                description: task.description.clone(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use agent_core::activity::{Activity, Join, Launched, Lineage, Run};
    use agent_core::ports::{CallState, LogEntry, Store};
    use agent_core::testing::{MemStore, last_in, never_launched, unrecorded};

    use super::*;

    fn last<const N: usize>(at: &TranscriptRef, earlier: [&TranscriptRef; N]) -> OwnConversation {
        let current = Current {
            at: at.clone(),
            talk: Talk::Spoken,
        };
        let left = SystemTime::now() + std::time::Duration::from_secs(60);
        last_in(current, earlier.map(|at| (at.clone(), left)))
    }

    fn unspoken_in(at: &TranscriptRef, earlier: Option<&TranscriptRef>) -> OwnConversation {
        let current = Current {
            at: at.clone(),
            talk: Talk::Unspoken,
        };
        last_in(current, earlier.map(|at| (at.clone(), SystemTime::now())))
    }

    #[test]
    fn claude_pastes_an_image_with_ctrl_v_alone() {
        let claude = Claude::new(Path::new("/h"), ClaudeSettings::default());
        assert_eq!(claude.paste_image(), Some(vec![0x16]));
    }

    #[test]
    fn project_dir_matches_claude_codes_slugs() {
        let claude = Claude::new(Path::new("/h"), ClaudeSettings::default());
        assert_eq!(
            claude.project_dir(Path::new("/Users/d/.config")),
            Path::new("/h/.claude/projects/-Users-d--config")
        );
        assert_eq!(
            claude.project_dir(Path::new("/Users/d/repos/tools_cli")),
            Path::new("/h/.claude/projects/-Users-d-repos-tools-cli")
        );
    }

    #[test]
    fn a_harness_table_nothing_reads_is_an_error_that_names_it() {
        let tables = |text: &str| {
            text.parse::<agent_core::config::Config>()
                .expect("parses")
                .harnesses
        };
        let registry = |text: &str| Registry::new(Path::new("/h"), tables(text));
        assert!(registry("").is_ok());
        assert!(registry("[harness.claude]\npermission_mode = 'plan'").is_ok());
        let unknown = registry("[harness.cladue]\npermission_mode = 'plan'")
            .err()
            .expect("refused");
        assert_eq!(unknown.to_string(), "harness.cladue isn't a harness");
        let bad_default = registry("[harness]\ndefault = 'nope'")
            .err()
            .expect("refused");
        assert_eq!(
            bad_default.to_string(),
            "harness.default: nope isn't a harness"
        );
    }

    #[test]
    fn a_permission_mode_is_passed_only_when_one_is_chosen() {
        let home = tempfile::tempdir().expect("a temp dir");
        let launched = |mode: Option<&str>| {
            let mut claude = Claude::with_program(home.path(), "/usr/bin/true".into());
            claude.settings.permission_mode =
                mode.map(|mode| mode.to_owned().try_into().expect("a word"));
            let spec = claude
                .launch(&LaunchCtx {
                    session: &"fix".parse().expect("parses"),
                    workdir: home.path(),
                    conversation: &never_launched(),
                    bootstrap: None,
                    report: Path::new("/bin/agent"),
                    scratch: None,
                    model: None,
                })
                .expect("succeeds")
                .spec()
                .clone();
            spec.arguments()
                .iter()
                .skip_while(|arg| *arg != "--permission-mode")
                .nth(1)
                .map(|mode| mode.to_string_lossy().into_owned())
        };
        assert_eq!(launched(None), None);
        assert_eq!(launched(Some("plan")).as_deref(), Some("plan"));
    }

    #[test]
    fn the_scratch_directory_is_one_the_agent_may_write_to() {
        let home = tempfile::tempdir().expect("a temp dir");
        let work = tempfile::tempdir().expect("a temp dir");
        let claude = Claude::with_program(home.path(), "/usr/bin/true".into());
        let session = "fix".parse().expect("parses");
        let spec = claude
            .launch(&LaunchCtx {
                session: &session,
                workdir: work.path(),
                conversation: &never_launched(),
                bootstrap: None,
                report: Path::new("/bin/agent"),
                scratch: Some(Path::new("/state/scratch/fix")),
                model: None,
            })
            .expect("succeeds")
            .spec()
            .clone();
        let settings = spec
            .arguments()
            .iter()
            .skip_while(|a| *a != "--settings")
            .nth(1)
            .and_then(|a| a.to_str())
            .expect("settings");
        let settings: serde_json::Value = serde_json::from_str(settings).expect("json");
        assert_eq!(
            settings.pointer("/permissions/additionalDirectories"),
            Some(&serde_json::json!(["/state/scratch/fix"]))
        );
    }

    #[test]
    fn only_what_claude_keeps_for_itself_in_a_temporary_root_is_its_own() {
        for own in [
            "cc-socks/70238.sock",
            "claude-host-501",
            "claude-security-guidance-501/slot0.lock",
            "claude-501/bash-edit-diff",
            "claude-501/-w-stats/9a5b3284-9d64-4ec3-8bf7-a0344080ac80/started",
            "claude-501/-w-stats/9a5b3284-9d64-4ec3-8bf7-a0344080ac80/tasks/b1.output",
            "claude-501/-w-stats/9a5b3284-9d64-4ec3-8bf7-a0344080ac80/images",
        ] {
            assert_eq!(
                made_in_temp_root(Path::new(own), "501"),
                Maker::Harness,
                "{own}"
            );
        }
        for theirs in [
            "notes.md",
            "claude-501",
            "claude-501/hits.txt",
            "claude-501/-w-stats",
            "claude-501/-w-stats/9a5b3284-9d64-4ec3-8bf7-a0344080ac80",
            "claude-501/-w-stats/9a5b3284-9d64-4ec3-8bf7-a0344080ac80/scratchpad/a.md",
            "claude-501/-w-stats/9a5b3284-9d64-4ec3-8bf7-a0344080ac80/notes/a.md",
            "claude-501/dod/src/tasks/plan.md",
            "claude-501/dod/9a5b3284-9d64-4ec3-8bf7-a0344080ac80/tasks/plan.md",
            "claude-501/-w-stats/src/tasks/plan.md",
            "claude-501/s/notes.md",
            "claude-501/s/652802808078/scratchpad/plan.md",
            "claude-502/s",
            "claude-notes/tasks",
            "tasks",
        ] {
            assert_eq!(
                made_in_temp_root(Path::new(theirs), "501"),
                Maker::Agent,
                "{theirs}"
            );
        }
    }

    #[test]
    fn claudes_temporary_root_moves_into_the_scratch_directory_only_when_there_is_one() {
        let home = tempfile::tempdir().expect("a temp dir");
        let work = tempfile::tempdir().expect("a temp dir");
        let claude = Claude::with_program(home.path(), "/usr/bin/true".into());
        let session = "fix".parse().expect("parses");
        let launch = |scratch| {
            claude
                .launch(&LaunchCtx {
                    session: &session,
                    workdir: work.path(),
                    conversation: &never_launched(),
                    bootstrap: None,
                    report: Path::new("/bin/agent"),
                    scratch,
                    model: None,
                })
                .expect("succeeds")
                .spec()
                .clone()
        };
        let temp_root = |spec: &LaunchSpec| {
            spec.environment()
                .iter()
                .find(|(k, _)| k == "CLAUDE_CODE_TMPDIR")
                .map(|(_, v)| v.clone())
        };
        assert_eq!(
            temp_root(&launch(Some(Path::new("/state/scratch/fix")))),
            Some("/state/scratch/fix".into())
        );
        assert_eq!(temp_root(&launch(None)), None);
    }

    #[test]
    fn launches_fresh_with_the_bootstrap_then_resumes_the_newest_spoken_transcript() {
        let home = tempfile::tempdir().expect("a temp dir");
        let work = tempfile::tempdir().expect("a temp dir");
        let claude = Claude::with_program(home.path(), "/usr/bin/true".into());

        let go: Prompt = "--go".parse().expect("parses");
        let session = "fix".parse().expect("parses");
        let old = unrecorded([]);
        let ctx = |bootstrap| LaunchCtx {
            session: &session,
            workdir: work.path(),
            conversation: &old,
            bootstrap,
            report: Path::new("/bin/agent"),
            scratch: None,
            model: None,
        };
        let fresh = claude
            .launch(&ctx(Some(&go)))
            .expect("succeeds")
            .spec()
            .clone();
        let tail: Vec<_> = fresh.arguments().iter().rev().take(2).collect();
        assert_eq!(
            tail,
            ["--go", "--"],
            "the prompt can't be mistaken for a flag"
        );
        assert!(
            fresh
                .removed_environment()
                .iter()
                .any(|k| k == "CLAUDECODE")
        );

        let dir = claude.project_dir(&work.path().canonicalize().expect("exists"));
        std::fs::create_dir_all(&dir).expect("creates");
        let user = r#"{"type":"user","message":{"role":"user","content":"hi"}}"#;
        let at = |secs: u64, name: &str, body: &str| {
            let path = dir.join(format!("{name}.jsonl"));
            std::fs::write(&path, body).expect("writes");
            std::fs::File::open(&path)
                .expect("opens")
                .set_modified(SystemTime::now() + std::time::Duration::from_secs(secs))
                .expect("sets mtime");
        };
        at(
            1,
            "before-clear",
            &format!("{user}\n{user}\n{user}\n{user}\n"),
        );
        at(2, "after-clear", &format!("{user}\n"));
        at(3, "died-at-launch", r#"{"type":"summary"}"#);
        let resumed = claude.launch(&ctx(None)).expect("succeeds").spec().clone();
        let args = resumed.arguments();
        assert_eq!(
            args[args.len() - 2..],
            ["--resume", "after-clear"],
            "the newest the user spoke in, not the largest or the empty newer one"
        );
    }

    mod background_sessions {
        use agent_core::process::Argv;

        use super::*;
        use crate::background::{Found, JobField, ProcStart, Unaddressed};
        use crate::conversation::SessionId;
        use crate::fixtures::{continued, user_line, write_at};
        use agent_core::ports::SurvivorState;
        use std::sync::{Arc, Mutex};

        fn is_background(argv: &[&str]) -> bool {
            let argv = Argv::new(argv.iter().map(|&arg| arg.to_owned()));
            crate::is_background(&argv.expect("a program"))
        }

        #[test]
        fn claude_runs_its_background_sessions_in_a_daemon_a_pty_host_and_a_worker() {
            for argv in [
                &["/home/me/.local/bin/claude", "daemon", "run", "--origin"][..],
                &["/Users/My Name/bin/claude", "daemon", "run"],
                &["claude bg-pty-host", "--bg-pty-host", "/tmp/x", "200"],
                &["claude bg-spare", "--bg-spare", "/tmp/x"],
                &["claude bg-spare --bg-spare /tmp/x"],
            ] {
                assert!(is_background(argv), "{argv:?}");
            }
        }

        #[test]
        fn a_program_that_only_looks_like_a_background_session_is_none() {
            for argv in [
                &["claude"][..],
                &["claude", "--permission-mode", "auto"],
                &["claude", "bg-other"],
                &["/bin/zsh", "-c", "claude daemon run"],
                &["node", "bg-sync.js"],
                &["foo", "daemon", "run"],
                &["bash", "daemon run.sh"],
            ] {
                assert!(!is_background(argv), "{argv:?}");
            }
        }

        /// Processes that exit when told to stop and are never signalled,
        /// since a registered pid in these tests is the test's own.
        #[derive(Default)]
        struct Cooperative {
            stopped: Mutex<Vec<String>>,
        }

        impl Processes for Cooperative {
            fn started(&self, pid: agent_core::activity::Pid) -> Option<ProcStart> {
                let stopped = self.stopped.lock().expect("lock").is_empty();
                stopped.then(|| ProcStart::of(pid)).flatten()
            }

            fn stop_job(&self, job: &JobId) -> io::Result<()> {
                self.stopped
                    .lock()
                    .expect("lock")
                    .push(job.as_str().to_string());
                Ok(())
            }

            fn terminate(&self, _: agent_core::activity::Pid) -> io::Result<()> {
                panic!("a test never signals a process")
            }
        }

        struct Project {
            _home: tempfile::TempDir,
            work: tempfile::TempDir,
            claude: Claude,
            dir: PathBuf,
            processes: Arc<Cooperative>,
        }

        impl Project {
            fn new() -> Self {
                let home = tempfile::tempdir().expect("a temp dir");
                let work = tempfile::tempdir().expect("a temp dir");
                let mut claude = Claude::with_program(home.path(), "/usr/bin/true".into());
                let processes = Arc::new(Cooperative::default());
                claude.processes = processes.clone();
                let dir = claude.project_dir(&work.path().canonicalize().expect("exists"));
                std::fs::create_dir_all(&dir).expect("creates");
                std::fs::create_dir_all(&claude.sessions).expect("creates");
                Self {
                    _home: home,
                    work,
                    claude,
                    dir,
                    processes,
                }
            }

            fn transcript(&self, id: &str, lines: &[String], secs: u64) {
                write_at(&self.dir, id, lines, secs);
            }

            fn register(&self, file: &str, entry: Entry) {
                let pid = agent_core::activity::Pid::new(entry.pid).expect("a pid");
                let started = entry.started.unwrap_or_else(|| {
                    ProcStart::of(pid)
                        .map(|s| s.to_string())
                        .unwrap_or_default()
                });
                let mut json = serde_json::json!({
                    "pid": entry.pid,
                    "sessionId": entry.session,
                    "kind": entry.kind,
                    "cwd": entry.cwd.unwrap_or_else(|| self.work.path().to_path_buf()),
                    "procStart": started,
                });
                if let Some(job) = entry.job {
                    json["jobId"] = job.into();
                }
                if entry.spare {
                    json["spare"] = true.into();
                }
                if let Some(status) = entry.status {
                    json["status"] = status.into();
                }
                std::fs::write(self.claude.sessions.join(file), json.to_string()).expect("writes");
            }

            fn launched(&self, bootstrap: Option<&Prompt>) -> Result<LaunchSpec, HarnessError> {
                self.launched_in(&unrecorded([]), bootstrap)
                    .map(|launching| launching.spec().clone())
            }

            fn launched_in(
                &self,
                conversation: &OwnConversation,
                bootstrap: Option<&Prompt>,
            ) -> Result<Launching, HarnessError> {
                let session = "fix".parse().expect("parses");
                self.claude.launch(&LaunchCtx {
                    session: &session,
                    workdir: self.work.path(),
                    conversation,
                    bootstrap,
                    report: Path::new("/bin/agent"),
                    scratch: None,
                    model: None,
                })
            }

            fn at(&self, id: &str) -> TranscriptRef {
                transcript_ref(&self.dir.join(format!("{id}.jsonl")))
            }

            fn tail(&self, bootstrap: Option<&Prompt>, n: usize) -> Vec<String> {
                let spec = self.launched(bootstrap).expect("launches");
                let args: Vec<String> = spec
                    .arguments()
                    .iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect();
                args[args.len().saturating_sub(n)..].to_vec()
            }

            fn search(&self, ids: &[&str]) -> crate::background::Search {
                let mut ids = ids.iter().map(|id| SessionId::parse(id).expect("an id"));
                let first = ids.next().expect("an id");
                let conversation =
                    crate::conversation::Conversation::of(&self.dir, first).expect("reads");
                crate::background::find(
                    &self.claude.sessions,
                    &conversation,
                    Some(&self.work.path().canonicalize().expect("exists")),
                )
                .expect("reads")
            }
        }

        struct Entry<'a> {
            pid: u32,
            session: &'a str,
            kind: &'a str,
            job: Option<&'a str>,
            spare: bool,
            cwd: Option<PathBuf>,
            started: Option<String>,
            status: Option<&'a str>,
        }

        impl<'a> Entry<'a> {
            fn bg(session: &'a str, job: &'a str) -> Self {
                Self {
                    pid: std::process::id(),
                    session,
                    kind: "bg",
                    job: Some(job),
                    spare: false,
                    cwd: None,
                    started: None,
                    status: None,
                }
            }
        }

        fn jobs_of(found: Option<Found>) -> Option<String> {
            match found {
                Some(Found::Attachable(survivor)) => Some(survivor.job.as_str().to_string()),
                Some(Found::Unaddressable { .. } | Found::Pending(_) | Found::Elsewhere) | None => {
                    None
                }
            }
        }

        #[test]
        fn a_running_background_session_is_attached_to_by_its_job_id() {
            let project = Project::new();
            project.transcript("after-clear", &[user_line()], 1);
            assert_eq!(project.tail(None, 2), ["--resume", "after-clear"]);
            project.register("alive.json", Entry::bg("after-clear", "470bb73a"));
            let spec = project.launched(None).expect("launches");
            assert_eq!(spec.arguments(), ["attach", "470bb73a"]);
        }

        #[test]
        fn a_prompt_stops_the_background_session_and_resumes_the_conversation() {
            let project = Project::new();
            project.transcript("after-clear", &[user_line()], 1);
            project.register("alive.json", Entry::bg("after-clear", "470bb73a"));
            let go: Prompt = "--go".parse().expect("parses");
            assert_eq!(
                project.tail(Some(&go), 4),
                ["--resume", "after-clear", "--", "--go"]
            );
            assert_eq!(
                *project.processes.stopped.lock().expect("lock"),
                ["470bb73a"]
            );
        }

        #[test]
        fn a_transcript_the_conversation_left_with_the_newer_mtime_still_finds_its_fork() {
            let project = Project::new();
            project.transcript("old", &[user_line(), continued("old", "new")], 5);
            project.transcript("new", &[user_line(), user_line()], 1);
            assert_eq!(
                project.tail(None, 2),
                ["--resume", "new"],
                "the id that holds the messages, not the one named most recently"
            );
            project.register("alive.json", Entry::bg("new", "470bb73a"));
            let spec = project.launched(None).expect("launches");
            assert_eq!(spec.arguments(), ["attach", "470bb73a"]);
        }

        #[test]
        fn a_session_registered_under_any_id_of_the_chain_is_the_conversations() {
            let project = Project::new();
            project.transcript("a", &[user_line(), continued("a", "b")], 3);
            project.transcript("b", &[user_line(), continued("b", "c")], 2);
            project.transcript("c", &[user_line()], 1);
            for (i, id) in ["a", "b", "c"].into_iter().enumerate() {
                project.register("alive.json", Entry::bg(id, &format!("job{i}")));
                let spec = project.launched(None).expect("launches");
                assert_eq!(spec.arguments(), ["attach", format!("job{i}").as_str()]);
            }
        }

        #[test]
        fn a_fork_with_no_messages_is_attached_to_but_the_conversation_resumes_from_its_origin() {
            let project = Project::new();
            project.transcript("old", &[user_line(), continued("old", "stub")], 2);
            project.transcript("stub", &[r#"{"type":"summary"}"#.to_string()], 1);
            assert_eq!(project.tail(None, 2), ["--resume", "old"]);
            project.register("alive.json", Entry::bg("stub", "470bb73a"));
            let spec = project.launched(None).expect("launches");
            assert_eq!(spec.arguments(), ["attach", "470bb73a"]);
        }

        fn survivor_state(project: &Project, own: &OwnConversation) -> Option<SurvivorState> {
            match project
                .claude
                .survivor(Some(project.work.path()), own)
                .expect("looks")
            {
                Lookup::Survivor(survivor) => Some(survivor.state()),
                Lookup::NotYet(_) | Lookup::Elsewhere | Lookup::Gone => None,
            }
        }

        fn lookup(project: &Project) -> Lookup {
            project
                .claude
                .survivor(Some(project.work.path()), &unrecorded([]))
                .expect("looks")
        }

        #[test]
        fn stopping_runs_claude_stop_with_the_job_id_and_signalling_is_a_plain_sigterm() {
            let JobField::Valid(job) =
                serde_json::from_str::<JobField>(r#""470bb73a""#).expect("parses")
            else {
                panic!("a valid job id")
            };
            let stop = stop_command(OsStr::new("claude"), &job);
            assert_eq!(stop.get_program(), "claude");
            assert_eq!(stop.get_args().collect::<Vec<_>>(), ["stop", "470bb73a"]);
            let pid = agent_core::activity::Pid::new(4242).expect("a pid");
            let term = term_command(pid);
            assert_eq!(term.get_program(), "kill");
            assert_eq!(term.get_args().collect::<Vec<_>>(), ["-TERM", "4242"]);
        }

        #[test]
        fn a_process_still_registered_as_interactive_is_not_gone_but_not_stoppable_yet() {
            let project = Project::new();
            project.transcript("mine", &[user_line()], 1);
            project.register(
                "terminal.json",
                Entry {
                    kind: "interactive",
                    status: Some("busy"),
                    ..Entry::bg("mine", "470bb73a")
                },
            );
            assert!(matches!(
                lookup(&project),
                Lookup::NotYet(SurvivorState::Busy)
            ));
            project.register("terminal.json", Entry::bg("mine", "470bb73a"));
            assert!(matches!(lookup(&project), Lookup::Survivor(_)));
        }

        #[test]
        fn an_interactive_process_in_another_directory_is_open_elsewhere_not_pending() {
            let project = Project::new();
            project.transcript("mine", &[user_line()], 1);
            let elsewhere = tempfile::tempdir().expect("a temp dir");
            project.register(
                "terminal.json",
                Entry {
                    kind: "interactive",
                    cwd: Some(elsewhere.path().to_path_buf()),
                    ..Entry::bg("mine", "470bb73a")
                },
            );
            assert!(matches!(lookup(&project), Lookup::Elsewhere));
        }

        #[test]
        fn an_interactive_process_that_is_gone_a_spare_or_another_conversations_is_not_there() {
            let project = Project::new();
            project.transcript("mine", &[user_line()], 1);
            for (file, entry) in [
                (
                    "gone",
                    Entry {
                        kind: "interactive",
                        pid: 999_999_999,
                        ..Entry::bg("mine", "j1")
                    },
                ),
                (
                    "spare",
                    Entry {
                        kind: "interactive",
                        spare: true,
                        ..Entry::bg("mine", "j2")
                    },
                ),
                (
                    "other",
                    Entry {
                        kind: "interactive",
                        ..Entry::bg("someone-elses", "j3")
                    },
                ),
            ] {
                project.register(&format!("{file}.json"), entry);
            }
            assert!(matches!(lookup(&project), Lookup::Gone));
        }

        #[test]
        fn a_survivor_is_the_conversations_process_and_says_whether_it_is_mid_task() {
            let project = Project::new();
            project.transcript("mine", &[user_line()], 1);
            assert_eq!(survivor_state(&project, &unrecorded([])), None);
            project.register("alive.json", Entry::bg("mine", "470bb73a"));
            assert_eq!(
                survivor_state(&project, &unrecorded([])),
                Some(SurvivorState::Idle)
            );
            project.register(
                "alive.json",
                Entry {
                    status: Some("busy"),
                    ..Entry::bg("mine", "470bb73a")
                },
            );
            assert_eq!(
                survivor_state(&project, &unrecorded([])),
                Some(SurvivorState::Busy)
            );
        }

        #[test]
        fn a_conversations_process_is_found_when_the_agents_directory_is_gone_or_unknown() {
            let project = Project::new();
            project.transcript("mine", &[user_line()], 1);
            project.register("alive.json", Entry::bg("mine", "470bb73a"));
            let mine = TranscriptRef::new(project.dir.join("mine.jsonl").to_string_lossy());
            let gone = project.work.path().join("gone");
            for workdir in [Some(gone.as_path()), None] {
                let look = |own: &_| project.claude.survivor(workdir, own).expect("looks");
                assert!(matches!(look(&last(&mine, [])), Lookup::Survivor(_)));
                assert!(matches!(look(&unrecorded([])), Lookup::Gone));
            }
        }

        #[test]
        fn a_process_running_a_session_cleared_without_a_message_is_found_through_the_hooks_transcript()
         {
            let project = Project::new();
            project.transcript("before", &[user_line()], 1);
            project.transcript("cleared", &[r#"{"type":"summary"}"#.to_string()], 2);
            project.register("alive.json", Entry::bg("cleared", "470bb73a"));
            assert_eq!(
                survivor_state(&project, &unrecorded([])),
                None,
                "nothing in the resumable chain names it"
            );
            let hooked = TranscriptRef::new(project.dir.join("cleared.jsonl").to_string_lossy());
            assert_eq!(
                survivor_state(&project, &last(&hooked, [])),
                Some(SurvivorState::Idle)
            );
        }

        #[test]
        fn a_clear_followed_by_a_message_resumes_the_new_session_and_one_without_resumes_the_old() {
            let project = Project::new();
            project.transcript("before", &[user_line()], 1);
            project.transcript("cleared", &[r#"{"type":"summary"}"#.to_string()], 2);
            assert_eq!(project.tail(None, 2), ["--resume", "before"]);
            project.transcript("cleared", &[user_line()], 2);
            assert_eq!(project.tail(None, 2), ["--resume", "cleared"]);
        }

        #[test]
        fn an_unreadable_registry_entry_of_the_conversation_is_an_error_for_a_stop() {
            let project = Project::new();
            project.transcript("mine", &[user_line()], 1);
            std::fs::write(
                project.claude.sessions.join("odd.json"),
                r#"{"pid":1,"sessionId":"mine","kind":"bg"}"#,
            )
            .expect("writes");
            assert!(
                project
                    .claude
                    .survivor(Some(project.work.path()), &unrecorded([]))
                    .is_err()
            );
        }

        #[test]
        fn entries_that_are_not_this_conversations_running_worker_are_ignored() {
            let project = Project::new();
            project.transcript("mine", &[user_line()], 1);
            let ignored = [
                (
                    "spare",
                    Entry {
                        spare: true,
                        ..Entry::bg("mine", "j1")
                    },
                ),
                (
                    "spare-kind",
                    Entry {
                        kind: "bg-spare",
                        ..Entry::bg("mine", "j2")
                    },
                ),
                (
                    "interactive",
                    Entry {
                        kind: "interactive",
                        ..Entry::bg("mine", "j3")
                    },
                ),
                ("other-conversation", Entry::bg("someone-elses", "j4")),
                (
                    "gone",
                    Entry {
                        pid: 999_999_999,
                        ..Entry::bg("mine", "j6")
                    },
                ),
                (
                    "pid-reused",
                    Entry {
                        started: Some("Mon Jan  1 00:00:00 1990".into()),
                        ..Entry::bg("mine", "j7")
                    },
                ),
            ];
            for (file, entry) in ignored {
                project.register(&format!("{file}.json"), entry);
            }
            std::fs::write(project.claude.sessions.join("junk.json"), "{").expect("writes");
            std::fs::write(project.claude.sessions.join("binary.json"), [0xff, 0xfe])
                .expect("writes");
            assert_eq!(project.tail(None, 2), ["--resume", "mine"]);
        }

        #[test]
        fn a_worker_in_another_directory_still_counts_but_one_in_the_agents_is_preferred() {
            let project = Project::new();
            project.transcript("mine", &[user_line()], 1);
            let elsewhere = tempfile::tempdir().expect("a temp dir");
            project.register(
                "a.json",
                Entry {
                    cwd: Some(elsewhere.path().to_path_buf()),
                    ..Entry::bg("mine", "faraway")
                },
            );
            let found = project.search(&["mine"]).found;
            assert_eq!(jobs_of(found).as_deref(), Some("faraway"));
            project.register("b.json", Entry::bg("mine", "nearby"));
            let found = project.search(&["mine"]).found;
            assert_eq!(jobs_of(found).as_deref(), Some("nearby"));
        }

        #[test]
        fn a_worker_with_a_job_id_is_preferred_to_one_without() {
            let project = Project::new();
            project.transcript("mine", &[user_line()], 1);
            project.register(
                "a.json",
                Entry {
                    job: None,
                    ..Entry::bg("mine", "")
                },
            );
            project.register("b.json", Entry::bg("mine", "reachable"));
            let found = project.search(&["mine"]).found;
            assert_eq!(jobs_of(found).as_deref(), Some("reachable"));
        }

        #[test]
        fn a_running_session_without_a_usable_job_id_is_reported_with_why_and_its_pid() {
            let project = Project::new();
            project.transcript("mine", &[user_line()], 1);
            project.register(
                "alive.json",
                Entry {
                    job: None,
                    ..Entry::bg("mine", "")
                },
            );
            let error = project.launched(None).expect_err("can't be attached");
            assert!(
                error.context.contains("no job id")
                    && error.context.contains(&std::process::id().to_string()),
                "{}",
                error.context
            );
            assert!(
                project
                    .launched(Some(&"go".parse().expect("parses")))
                    .is_err(),
                "it can't be stopped either"
            );
        }

        #[test]
        fn a_job_id_that_could_pass_for_a_flag_is_malformed_and_said_so() {
            let project = Project::new();
            project.transcript("mine", &[user_line()], 1);
            project.register("alive.json", Entry::bg("mine", "--help"));
            let found = project.search(&["mine"]).found;
            assert!(
                matches!(
                    found,
                    Some(Found::Unaddressable {
                        why: Unaddressed::Malformed(ref raw),
                        ..
                    }) if raw == "--help"
                ),
                "{found:?}"
            );
            let error = project.launched(None).expect_err("refused");
            assert!(error.context.contains("--help"), "{}", error.context);
        }

        #[test]
        fn job_ids_read_as_missing_malformed_or_valid() {
            let field = |json: &str| serde_json::from_str::<JobField>(json).expect("parses");
            assert_eq!(field("null"), JobField::Missing);
            assert!(matches!(field("\"470bb73a\""), JobField::Valid(_)));
            assert_eq!(field("\"-x\""), JobField::Malformed("-x".into()));
            assert_eq!(field("12"), JobField::Malformed("12".into()));
        }

        #[test]
        fn unreadable_entries_reach_the_launch_as_notes_not_as_output() {
            let project = Project::new();
            project.transcript("mine", &[user_line()], 1);
            std::fs::write(
                project.claude.sessions.join("odd.json"),
                r#"{"pid":1,"sessionId":"mine","kind":"bg"}"#,
            )
            .expect("writes");
            let spec = project.launched(None).expect("launches");
            assert!(
                spec.notes().iter().any(|n| n.contains("odd.json")),
                "{:?}",
                spec.notes()
            );
        }

        #[test]
        fn an_entry_of_the_conversation_that_cannot_be_read_is_reported_not_skipped_silently() {
            let project = Project::new();
            project.transcript("mine", &[user_line()], 1);
            std::fs::write(
                project.claude.sessions.join("odd.json"),
                r#"{"pid":1,"sessionId":"mine","kind":"bg"}"#,
            )
            .expect("writes");
            std::fs::write(
                project.claude.sessions.join("other.json"),
                r#"{"pid":1,"sessionId":"theirs"}"#,
            )
            .expect("writes");
            let search = project.search(&["mine"]);
            assert_eq!(search.found, None);
            assert_eq!(
                search.unreadable,
                [project.claude.sessions.join("odd.json")]
            );
        }

        #[test]
        fn a_conversation_is_looked_up_again_only_when_a_transcript_of_its_chain_changed() {
            let project = Project::new();
            project.transcript("a", &[user_line(), continued("a", "b")], 2);
            project.transcript("b", &[user_line()], 1);
            let id = |raw: &str| SessionId::parse(raw).expect("an id");
            let first = project
                .claude
                .chains
                .of(&project.dir, id("a"))
                .expect("reads");
            assert_eq!(first.resumable().as_str(), "b");
            std::fs::remove_file(project.dir.join("b.jsonl")).expect("removes");
            let again = project
                .claude
                .chains
                .of(&project.dir, id("a"))
                .expect("reads");
            assert_eq!(
                again.resumable().as_str(),
                "a",
                "the fork's transcript changed, so the chain is read again"
            );
        }

        #[test]
        fn a_transcript_is_continued_only_by_the_forks_made_from_it() {
            let project = Project::new();
            project.transcript("a", &[user_line(), continued("a", "b")], 2);
            project.transcript("b", &[user_line()], 1);
            project.transcript("other", &[user_line()], 1);
            let at = |id: &str| {
                TranscriptRef::new(project.dir.join(format!("{id}.jsonl")).to_string_lossy())
            };
            assert!(project.claude.continued(&at("a"), &at("b")));
            assert!(!project.claude.continued(&at("a"), &at("other")));
            assert!(!project.claude.continued(&at("b"), &at("a")));
        }

        fn unspoken() -> String {
            r#"{"type":"summary"}"#.to_string()
        }

        fn args_of(launching: &Launching) -> Vec<String> {
            let args = launching.spec().arguments().iter();
            let args: Vec<_> = args.map(|a| a.to_string_lossy().into_owned()).collect();
            args[args.len() - 2..].to_vec()
        }

        #[test]
        fn a_fork_with_no_messages_resumes_the_conversation_the_agent_was_in_before_it() {
            let project = Project::new();
            project.transcript("old", &[user_line(), continued("old", "stub")], 1);
            project.transcript("another", &[user_line()], 5);
            for written in [false, true] {
                if written {
                    project.transcript("stub", &[unspoken()], 2);
                }
                let own = last(&project.at("stub"), [&project.at("old")]);
                let launching = project.launched_in(&own, None).expect("launches");
                assert_eq!(args_of(&launching), ["--resume", "old"]);
                assert_eq!(launching.opens().at, project.at("old"));
                assert_eq!(launching.spec().notes(), [""; 0]);
            }
        }

        #[test]
        fn a_clear_with_no_message_after_it_starts_a_new_conversation_and_not_the_one_cleared() {
            let project = Project::new();
            project.transcript("before", &[user_line()], 1);
            project.transcript("cleared", &[unspoken()], 2);
            let own = unspoken_in(&project.at("cleared"), Some(&project.at("before")));
            let launching = project.launched_in(&own, None).expect("launches");
            let args = args_of(&launching);
            assert_eq!(args[0], "--session-id");
            assert_eq!(launching.opens().at, project.at(&args[1]));
            assert!(
                launching.spec().notes().is_empty(),
                "nothing said in it is gone"
            );
        }

        #[test]
        fn the_newest_conversation_is_not_taken_from_an_agent_known_by_either_end_of_its_chain() {
            let project = Project::new();
            project.transcript("mine", &[user_line()], 1);
            project.transcript("a", &[user_line(), continued("a", "b")], 3);
            project.transcript("b", &[user_line()], 2);
            for theirs in ["a", "b"] {
                let own = unrecorded([project.at(theirs)]);
                let launching = project.launched_in(&own, None).expect("launches");
                assert_eq!(args_of(&launching), ["--resume", "mine"], "{theirs}");
            }
        }

        #[test]
        fn a_survivor_is_looked_for_in_the_agents_own_conversation_and_not_a_newer_one() {
            let project = Project::new();
            project.transcript("mine", &[user_line()], 1);
            project.transcript("another", &[user_line()], 2);
            project.register("alive.json", Entry::bg("another", "470bb73a"));
            let own = last(&project.at("mine"), []);
            assert_eq!(survivor_state(&project, &own), None);
            assert_eq!(survivor_state(&project, &never_launched()), None);
            project.register("alive.json", Entry::bg("mine", "470bb73a"));
            assert_eq!(survivor_state(&project, &own), Some(SurvivorState::Idle));
        }

        #[test]
        fn a_prompt_is_seen_only_once_a_conversation_of_the_agents_own_is_written_to() {
            let project = Project::new();
            let pending = agent_core::ports::AgentRecord::new(
                claude_id(),
                Some("go".parse().expect("parses")),
            );
            let pending = pending.pending().expect("a prompt");
            let seen = |own: &OwnConversation| {
                project
                    .claude
                    .acknowledged(project.work.path(), own, pending)
                    .expect("reads")
                    .is_some()
            };
            project.transcript("another", &[user_line()], 5);
            let own = last(&project.at("mine"), []);
            assert!(!seen(&own));
            assert!(!seen(&never_launched()));
            assert!(!seen(&unrecorded([project.at("another")])));
            assert!(seen(&unrecorded([])));

            project.transcript("mine", &[user_line()], 1);
            assert!(seen(&own));
            let cleared_at = |left| {
                let own = last(&project.at("cleared"), []);
                let OwnConversation::Last { current, .. } = own else {
                    panic!("in one");
                };
                last_in(current.current, [(project.at("mine"), left)])
            };
            let second = std::time::Duration::from_secs(1);
            assert!(
                seen(&cleared_at(pending.since + second)),
                "it was seen before the user cleared it away"
            );
            assert!(
                !seen(&cleared_at(pending.since - second)),
                "another agent went on in one this one had left"
            );
        }

        fn prompted(text: &str) -> String {
            crate::fixtures::typed("p", "2026-11-08T10:00:00.000Z", text)
        }

        #[test]
        fn the_activity_is_read_from_the_conversations_live_transcript_not_a_superseded_one() {
            let project = Project::new();
            project.transcript(
                "old",
                &[prompted("from the old"), continued("old", "new")],
                5,
            );
            project.transcript("new", &[prompted("from the fork")], 1);

            let read = |own: &OwnConversation| {
                project
                    .claude
                    .activity_detail(project.work.path(), own)
                    .expect("reads")
                    .and_then(|t| t.log.prompt)
            };
            let hooked = TranscriptRef::new(project.dir.join("old.jsonl").to_string_lossy());
            assert_eq!(read(&last(&hooked, [])).as_deref(), Some("from the fork"));
            assert_eq!(read(&unrecorded([])).as_deref(), Some("from the fork"));
        }

        #[test]
        fn an_interrupt_is_looked_for_in_the_live_transcript_of_the_conversation() {
            let project = Project::new();
            project.transcript("old", &[prompted("go"), continued("old", "new")], 5);
            project.transcript(
                "new",
                &[
                    prompted("go"),
                    crate::fixtures::stopped(
                        "p",
                        "2026-11-08T10:00:05.000Z",
                        "[Request interrupted by user]",
                    ),
                ],
                1,
            );
            let hooked = TranscriptRef::new(project.dir.join("old.jsonl").to_string_lossy());
            let going = going_since("2026-11-08T10:00:00.000Z");
            let probe = project.claude.probe(&hooked, &going, None).expect("reads");
            assert!(matches!(probe, Probe::Interrupted(..)), "{probe:?}");
        }
    }

    /// `previous` after its hooks reported `event` at `stamp`.
    fn hooked(previous: Option<Activity>, event: impl Into<MainEvent>, stamp: &str) -> Activity {
        Activity::next(
            previous,
            Reported::main(event)
                .interrupted_in_transcript()
                .at_transcript(Some(TranscriptRef::new("/p/s.jsonl"))),
            transcript::parse_time(stamp).expect("a time"),
        )
    }

    fn prompted_at(stamp: &str) -> Activity {
        hooked(None, MainEvent::Prompted(Input::User("go".into())), stamp)
    }

    fn standing_of(activity: &Activity) -> Standing {
        activity.probeable().expect("going").1
    }

    fn going_since(stamp: &str) -> Standing {
        standing_of(&prompted_at(stamp))
    }

    #[test]
    fn launches_report_every_state_change_through_the_agent_binary() {
        let settings: serde_json::Value = serde_json::from_str(&launch_settings(
            Path::new("/my bin/agent"),
            "fix",
            &[PathBuf::from("/tmp")],
        ))
        .expect("json");
        let command = settings
            .pointer("/hooks/Stop/0/hooks/0/command")
            .and_then(serde_json::Value::as_str);
        assert_eq!(command, Some("'/my bin/agent' event fix"));
        assert_eq!(
            settings
                .pointer("/hooks/Notification/0/matcher")
                .and_then(serde_json::Value::as_str),
            Some("elicitation_dialog")
        );
        assert_eq!(
            settings.pointer("/permissions/additionalDirectories/0"),
            Some(&serde_json::json!("/tmp")),
            "directories go in the settings, as --add-dir asks to trust them on every launch"
        );
    }

    #[test]
    fn hook_payloads_become_events() {
        let event = claude_event;
        let main = |e: MainEvent| Some(Reported::main(e));
        let common = |c: Common| Some(Reported::main(c));
        assert_eq!(
            event(
                r#"{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":"t1","tool_input":{"command":"cargo test\n--all"}}"#
            ),
            common(Common::ToolStarted {
                id: ToolId::new("t1"),
                tool: "Bash".into(),
                target: Some("cargo test".into())
            })
        );
        assert_eq!(
            event(
                r#"{"hook_event_name":"PermissionRequest","tool_name":"Bash","tool_input":{"command":"rm -rf tmp"}}"#
            ),
            common(Common::Asked {
                question: "Bash: rm -rf tmp".into(),
                about: About::Call {
                    tool: "Bash".into(),
                    target: Some("rm -rf tmp".into())
                }
            })
        );
        assert_eq!(
            event(
                r#"{"hook_event_name":"PreToolUse","tool_name":"AskUserQuestion","tool_use_id":"q1","tool_input":{"questions":[{"question":"Which DB?"}]}}"#
            ),
            common(Common::Asked {
                question: "Which DB?".into(),
                about: About::Tool(ToolId::new("q1"))
            })
        );
        assert_eq!(
            event(r#"{"hook_event_name":"SessionStart","source":"compact"}"#),
            main(MainEvent::Compacted)
        );
        assert_eq!(
            event(r#"{"hook_event_name":"SessionStart","source":"resume"}"#),
            main(MainEvent::Started)
        );
        assert_eq!(
            event(r#"{"hook_event_name":"StopFailure","error":"rate_limit"}"#),
            main(MainEvent::Failed("rate limit".into()))
        );
        assert_eq!(
            event(
                r#"{"hook_event_name":"UserPromptSubmit","prompt":"<agent-message from=\"a1\">done</agent-message>"}"#
            ),
            main(MainEvent::Prompted(Input::Notification))
        );
    }

    #[test]
    fn subagent_payloads_say_which_subagent_they_came_from() {
        let event = claude_event;
        let a1 = |e: SubagentEvent| Some(Reported::subagent(AgentId::new("a1"), e));
        let a1_common = |c: Common| Some(Reported::subagent(AgentId::new("a1"), c));
        assert_eq!(
            event(
                r#"{"hook_event_name":"PermissionRequest","tool_name":"Bash","agent_id":"a1","tool_input":{"command":"ls"}}"#
            ),
            a1_common(Common::Asked {
                question: "Bash: ls".into(),
                about: About::Call {
                    tool: "Bash".into(),
                    target: Some("ls".into())
                }
            })
        );
        assert_eq!(
            event(r#"{"hook_event_name":"SubagentStart","agent_id":"a1","agent_type":"Explore"}"#),
            a1(SubagentEvent::Started {
                kind: "Explore".into()
            })
        );
        assert_eq!(
            event(r#"{"hook_event_name":"SubagentStop","agent_id":"a1"}"#),
            a1(SubagentEvent::Stopped)
        );
        assert_eq!(
            event(
                r#"{"hook_event_name":"PostToolUse","tool_name":"Agent","agent_id":null,"tool_use_id":"t9","tool_input":{"subagent_type":"general-purpose","description":"review"},"tool_response":{"status":"async_launched","agentId":"a1","description":"Adversarial review"}}"#
            ),
            a1(SubagentEvent::Launched {
                tool: ToolId::new("t9"),
                kind: "general-purpose".into(),
                description: "Adversarial review".into()
            })
        );
        assert_eq!(
            event(
                r#"{"hook_event_name":"Stop","agent_id":null,"last_assistant_message":"Waiting.","background_tasks":[{"id":"a1","type":"subagent","status":"running","agent_type":"Explore","description":"look"},{"id":"s1","type":"shell","status":"running","command":"cargo test","description":"tests"},{"id":"a2","type":"subagent","status":"completed"}]}"#
            ),
            Some(Reported::main(MainEvent::Finished {
                summary: Some("Waiting.".into()),
                running: vec![Background {
                    id: AgentId::new("a1"),
                    kind: "Explore".into(),
                    description: Some("look".into())
                }],
                commands: CommandListing::Listed(vec![shell("s1", "cargo test", Some("tests"))])
            }))
        );
    }

    fn shell(id: &str, command: &str, description: Option<&str>) -> ListedCommand {
        ListedCommand {
            id: id.parse().expect("shows"),
            command: command.parse().expect("not blank"),
            description: description.map(Into::into),
        }
    }

    fn stop_listing(commands: CommandListing) -> Reported {
        Reported::main(MainEvent::Finished {
            summary: None,
            running: Vec::new(),
            commands,
        })
    }

    #[test]
    fn a_stop_lists_only_shells_that_are_still_going() {
        assert_eq!(
            claude_event(
                r#"{"hook_event_name":"Stop","background_tasks":[{"id":"s1","type":"shell","status":"completed","command":"ls"},{"id":"s2","type":"shell","command":"make"},{"id":"s3","type":"shell","status":"pending","command":"npm start"},{"id":"s4","type":"shell","status":null,"command":"top"},{"id":"m1","type":"monitor","status":"running","command":"tail"}]}"#
            ),
            Some(stop_listing(CommandListing::Listed(vec![
                shell("s2", "make", None),
                shell("s3", "npm start", None),
                shell("s4", "top", None),
            ])))
        );
    }

    #[test]
    fn an_unreadable_shell_does_not_hide_the_others() {
        assert_eq!(
            claude_event(
                r#"{"hook_event_name":"Stop","background_tasks":[7,{"id":"","type":"shell","command":"a"},{"id":"s0","type":"shell"},{"id":"s1","type":"shell","command":7},{"id":"s5","type":"shell","command":" \n "},{"id":"s2","type":"shell","command":"b"}]}"#
            ),
            Some(stop_listing(CommandListing::Listed(vec![shell(
                "s2", "b", None
            )])))
        );
    }

    #[test]
    fn a_shell_whose_id_shows_nothing_is_skipped_like_one_with_no_id() {
        for blank in ["", " ", "\\u200b", "\\u0007", "\\ufe0f"] {
            let payload = format!(
                r#"{{"hook_event_name":"Stop","background_tasks":[{{"id":"{blank}","type":"shell","command":"a"}},{{"id":"s2","type":"shell","command":"b"}}]}}"#
            );
            assert_eq!(
                claude_event(&payload),
                Some(stop_listing(CommandListing::Listed(vec![shell(
                    "s2", "b", None
                )]))),
                "{blank}"
            );
        }
    }

    #[test]
    fn a_shells_command_and_description_are_kept_whole() {
        let long = "x".repeat(SNIPPET + 40);
        let payload = format!(
            r#"{{"hook_event_name":"Stop","background_tasks":[{{"id":"s1","type":"shell","command":"{long}\nsecond","description":"first\nsecond"}}]}}"#
        );
        assert_eq!(
            claude_event(&payload),
            Some(stop_listing(CommandListing::Listed(vec![shell(
                "s1",
                &format!("{long}\nsecond"),
                Some("first\nsecond")
            )])))
        );
    }

    #[test]
    fn a_stop_without_a_readable_task_list_says_the_commands_are_unknown() {
        for payload in [
            r#"{"hook_event_name":"Stop"}"#,
            r#"{"hook_event_name":"Stop","background_tasks":null}"#,
            r#"{"hook_event_name":"Stop","background_tasks":"none"}"#,
            r#"{"hook_event_name":"Stop","background_tasks":{"id":"s1"}}"#,
        ] {
            assert_eq!(
                claude_event(payload),
                Some(stop_listing(CommandListing::Unknown)),
                "{payload}"
            );
        }
    }

    #[test]
    fn a_non_string_command_does_not_drop_a_running_subagent_and_skips_a_shell() {
        assert_eq!(
            claude_event(
                r#"{"hook_event_name":"Stop","background_tasks":[{"id":"a1","type":"subagent","status":"running","command":["x"]},{"id":"s1","type":"shell","command":["x"]}]}"#
            ),
            Some(Reported::main(MainEvent::Finished {
                summary: None,
                running: vec![Background {
                    id: AgentId::new("a1"),
                    kind: "subagent".into(),
                    description: None
                }],
                commands: CommandListing::Listed(Vec::new())
            }))
        );
    }

    #[test]
    fn a_stop_with_an_empty_task_list_lists_no_commands() {
        assert_eq!(
            claude_event(r#"{"hook_event_name":"Stop","background_tasks":[]}"#),
            Some(stop_listing(CommandListing::Listed(Vec::new())))
        );
    }

    #[test]
    fn a_subagent_stop_carrying_shells_reports_only_the_subagent_stopping() {
        assert_eq!(
            claude_event(
                r#"{"hook_event_name":"SubagentStop","agent_id":"a1","background_tasks":[{"id":"s1","type":"shell","command":"make"}]}"#
            ),
            Some(Reported::subagent(
                AgentId::new("a1"),
                SubagentEvent::Stopped
            ))
        );
    }

    #[test]
    fn hooks_only_one_side_fires_are_dropped_from_the_other() {
        let event = claude_event;
        assert_eq!(event(r#"{"hook_event_name":"Stop","agent_id":"a1"}"#), None);
        assert_eq!(event(r#"{"hook_event_name":"SubagentStop"}"#), None);
    }

    #[test]
    fn hooks_missing_an_id_they_need_are_dropped() {
        for payload in [
            r#"{"hook_event_name":"PreToolUse","tool_name":"Bash"}"#,
            r#"{"hook_event_name":"PreToolUse","tool_use_id":"t1"}"#,
            r#"{"hook_event_name":"PreToolUse","tool_use_id":"t1","tool_name":""}"#,
            r#"{"hook_event_name":"PermissionRequest","tool_input":{"command":"ls"}}"#,
            r#"{"hook_event_name":"PermissionDenied","tool_use_id":""}"#,
            r#"{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":""}"#,
            r#"{"hook_event_name":"PostToolUse","tool_input":{}}"#,
            r#"{"hook_event_name":"PostToolUseFailure"}"#,
            r#"{"hook_event_name":"SubagentStart","agent_id":""}"#,
            r#"{"hook_event_name":"Unheard","tool_use_id":"t1"}"#,
            r#"{"tool_use_id":"t1"}"#,
            "not json",
        ] {
            assert_eq!(claude_event(payload), None, "{payload}");
        }
    }

    #[test]
    fn claude_tells_of_an_interrupt_only_in_its_transcript() {
        let reported = Claude::with_program(Path::new("/h"), "/usr/bin/true".into())
            .event(r#"{"hook_event_name":"Stop"}"#, &[])
            .expect("an event");
        assert_eq!(
            reported.interrupts,
            agent_core::activity::InterruptSignal::Transcript
        );
    }

    #[test]
    fn a_conversation_resumed_in_a_moved_folder_stays_at_the_transcript_it_has() {
        let home = tempfile::tempdir().expect("a temp dir");
        let claude = Claude::with_program(home.path(), "/usr/bin/true".into());
        let projects = home.path().join(".claude/projects");
        let old = projects.join("-w--no-repo-stats");
        std::fs::create_dir_all(&old).expect("creates");
        for session in ["s0", "s1"] {
            crate::fixtures::write_at(&old, session, &[crate::fixtures::user_line()], 0);
        }
        let real = |session: &str| transcript_ref(&old.join(format!("{session}.jsonl")));
        let new = projects.join("-repos-stats");
        let promised = |session: &str| transcript_ref(&new.join(format!("{session}.jsonl")));

        let store = MemStore::default();
        let name = "stats".parse().expect("parses");
        let launched = Launched::Into {
            join: Join::Untraced,
            opens: Current {
                at: real("s1"),
                talk: Talk::Spoken,
            },
            run: Run::First {
                current: None,
                earlier: BTreeMap::from([(real("s0"), SystemTime::UNIX_EPOCH)]),
            },
        };
        let launched = Reported::main(MainEvent::Launched(launched));
        store.report(&name, launched).expect("reports");
        let hook = |hook: &str, session: &str, at: &TranscriptRef| {
            let at = at.as_str();
            let payload = format!(
                r#"{{"session_id":"{session}","transcript_path":"{at}","hook_event_name":{hook}}}"#
            );
            agent_core::ops::report(&store, &claude, &name, &payload, || Lineage::Untraced)
                .expect("reports");
            let activity = store.activity(&name).expect("reads").expect("one");
            let earlier: Vec<_> = activity.earlier().keys().cloned().collect();
            (activity.transcript().cloned().expect("in one"), earlier)
        };
        let resumed = r#""SessionStart","source":"resume""#;
        for (event, at) in [
            (resumed, promised("s1")),
            (r#""UserPromptSubmit","prompt":"more""#, real("s1")),
            (r#""Stop""#, real("s1")),
        ] {
            let now = hook(event, "s1", &at);
            assert_eq!(now, (real("s1"), vec![real("s0")]), "{event}");
        }
        let back = hook(resumed, "s0", &promised("s0"));
        assert_eq!(back, (real("s0"), vec![real("s1")]));
        let cleared = hook(r#""SessionStart","source":"clear""#, "s2", &promised("s2"));
        assert_eq!(cleared, (promised("s2"), vec![real("s0"), real("s1")]));
    }

    #[test]
    fn the_subagents_of_a_moved_agent_are_beside_the_conversations_it_was_in() {
        let home = tempfile::tempdir().expect("a temp dir");
        let work = tempfile::tempdir().expect("a temp dir");
        let claude = Claude::with_program(home.path(), "/usr/bin/true".into());
        let old = home.path().join(".claude/projects/-w--no-repo-stats");
        let id = AgentId::new("a1");
        let dir = old.join("s1/subagents");
        std::fs::create_dir_all(&dir).expect("creates");
        std::fs::write(dir.join("agent-a1.jsonl"), PROMPT_LINE).expect("writes");
        let find = |own: &OwnConversation| claude.subagent(work.path(), own, &id).expect("reads");
        let was_in = |transcript: &Path| {
            let at = transcript_ref(transcript);
            let talk = Talk::Spoken;
            last_in(Current { at, talk }, [])
        };
        assert!(find(&was_in(&old.join("s1.jsonl"))).is_some());
        assert_eq!(find(&never_launched()), None);
        let outside = home.path().join("s1.jsonl");
        assert_eq!(find(&was_in(&outside)), None);
    }

    #[test]
    fn a_denial_without_a_call_is_a_decline() {
        assert_eq!(
            claude_event(r#"{"hook_event_name":"PermissionDenied"}"#),
            Some(Reported::main(Common::Declined))
        );
    }

    #[test]
    fn one_unreadable_background_task_does_not_hide_the_others() {
        assert_eq!(
            claude_event(
                r#"{"hook_event_name":"Stop","background_tasks":[7,{"id":"","type":"subagent"},{"id":"a1","type":"subagent"}]}"#
            ),
            Some(Reported::main(MainEvent::Finished {
                summary: None,
                running: vec![Background {
                    id: AgentId::new("a1"),
                    kind: "subagent".into(),
                    description: None
                }],
                commands: CommandListing::Listed(Vec::new())
            }))
        );
    }

    #[test]
    fn fields_of_an_unexpected_shape_are_left_out_not_fatal() {
        assert_eq!(
            claude_event(
                r#"{"hook_event_name":"PostToolUse","tool_use_id":"t1","tool_input":"ls","tool_response":"done"}"#
            ),
            Some(Reported::main(Common::ToolFinished {
                id: ToolId::new("t1")
            }))
        );
        assert_eq!(
            claude_event(
                r#"{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":"t1","tool_input":{"command":7,"url":"http://x"}}"#
            ),
            Some(Reported::main(Common::ToolStarted {
                id: ToolId::new("t1"),
                tool: "Bash".into(),
                target: Some("http://x".into())
            }))
        );
    }

    #[test]
    fn line_prefixes_bound_a_long_line_and_keep_the_ones_after() {
        let text = format!("{}\nshort\nlast", "x".repeat(50));
        let read = |text: &[u8], max| -> Vec<Vec<u8>> {
            let lines = LinePrefixes::new(text, max).map(|line| Ok(line?.text));
            lines.collect::<io::Result<_>>().expect("reads")
        };
        let lines = read(text.as_bytes(), 10);
        assert_eq!(
            lines,
            [
                b"xxxxxxxxxx".to_vec(),
                b"short\n".to_vec(),
                b"last".to_vec()
            ]
        );
        assert_eq!(read(b"abcd", 4), [b"abcd".to_vec()]);
    }

    /// Gives one part at a time, with the end of the file after each.
    struct Growing(Vec<&'static [u8]>, bool);

    impl Read for Growing {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.1 = !self.1;
            if !self.1 || self.0.is_empty() {
                return Ok(0);
            }
            let part = self.0.remove(0);
            buf[..part.len()].copy_from_slice(part);
            Ok(part.len())
        }
    }

    #[test]
    fn whole_lines_stop_at_one_being_written_even_if_it_is_finished_meanwhile() {
        for max in [2, 100] {
            let growing = Growing(vec![b"one\ntwo", b"-and-half\nthree\n"], false);
            let mut seen = Vec::new();
            let each = |line: &[u8]| seen.push(line.to_vec());
            let next = read_whole_lines(io::BufReader::new(growing), 5..u64::MAX, max, each);
            assert_eq!(next.expect("reads"), 5 + 4, "{max}");
            assert_eq!(seen.len(), 1, "{max}: {seen:?}");
        }
    }

    #[test]
    fn a_user_prompt_after_a_huge_record_is_still_found() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("t.jsonl");
        let huge = "y".repeat(usize::try_from(LINE_PREFIX_BYTES).expect("fits") * 3);
        std::fs::write(&path, format!("{{\"type\":\"queue\",\"x\":\"{huge}\"}}\n"))
            .expect("writes");
        assert!(!has_user_prompt(&path).expect("reads"));
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("opens");
        std::io::Write::write_all(&mut file, br#"{"type":"user","message":{}}"#).expect("writes");
        assert!(has_user_prompt(&path).expect("reads"));
    }

    #[test]
    fn a_tail_says_whether_it_reaches_the_start() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("t.jsonl");
        std::fs::write(&path, "aaaa\nbbbb\n").expect("writes");
        let mut file = std::fs::File::open(&path).expect("opens");
        assert_eq!(
            read_tail(&mut file, 10, 100, 100).expect("reads"),
            Tail::FromStart("aaaa\nbbbb\n".into())
        );
        assert_eq!(
            read_tail(&mut file, 10, 5, 5).expect("reads"),
            Tail::Partial("bbbb\n".into())
        );
    }

    const PROMPT_LINE: &str = r#"{"type":"user","isSidechain":true,"message":{"role":"user","content":"Review the diff.\nBe harsh."}}"#;
    const CALL_LINE: &str = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Looking."},{"type":"tool_use","id":"tu1","name":"Read","input":{"file_path":"/a/b.rs"}}]}}"#;
    const RESULT_LINE: &str = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu1","content":"fn main() {}\nmore"}]}}"#;
    const LATER_LINE: &str = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"tu2","name":"Bash","input":{"command":"cargo test"}}]}}"#;

    #[test]
    fn a_subagent_transcript_reads_as_a_prompt_and_a_log() {
        assert_eq!(
            serde_json::from_str(PROMPT_LINE)
                .ok()
                .and_then(|r| prompt_of(&r))
                .as_deref(),
            Some("Review the diff.\nBe harsh.")
        );
        let text =
            format!("{PROMPT_LINE}\n{CALL_LINE}\n{RESULT_LINE}\n{LATER_LINE}\n{{\"type\":\"assi");
        let log = transcript::parse(&text).log;
        assert_eq!(log.len(), 3, "a record cut off mid-write is skipped");
        assert!(matches!(&log[0], LogEntry::Said { text, .. } if text == "Looking."));
        assert!(
            matches!(&log[2], LogEntry::Called(c) if c.state == CallState::Running && c.tool == "Bash")
        );
    }

    #[test]
    fn the_log_keeps_only_the_newest_entries() {
        let text: String = (0..transcript::LOG_ENTRIES + 5)
            .map(|i| {
                format!(
                    r#"{{"type":"assistant","message":{{"content":[{{"type":"text","text":"t{i}"}}]}}}}"#
                ) + "\n"
            })
            .collect();
        let parsed = transcript::parse(&text);
        assert_eq!(parsed.log.len(), transcript::LOG_ENTRIES);
        assert!(parsed.dropped);
        assert!(matches!(&parsed.log[0], LogEntry::Said { text, .. } if text == "t5"));
    }

    #[test]
    fn a_finished_subagent_reports_its_last_message_and_its_model_and_times() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("agent-a1.jsonl");
        let first = r#"{"type":"user","timestamp":"2026-11-08T10:00:00.000Z","message":{"content":"Do it."}}"#;
        let last = r#"{"type":"assistant","timestamp":"2026-11-08T10:06:02.000Z","message":{"content":[{"type":"text","text":"Done: all green."}]}}"#;
        std::fs::write(&path, format!("{first}\n{last}\n")).expect("writes");
        std::fs::write(
            dir.path().join("agent-a1.meta.json"),
            r#"{"finished":true,"model":"sonnet"}"#,
        )
        .expect("writes");
        let detail = read_subagent(&path).expect("reads");
        assert_eq!(
            detail.outcome,
            Outcome::Finished {
                report: Some("Done: all green.".into())
            }
        );
        assert_eq!(detail.log, [], "the report isn't also an entry");
        assert_eq!(detail.model.as_deref(), Some("sonnet"));
        assert!(!detail.truncated);
        let took = detail
            .last_heard
            .zip(detail.started)
            .map(|(end, start)| end.duration_since(start).expect("after").as_secs());
        assert_eq!(took, Some(362));

        std::fs::remove_file(dir.path().join("agent-a1.meta.json")).expect("removes");
        let running = read_subagent(&path).expect("reads");
        assert_eq!(running.outcome, Outcome::Running);
        assert_eq!(
            running.log.len(),
            1,
            "unfinished: its last words stay in the log"
        );
    }

    #[test]
    fn a_subagent_is_running_stopped_or_finished_and_never_two_at_once() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("agent-a1.jsonl");
        let meta = dir.path().join("agent-a1.meta.json");
        let first = r#"{"type":"user","timestamp":"2026-11-08T10:00:00.000Z","message":{"content":"Do it."}}"#;
        let error = r#"{"type":"assistant","isApiErrorMessage":true,"timestamp":"2026-11-08T10:00:05.000Z","message":{"content":[{"type":"text","text":"API Error: overloaded"}]}}"#;
        std::fs::write(&path, format!("{first}\n{error}\n")).expect("writes");
        assert_eq!(
            read_subagent(&path).expect("reads").outcome,
            Outcome::Stopped {
                reason: "API Error: overloaded".into()
            }
        );
        std::fs::write(&meta, r#"{"finished":true}"#).expect("writes");
        assert!(
            matches!(
                read_subagent(&path).expect("reads").outcome,
                Outcome::Finished { .. }
            ),
            "a finished subagent isn't stopped"
        );
    }

    #[test]
    fn subagents_are_found_by_id_in_any_session_and_missing_or_partial_files_dont_fail() {
        let home = tempfile::tempdir().expect("a temp dir");
        let work = tempfile::tempdir().expect("a temp dir");
        let claude = Claude::with_program(home.path(), "/usr/bin/true".into());
        let work_path = work.path().canonicalize().expect("exists");
        let id = AgentId::new("a1");
        assert_eq!(
            claude
                .subagent(&work_path, &never_launched(), &id)
                .expect("no project"),
            None
        );

        let dir = claude.project_dir(&work_path).join("sess1/subagents");
        std::fs::create_dir_all(&dir).expect("creates");
        assert_eq!(
            claude
                .subagent(&work_path, &never_launched(), &id)
                .expect("no file"),
            None
        );

        let transcript = dir.join("agent-a1.jsonl");
        std::fs::write(&transcript, format!("{PROMPT_LINE}\n{CALL_LINE}\n{{\"type"))
            .expect("writes");
        std::fs::write(dir.join("agent-a1.meta.json"), r#"{"finished":true}"#).expect("writes");
        let detail = claude
            .subagent(&work_path, &never_launched(), &id)
            .expect("reads")
            .expect("found");
        assert_eq!(
            detail.prompt.as_deref(),
            Some("Review the diff.\nBe harsh.")
        );
        assert!(matches!(detail.outcome, Outcome::Finished { .. }));
        assert_eq!(detail.log.len(), 2);

        std::fs::write(&transcript, "").expect("writes");
        let empty = claude
            .subagent(&work_path, &never_launched(), &id)
            .expect("reads")
            .expect("found");
        assert_eq!(empty.prompt, None);
        assert_eq!(empty.log, []);

        let hostile = AgentId::new("../x");
        assert_eq!(
            claude
                .subagent(&work_path, &never_launched(), &hostile)
                .expect("refused"),
            None
        );
    }

    #[test]
    fn the_tail_keeps_whole_records_widens_for_a_huge_one_and_keeps_one_on_the_edge() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let tail = |body: &str, window: u64, max: u64| {
            let path = dir.path().join("t.jsonl");
            std::fs::write(&path, body).expect("writes");
            let mut file = std::fs::File::open(&path).expect("opens");
            let tail = read_tail(&mut file, body.len() as u64, window, max).expect("reads");
            tail.text().to_string()
        };
        let body = "aaaa\nbbbb\ncccc\n";
        assert_eq!(tail(body, 100, 100), body, "the whole file");
        assert_eq!(
            tail(body, 7, 7),
            "cccc\n",
            "the partial record before is dropped"
        );
        assert_eq!(
            tail(body, 5, 5),
            "cccc\n",
            "a record starting on the edge is kept"
        );
        let huge = format!("{}\n{}\n", "x".repeat(40), "y".repeat(40));
        assert_eq!(
            tail(&huge, 10, 10),
            "",
            "one record bigger than the limit is skipped"
        );
        assert_eq!(
            tail(&huge, 10, 60),
            format!("{}\n", "y".repeat(40)),
            "the window widens until it holds one"
        );
    }

    #[test]
    fn the_newest_transcript_with_the_subagent_wins() {
        let home = tempfile::tempdir().expect("a temp dir");
        let work = tempfile::tempdir().expect("a temp dir");
        let claude = Claude::with_program(home.path(), "/usr/bin/true".into());
        let work_path = work.path().canonicalize().expect("exists");
        let project = claude.project_dir(&work_path);
        let write = |session: &str, secs: u64| {
            let dir = project.join(session).join("subagents");
            std::fs::create_dir_all(&dir).expect("creates");
            let path = dir.join("agent-a1.jsonl");
            std::fs::write(&path, PROMPT_LINE).expect("writes");
            std::fs::File::open(&path)
                .expect("opens")
                .set_modified(SystemTime::now() + std::time::Duration::from_secs(secs))
                .expect("sets mtime");
        };
        write("zzz-old", 1);
        write("aaa-new", 5);
        write("mmm-older", 0);
        let found = claude
            .subagent_file(&work_path, &never_launched(), &AgentId::new("a1"))
            .expect("reads")
            .expect("found");
        assert!(found.to_string_lossy().contains("aaa-new"));
    }

    #[test]
    fn every_event_says_which_transcript_its_session_writes() {
        let payload = |extra: &str| {
            format!(
                r#"{{"hook_event_name":"UserPromptSubmit","prompt":"hi","transcript_path":"/p/s.jsonl"{extra}}}"#
            )
        };
        let transcript = |payload: &str| {
            claude_event(payload)
                .expect("an event")
                .conversation
                .map(|conversation| conversation.at)
        };
        let named = Some(TranscriptRef::new("/p/s.jsonl"));
        assert_eq!(transcript(&payload("")), named);
        assert_eq!(
            transcript(r#"{"hook_event_name":"SessionEnd","transcript_path":""}"#),
            None,
            "an empty path names nothing"
        );
        let tool = |extra: &str| {
            format!(
                r#"{{"hook_event_name":"PreToolUse","tool_use_id":"t","tool_name":"Bash","transcript_path":"/p/s.jsonl"{extra}}}"#
            )
        };
        assert_eq!(transcript(&tool(r#","agent_id":"a1""#)), named);
        assert_eq!(transcript(&tool("")), named);
    }

    #[test]
    fn the_activity_is_read_from_the_agents_own_transcript_and_no_other() {
        let home = tempfile::tempdir().expect("a temp dir");
        let work = tempfile::tempdir().expect("a temp dir");
        let claude = Claude::with_program(home.path(), "/usr/bin/true".into());
        let dir = claude.project_dir(&work.path().canonicalize().expect("exists"));
        std::fs::create_dir_all(&dir).expect("creates");
        let prompt = |text: &str| {
            format!(
                r#"{{"type":"user","promptId":"p","timestamp":"2026-11-08T10:00:00.000Z","message":{{"role":"user","content":"{text}"}}}}"#
            )
        };
        let other = claude.projects.join("other-project");
        std::fs::create_dir_all(&other).expect("creates");
        let named = other.join("named.jsonl");
        std::fs::write(&named, prompt("from the hooks")).expect("writes");
        let outside = home.path().join("elsewhere.jsonl");
        std::fs::write(&outside, prompt("from outside")).expect("writes");
        let sneaky = format!("{}/../../elsewhere.jsonl", claude.projects.display());
        std::fs::write(dir.join("found.jsonl"), prompt("from the newest")).expect("writes");

        let detail = |own: &OwnConversation| {
            claude
                .activity_detail(work.path(), own)
                .expect("reads")
                .and_then(|t| t.log.prompt)
        };
        let at = TranscriptRef::new(named.to_string_lossy());
        assert_eq!(detail(&last(&at, [])).as_deref(), Some("from the hooks"));
        assert_eq!(detail(&unrecorded([])).as_deref(), Some("from the newest"));
        assert_eq!(detail(&never_launched()), None);
        for refused in [
            "relative.jsonl",
            "/etc/passwd",
            "/nowhere/else.jsonl",
            &outside.to_string_lossy(),
            sneaky.as_str(),
        ] {
            assert_eq!(
                detail(&last(&TranscriptRef::new(refused), [])),
                None,
                "{refused} isn't a transcript to read"
            );
        }
    }

    mod command_output {
        use super::*;
        use agent_core::ports::Cut;

        struct Setup {
            _home: tempfile::TempDir,
            _tasks: tempfile::TempDir,
            claude: Claude,
            transcript: TranscriptRef,
            output: PathBuf,
        }

        fn task() -> TaskId {
            "b1".parse().expect("visible")
        }

        fn setup(announce: impl Fn(&Path) -> String) -> Setup {
            let home = tempfile::tempdir().expect("a temp dir");
            let tasks = tempfile::tempdir().expect("a temp dir");
            let mut claude = Claude::with_program(home.path(), "/usr/bin/true".into());
            claude.tasks = tasks.path().to_path_buf();
            let dir = tasks.path().join(format!(
                "claude-{}/-work/session/tasks",
                nix::unistd::getuid()
            ));
            std::fs::create_dir_all(&dir).expect("creates");
            let output = dir.join("b1.output");
            let project = claude.projects.join("proj");
            std::fs::create_dir_all(&project).expect("creates");
            let transcript = project.join("session.jsonl");
            std::fs::write(&transcript, announce(&output) + "\n").expect("writes");
            Setup {
                _home: home,
                _tasks: tasks,
                claude,
                transcript: TranscriptRef::new(transcript.to_string_lossy()),
                output,
            }
        }

        fn announces(output: &Path) -> String {
            let text = format!(
                "Command running in background with ID: b1. Output is being written to: {}. You will be notified",
                output.display()
            );
            format!(
                r#"{{"type":"user","toolUseResult":{{"backgroundTaskId":"b1"}},"message":{{"content":[{{"type":"tool_result","content":{}}}]}}}}"#,
                serde_json::to_string(&text).expect("json")
            )
        }

        fn read(s: &Setup) -> CommandOutput {
            s.claude
                .command_output(
                    Path::new("/unused"),
                    None,
                    &last(&s.transcript, []),
                    &task(),
                )
                .expect("reads")
        }

        #[test]
        fn the_tail_of_the_file_the_transcript_names_is_read() {
            let s = setup(announces);
            std::fs::write(&s.output, "building\ndone\n").expect("writes");
            let modified = std::fs::metadata(&s.output)
                .and_then(|m| m.modified())
                .expect("a time");
            assert_eq!(
                read(&s),
                CommandOutput::of("building\ndone\n".into(), Cut::Whole).changed_at(modified)
            );
        }

        #[test]
        fn a_file_that_has_been_removed_is_gone() {
            let s = setup(announces);
            assert_eq!(read(&s), CommandOutput::Gone);
        }

        #[test]
        fn a_transcript_that_never_names_the_command_leaves_its_output_unlocated() {
            let s = setup(|_| "{}".into());
            std::fs::write(&s.output, "x").expect("writes");
            assert_eq!(read(&s), CommandOutput::Unlocated);
        }

        #[test]
        fn a_path_outside_the_task_directory_is_an_error_and_is_never_read() {
            let elsewhere = tempfile::tempdir().expect("a temp dir");
            let secret = elsewhere.path().join("b1.output");
            std::fs::write(&secret, "secret").expect("writes");
            let s = setup(|_| announces(&secret));
            let failed = s
                .claude
                .command_output(
                    Path::new("/unused"),
                    None,
                    &last(&s.transcript, []),
                    &task(),
                )
                .expect_err("refused");
            let said = failed.to_string();
            assert!(
                said.contains("not under the task output directory"),
                "{said}"
            );
            assert!(!said.contains("secret"));
        }
    }

    mod command_output_layout {
        use super::*;
        use agent_core::ports::Cut;
        use std::os::unix::fs::symlink;

        /// A conversation as Claude Code lays it out: the transcript the hooks
        /// report in session B, the subagent transcript that announced the
        /// task in session A's `subagents/`, and the output file under a
        /// session of its own.
        struct Layout {
            _home: tempfile::TempDir,
            tasks: tempfile::TempDir,
            scratch: tempfile::TempDir,
            work: tempfile::TempDir,
            claude: Claude,
            main_in_b: TranscriptRef,
            tasks_of: PathBuf,
        }

        fn task() -> TaskId {
            "ba8zzg27b".parse().expect("visible")
        }

        fn layout() -> Layout {
            let home = tempfile::tempdir().expect("a temp dir");
            let tasks = tempfile::tempdir().expect("a temp dir");
            let scratch = tempfile::tempdir().expect("a temp dir");
            let work = tempfile::tempdir().expect("a temp dir");
            let mut claude = Claude::with_program(home.path(), "/usr/bin/true".into());
            claude.tasks = tasks.path().to_path_buf();
            let project = claude.project_dir(&work.path().canonicalize().expect("exists"));
            std::fs::create_dir_all(project.join("session-a/subagents")).expect("creates");
            let main_in_b = project.join("session-b.jsonl");
            std::fs::write(&main_in_b, "{}\n").expect("writes");
            let slug = project.file_name().expect("a slug").to_owned();
            let tasks_of = tasks
                .path()
                .join(format!("claude-{}", nix::unistd::getuid()))
                .join(slug);
            Layout {
                _home: home,
                tasks,
                scratch,
                work,
                claude,
                main_in_b: TranscriptRef::new(main_in_b.to_string_lossy()),
                tasks_of,
            }
        }

        impl Layout {
            fn output_in(&self, session: &str) -> PathBuf {
                let dir = self.tasks_of.join(session).join("tasks");
                std::fs::create_dir_all(&dir).expect("creates");
                dir.join("ba8zzg27b.output")
            }

            /// Where `session` writes the task's output when Claude Code's
            /// temporary root is `root`, as it is in a scratch directory.
            fn output_under(&self, root: &Path, session: &str) -> PathBuf {
                let dir = root
                    .join(format!("claude-{}", nix::unistd::getuid()))
                    .join(self.tasks_of.file_name().expect("a slug"))
                    .join(session)
                    .join("tasks");
                std::fs::create_dir_all(&dir).expect("creates");
                dir.join("ba8zzg27b.output")
            }

            /// The subagent transcript of session A that says the task writes
            /// to `output`, after the output the command printed first.
            fn announce(&self, session: &str, output: &Path) {
                let text = format!(
                    "warning: build failed\nCommand did not complete within its 120s timeout and was moved to the background (ID: ba8zzg27b). Output is being written to: {}. You will be notified",
                    output.display()
                );
                let line = format!(
                    r#"{{"type":"user","toolUseResult":{{"backgroundTaskId":"ba8zzg27b"}},"message":{{"content":[{{"type":"tool_result","content":{}}}]}}}}"#,
                    serde_json::to_string(&text).expect("json")
                );
                let project = self
                    .claude
                    .project_dir(&self.work.path().canonicalize().expect("exists"));
                std::fs::create_dir_all(project.join(session).join("subagents")).expect("creates");
                std::fs::write(
                    project.join(session).join("subagents/agent-1.jsonl"),
                    line + "\n",
                )
                .expect("writes");
            }

            fn read(&self) -> CommandOutput {
                self.try_read().expect("reads")
            }

            fn try_read(&self) -> Result<CommandOutput, HarnessError> {
                self.claude.command_output(
                    self.work.path(),
                    Some(self.scratch.path()),
                    &last(&self.main_in_b, []),
                    &task(),
                )
            }
        }

        fn text_of(found: &CommandOutput) -> &str {
            match found {
                CommandOutput::Tail(tail) => tail.text(),
                other => panic!("not text: {other:?}"),
            }
        }

        #[test]
        fn a_task_a_subagent_of_an_earlier_session_announced_is_found_whichever_session_holds_its_file()
         {
            for holder in [
                "session-a",
                "session-b",
                "session-0-the-process-started-under",
            ] {
                let l = layout();
                let output = l.output_in(holder);
                std::fs::write(&output, "building\n").expect("writes");
                l.announce("session-a", &output);
                assert_eq!(text_of(&l.read()), "building\n", "{holder}");
            }
        }

        #[test]
        fn a_file_that_can_only_be_reached_through_the_announcement_is_found_through_it() {
            let l = layout();
            let elsewhere = l
                .tasks_of
                .parent()
                .expect("parent")
                .join("-another-slug/s/tasks");
            std::fs::create_dir_all(&elsewhere).expect("creates");
            let output = elsewhere.join("ba8zzg27b.output");
            std::fs::write(&output, "by the record\n").expect("writes");
            assert_eq!(l.read(), CommandOutput::Unlocated, "not in this project");
            l.announce("session-b", &output);
            assert_eq!(text_of(&l.read()), "by the record\n");
        }

        #[test]
        fn a_task_in_the_scratch_directory_is_found_by_its_file_and_by_its_announcement() {
            let l = layout();
            let output = l.output_under(l.scratch.path(), "session-0");
            std::fs::write(&output, "in scratch\n").expect("writes");
            assert_eq!(text_of(&l.read()), "in scratch\n", "by its file");

            let l = layout();
            let elsewhere = l.scratch.path().join(format!(
                "claude-{}/-another-slug/s/tasks",
                nix::unistd::getuid()
            ));
            std::fs::create_dir_all(&elsewhere).expect("creates");
            let output = elsewhere.join("ba8zzg27b.output");
            std::fs::write(&output, "announced\n").expect("writes");
            l.announce("session-b", &output);
            assert_eq!(text_of(&l.read()), "announced\n", "by its announcement");
        }

        #[test]
        fn a_task_of_an_agent_launched_before_its_scratch_directory_is_still_found() {
            let l = layout();
            std::fs::write(l.output_in("session-0"), "old root\n").expect("writes");
            assert_eq!(text_of(&l.read()), "old root\n");
        }

        #[test]
        fn a_task_in_another_agents_scratch_directory_is_never_read() {
            let l = layout();
            let other = tempfile::tempdir().expect("a temp dir");
            let output = l.output_under(other.path(), "session-0");
            std::fs::write(&output, "not this agent's\n").expect("writes");
            assert_eq!(l.read(), CommandOutput::Unlocated, "not looked for");
            l.announce("session-b", &output);
            let said = l.try_read().expect_err("refused").to_string();
            assert!(
                said.contains("not under the task output directory"),
                "{said}"
            );
        }

        #[test]
        fn the_announced_file_being_gone_is_gone_and_not_unlocated() {
            let l = layout();
            let output = l.output_in("session-a");
            l.announce("session-b", &output);
            assert_eq!(l.read(), CommandOutput::Gone);
        }

        #[test]
        fn a_task_no_transcript_names_is_found_by_its_file_in_the_project() {
            let l = layout();
            std::fs::write(l.output_in("session-0"), "alone\n").expect("writes");
            assert_eq!(text_of(&l.read()), "alone\n");
        }

        #[test]
        fn a_task_with_no_file_and_no_record_is_unlocated() {
            assert_eq!(layout().read(), CommandOutput::Unlocated);
        }

        #[test]
        fn a_task_file_of_another_project_is_not_looked_for() {
            let l = layout();
            let dir = l
                .tasks_of
                .parent()
                .expect("parent")
                .join("-another-project/s/tasks");
            std::fs::create_dir_all(&dir).expect("creates");
            std::fs::write(dir.join("ba8zzg27b.output"), "x").expect("writes");
            assert_eq!(l.read(), CommandOutput::Unlocated);
        }

        #[test]
        fn a_link_in_a_newer_session_does_not_hide_the_real_file_of_an_older_one() {
            let l = layout();
            std::fs::write(l.output_in("session-old"), "real\n").expect("writes");
            let secret = l.work.path().join("secret");
            std::fs::write(&secret, "key").expect("writes");
            symlink(&secret, l.output_in("session-new")).expect("symlink");
            assert_eq!(text_of(&l.read()), "real\n");
        }

        #[test]
        fn a_link_where_the_task_would_be_is_never_read_and_leaves_it_unlocated() {
            let l = layout();
            let secret = l.work.path().join("secret");
            std::fs::write(&secret, "key").expect("writes");
            symlink(&secret, l.output_in("session-0")).expect("symlink");
            assert_eq!(l.read(), CommandOutput::Unlocated);
        }

        #[test]
        fn a_task_directory_of_another_user_is_not_served() {
            let l = layout();
            let slug = l.tasks_of.file_name().expect("a slug");
            let dir = l
                .tasks
                .path()
                .join("claude-4294967295")
                .join(slug)
                .join("s/tasks");
            std::fs::create_dir_all(&dir).expect("creates");
            std::fs::write(dir.join("ba8zzg27b.output"), "not yours\n").expect("writes");
            assert_eq!(l.read(), CommandOutput::Unlocated);
        }

        #[test]
        fn a_project_task_directory_that_cannot_be_listed_falls_back_to_the_transcripts() {
            let l = layout();
            std::fs::create_dir_all(l.tasks_of.parent().expect("parent")).expect("creates");
            std::fs::write(&l.tasks_of, "not a directory").expect("writes");
            let output = l.tasks.path().join(format!(
                "claude-{}/-elsewhere/s/tasks",
                nix::unistd::getuid()
            ));
            std::fs::create_dir_all(&output).expect("creates");
            let output = output.join("ba8zzg27b.output");
            std::fs::write(&output, "via the record\n").expect("writes");
            l.announce("session-b", &output);
            assert_eq!(text_of(&l.read()), "via the record\n");
        }

        #[test]
        fn what_was_found_by_name_is_read_again_and_a_file_that_went_is_found_gone() {
            let l = layout();
            let output = l.output_in("session-0");
            std::fs::write(&output, "first\n").expect("writes");
            assert_eq!(text_of(&l.read()), "first\n");
            std::fs::write(&output, "second\n").expect("writes");
            assert_eq!(
                text_of(&l.read()),
                "second\n",
                "the remembered path is read afresh"
            );
            std::fs::remove_file(&output).expect("removes");
            assert_eq!(
                l.read(),
                CommandOutput::Unlocated,
                "nothing left to find or to be named"
            );
        }

        #[test]
        fn a_file_among_hundreds_of_sessions_is_found() {
            let l = layout();
            for n in 0..600 {
                std::fs::create_dir_all(l.tasks_of.join(format!("s{n:04}/tasks")))
                    .expect("creates");
            }
            std::fs::write(l.output_in("s0123"), "among many\n").expect("writes");
            assert_eq!(text_of(&l.read()), "among many\n");
        }

        #[test]
        fn a_remembered_file_swapped_for_a_link_is_refused_once_and_then_forgotten() {
            let l = layout();
            let output = l.output_in("session-0");
            std::fs::write(&output, "real\n").expect("writes");
            assert_eq!(text_of(&l.read()), "real\n");
            let secret = l.work.path().join("secret");
            std::fs::write(&secret, "key").expect("writes");
            std::fs::remove_file(&output).expect("removes");
            symlink(&secret, &output).expect("symlink");
            assert!(
                l.try_read().is_err(),
                "refused once, with nothing else to go by"
            );
            assert_eq!(
                l.read(),
                CommandOutput::Unlocated,
                "then forgotten, and the link skipped"
            );
        }

        #[test]
        fn a_remembered_file_that_is_refused_falls_back_to_the_record_and_only_fails_without_one() {
            let l = layout();
            let output = l.output_in("session-0");
            std::fs::write(&output, "real\n").expect("writes");
            assert_eq!(text_of(&l.read()), "real\n");
            let good = l.tasks.path().join(format!(
                "claude-{}/-elsewhere/s/tasks",
                nix::unistd::getuid()
            ));
            std::fs::create_dir_all(&good).expect("creates");
            let good = good.join("ba8zzg27b.output");
            std::fs::write(&good, "from the record\n").expect("writes");
            l.announce("session-b", &good);
            let secret = l.work.path().join("secret");
            std::fs::write(&secret, "key").expect("writes");
            std::fs::remove_file(&output).expect("removes");
            symlink(&secret, &output).expect("symlink");
            assert_eq!(text_of(&l.read()), "from the record\n");
        }

        #[test]
        fn a_remembered_file_that_becomes_unreadable_is_an_error_when_nothing_else_names_one() {
            use std::os::unix::fs::PermissionsExt;
            let l = layout();
            let output = l.output_in("session-0");
            std::fs::write(&output, "real\n").expect("writes");
            assert_eq!(text_of(&l.read()), "real\n");
            std::fs::set_permissions(&output, std::fs::Permissions::from_mode(0o000))
                .expect("chmod");
            let failed = l.try_read();
            std::fs::set_permissions(&output, std::fs::Permissions::from_mode(0o600))
                .expect("chmod");
            assert!(failed.is_err(), "{failed:?}");
            assert_eq!(
                text_of(&l.read()),
                "real\n",
                "and it is found again once readable"
            );
        }

        #[test]
        fn a_newer_file_of_the_same_name_replaces_a_remembered_one_within_a_few_reads() {
            let l = layout();
            std::fs::write(l.output_in("session-old"), "old\n").expect("writes");
            assert_eq!(text_of(&l.read()), "old\n");
            let new = l.output_in("session-new");
            std::fs::write(&new, "new\n").expect("writes");
            std::fs::File::open(&new)
                .expect("opens")
                .set_modified(SystemTime::now() + std::time::Duration::from_secs(60))
                .expect("sets mtime");
            let seen: Vec<String> = (0..12).map(|_| text_of(&l.read()).to_string()).collect();
            assert_eq!(
                seen.first().map(String::as_str),
                Some("old\n"),
                "from memory at first"
            );
            assert_eq!(seen.last().map(String::as_str), Some("new\n"), "{seen:?}");
        }

        #[test]
        fn the_last_64_kb_of_a_big_file_is_read() {
            let l = layout();
            let lines: String = std::iter::repeat_n("0123456789abcdef\n", 20_000).collect();
            std::fs::write(l.output_in("session-0"), &lines).expect("writes");
            let CommandOutput::Tail(tail) = l.read() else {
                panic!("has text")
            };
            assert!(matches!(tail.cut(), Cut::Last { bytes: 65536, .. }));
        }

        #[test]
        fn the_output_says_when_the_file_last_changed() {
            let l = layout();
            let output = l.output_in("session-0");
            std::fs::write(&output, "x\n").expect("writes");
            let long_ago = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
            std::fs::File::options()
                .write(true)
                .open(&output)
                .expect("opens")
                .set_modified(long_ago)
                .expect("sets");
            let CommandOutput::Tail(tail) = l.read() else {
                panic!("has text")
            };
            assert_eq!(tail.changed(), Some(long_ago));
        }
    }

    mod titles {
        use super::*;

        const SESSION: &str = "3f0c5a52-0000-4000-8000-000000000001";
        const OTHER: &str = "3f0c5a52-0000-4000-8000-000000000002";

        fn title(text: &str, session: &str) -> String {
            format!(r#"{{"type":"ai-title","aiTitle":"{text}","sessionId":"{session}"}}"#) + "\n"
        }

        struct Written {
            _home: tempfile::TempDir,
            claude: Claude,
            file: PathBuf,
        }

        impl Written {
            fn new(text: &str) -> Self {
                let home = tempfile::tempdir().expect("a temp dir");
                let claude = Claude::with_program(home.path(), "/usr/bin/true".into());
                let dir = claude.projects.join("proj");
                std::fs::create_dir_all(&dir).expect("creates");
                let file = dir.join(format!("{SESSION}.jsonl"));
                std::fs::write(&file, text).expect("writes");
                Self {
                    _home: home,
                    claude,
                    file,
                }
            }

            fn append(&self, text: &str) {
                let now = std::fs::read_to_string(&self.file).expect("reads");
                std::fs::write(&self.file, now + text).expect("writes");
            }

            fn read(&self, from: Option<&ReadTo>) -> (Option<String>, ReadTo) {
                let at = TranscriptRef::new(self.file.to_string_lossy());
                let read = self.claude.title(&at, from).expect("reads").expect("there");
                (read.newest.map(String::from), read.to)
            }
        }

        #[test]
        fn the_newest_title_of_the_conversation_itself_is_read() {
            let long = format!(r#"{{"type":"user","pad":"{}"}}"#, "x".repeat(200_000)) + "\n";
            let quoted = r#"{"type":"user","text":"{\"type\":\"ai-title\"}","is":"ai-title"}"#;
            let written = Written::new(
                &[
                    &title("First", SESSION),
                    &long,
                    &title("Newest", SESSION),
                    quoted,
                    "\n",
                    &title("Copied", OTHER),
                    &title("", SESSION),
                ]
                .map(str::to_string)
                .concat(),
            );
            let (newest, to) = written.read(None);
            assert_eq!(newest.as_deref(), Some("Newest"));
            let ReadTo::Offset { bytes, .. } = &to else {
                panic!("expected Offset");
            };
            assert_eq!(*bytes, written.file.metadata().expect("there").len());
        }

        #[test]
        fn only_what_was_written_since_is_read_and_an_unfinished_line_is_left() {
            let written = Written::new(&title("First", SESSION));
            let (_, to) = written.read(None);
            assert_eq!(written.read(Some(&to)), (None, to.clone()));
            let second = title("Second", SESSION);
            let (start, rest) = second.split_at(30);
            written.append(start);
            assert_eq!(written.read(Some(&to)), (None, to.clone()));
            written.append(rest);
            assert_eq!(written.read(Some(&to)).0.as_deref(), Some("Second"));
        }

        #[test]
        fn a_long_unfinished_line_is_read_from_its_start_next_time() {
            let written = Written::new(&title("First", SESSION));
            let (_, whole) = written.read(None);
            written.append(&"x".repeat(200_000));
            let (_, to) = written.read(None);
            assert_eq!(to, whole);
            written.append(&title("Quoted", SESSION));
            assert_eq!(written.read(Some(&to)).0, None);
        }

        #[test]
        fn a_shorter_or_another_file_is_read_whole() {
            let written = Written::new(&title("First", SESSION));
            let (_, whole) = written.read(None);
            let ReadTo::Offset { file, bytes } = whole else {
                panic!("expected Offset");
            };
            let past = ReadTo::Offset {
                file,
                bytes: bytes + 1,
            };
            let other = ReadTo::Offset {
                file: "/t/other.jsonl".into(),
                bytes: 5,
            };
            for from in [past, other] {
                assert_eq!(written.read(Some(&from)).0.as_deref(), Some("First"));
            }
        }

        #[test]
        fn a_conversation_with_no_transcript_has_no_title() {
            let written = Written::new("");
            std::fs::remove_file(&written.file).expect("removes");
            let at = TranscriptRef::new(written.file.to_string_lossy());
            assert_eq!(written.claude.title(&at, None).expect("looks"), None);
        }
    }

    mod probing {
        use super::*;
        use crate::fixtures::{call_started, result_of, said, stopped, typed, user, write};
        use agent_core::ports::CallSeen;

        const BEFORE: &str = "2026-11-08T10:00:00.000Z";
        const MARKER: &str = "2026-11-08T10:00:05.000Z";
        const AFTER: &str = "2026-11-08T10:00:09.000Z";

        struct Setup {
            _home: tempfile::TempDir,
            claude: Claude,
            file: PathBuf,
        }

        fn setup(lines: &[String]) -> Setup {
            let home = tempfile::tempdir().expect("a temp dir");
            let claude = Claude::with_program(home.path(), "/usr/bin/true".into());
            let dir = claude.projects.join("proj");
            std::fs::create_dir_all(&dir).expect("creates");
            let file = write(&dir, lines);
            Setup {
                _home: home,
                claude,
                file,
            }
        }

        fn since(stamp: &str) -> SystemTime {
            transcript::parse_time(stamp).expect("a time")
        }

        fn probe(s: &Setup, standing: &Standing, seen: Option<&TranscriptStamp>) -> Probe {
            let at = TranscriptRef::new(s.file.to_string_lossy());
            s.claude.probe(&at, standing, seen).expect("reads")
        }

        fn asked(s: &Setup, after: &str, seen: Option<&TranscriptStamp>) -> Probe {
            probe(s, &going_since(after), seen)
        }

        fn filler(bytes: u64) -> Vec<String> {
            let line = format!(r#"{{"type":"attachment","pad":"{}"}}"#, "x".repeat(4096));
            std::iter::repeat_n(line, usize::try_from(bytes / 4096).expect("fits")).collect()
        }

        fn marker() -> Vec<String> {
            vec![
                typed("p", BEFORE, "go"),
                said("2026-11-08T10:00:01.000Z", "On it."),
                stopped("p", MARKER, "[Request interrupted by user]"),
            ]
        }

        #[test]
        fn a_marker_later_than_the_activity_began_is_an_interrupt_whatever_bookkeeping_follows() {
            let mut lines = marker();
            lines.extend(["last-prompt", "cost-state"].map(crate::fixtures::bookkeeping));
            let s = setup(&lines);
            assert!(matches!(asked(&s, BEFORE, None), Probe::Interrupted(..)));
        }

        #[test]
        fn a_marker_from_before_the_activity_began_is_not() {
            let s = setup(&marker());
            assert!(matches!(asked(&s, AFTER, None), Probe::Older(_)));
        }

        #[test]
        fn work_after_the_marker_means_it_carried_on() {
            let mut lines = marker();
            lines.push(typed("q", AFTER, "try again"));
            let s = setup(&lines);
            assert!(matches!(asked(&s, MARKER, None), Probe::Going(_)));
        }

        #[test]
        fn the_marker_only_counts_by_its_message_id_or_as_a_lone_text_block() {
            let plain = user("p", MARKER, r#""[Request interrupted by user]""#, "");
            let with_more = user(
                "p",
                MARKER,
                r#"[{"type":"text","text":"[Request interrupted by user]"},{"type":"text","text":"and then"}]"#,
                "",
            );
            let named = user(
                "p",
                MARKER,
                r#"[{"type":"text","text":"stopped"}]"#,
                r#","interruptedMessageId":"msg_1""#,
            );
            for (record, interrupted) in [(plain, false), (with_more, false), (named, true)] {
                let s = setup(&[record]);
                assert_eq!(
                    matches!(asked(&s, BEFORE, None), Probe::Interrupted(..)),
                    interrupted
                );
            }
        }

        #[test]
        fn a_half_written_last_line_leaves_the_file_inconclusive() {
            let s = setup(&marker());
            let mut text = std::fs::read_to_string(&s.file).expect("reads");
            text.push_str(r#"{"type":"assistant","timest"#);
            std::fs::write(&s.file, &text).expect("writes");
            assert_eq!(asked(&s, BEFORE, None), Probe::Unchanged);
            std::fs::write(&s.file, text.trim_end_matches(|c| c != '\n')).expect("writes");
            assert!(matches!(asked(&s, BEFORE, None), Probe::Interrupted(..)));
        }

        #[test]
        fn more_bookkeeping_than_the_window_still_finds_the_marker_and_saves_no_stamp_without_one()
        {
            let mut lines = marker();
            lines.extend(filler(PROBE_BYTES * 2));
            let s = setup(&lines);
            assert!(matches!(asked(&s, BEFORE, None), Probe::Interrupted(..)));

            let none = setup(&[
                format!(
                    r#"{{"type":"attachment","pad":"{}"}}"#,
                    "x".repeat(usize::try_from(TAIL_BYTES).expect("fits") * 2)
                ),
                crate::fixtures::bookkeeping("last-prompt"),
            ]);
            assert_eq!(asked(&none, BEFORE, None), Probe::Unchanged);
        }

        #[test]
        fn a_file_unchanged_since_its_stamp_is_not_read_again() {
            let s = setup(&[typed("p", BEFORE, "go")]);
            let Probe::Going(stamp) = asked(&s, "2026-11-08T09:00:00.000Z", None) else {
                panic!("it went on");
            };
            assert_eq!(asked(&s, BEFORE, Some(&stamp)), Probe::Unchanged);
            let mut lines = marker();
            lines.insert(0, typed("o", "2026-11-08T09:59:00.000Z", "earlier"));
            std::fs::write(&s.file, lines.join("\n") + "\n").expect("writes");
            assert!(matches!(
                asked(&s, BEFORE, Some(&stamp)),
                Probe::Interrupted(..)
            ));
        }

        const RAN: &str = "2026-11-08T10:00:07.000Z";

        fn started(s: &Setup, seen: Option<&TranscriptStamp>) -> Probe {
            let asking = [
                Common::ToolStarted {
                    id: ToolId::new("toolu_1"),
                    tool: "Bash".into(),
                    target: None,
                },
                Common::Asked {
                    question: "Bash: make".into(),
                    about: About::Tool(ToolId::new("toolu_1")),
                },
            ]
            .into_iter()
            .fold(prompted_at(BEFORE), |activity, event| {
                hooked(Some(activity), event, BEFORE)
            });
            probe(s, &standing_of(&asking), seen)
        }

        fn asking_about(calls: &[&str]) -> Standing {
            let events = calls.iter().flat_map(|id| {
                [
                    Common::ToolStarted {
                        id: ToolId::new(*id),
                        tool: format!("mcp__{id}"),
                        target: None,
                    },
                    Common::Asked {
                        question: "Bash: make".into(),
                        about: About::Tool(ToolId::new(*id)),
                    },
                ]
            });
            standing_of(&events.fold(prompted_at(BEFORE), |activity, event| {
                hooked(Some(activity), event, BEFORE)
            }))
        }

        #[test]
        fn one_read_answers_for_every_call_asked_about() {
            let standing = asking_about(&["x", "y"]);
            let later = "2026-11-08T10:00:08.000Z";
            for (records, expected) in [
                (vec![("x", RAN), ("y", later)], [Some(RAN), Some(later)]),
                (vec![("x", RAN), ("z", later)], [Some(RAN), None]),
                (vec![("y", later)], [None, Some(later)]),
            ] {
                let started: Vec<String> = records
                    .iter()
                    .map(|(id, at)| call_started(id, at))
                    .collect();
                let probe = probe(&setup(&started), &standing, None);
                let Probe::Calls(_, seen) = &probe else {
                    panic!("{records:?}: {probe:?}");
                };
                assert_eq!(
                    ["x", "y"].map(|id| seen.of_call(&ToolId::new(id))),
                    expected.map(|at| at.map(|at| CallSeen::Started(since(at)))),
                    "{records:?}"
                );
            }
            let neither = setup(&[typed("p", MARKER, "go"), call_started("z", RAN)]);
            assert!(matches!(probe(&neither, &standing, None), Probe::Going(_)));
        }

        #[test]
        fn a_start_near_the_end_does_not_stop_the_search_for_an_earlier_one() {
            let mut lines = vec![call_started("x", RAN)];
            lines.extend(filler(PROBE_BYTES * 2));
            lines.push(call_started("y", AFTER));
            let probe = probe(&setup(&lines), &asking_about(&["x", "y"]), None);
            let Probe::Calls(_, seen) = &probe else {
                panic!("{probe:?}");
            };
            for (id, at) in [("x", RAN), ("y", AFTER)] {
                let started = Some(CallSeen::Started(since(at)));
                assert_eq!(seen.of_call(&ToolId::new(id)), started);
            }
        }

        fn seen_of(probe: &Probe) -> Option<CallSeen> {
            match probe {
                Probe::Calls(_, seen) => seen.of_call(&ToolId::new("toolu_1")),
                _ => None,
            }
        }

        fn start_of(probe: &Probe) -> Option<SystemTime> {
            match seen_of(probe)? {
                CallSeen::Started(at) => Some(at),
                CallSeen::Over(_) => None,
            }
        }

        fn call(id: &str) -> String {
            crate::fixtures::use_of(id, "Bash", r#"{"command":"make"}"#, MARKER)
        }

        #[test]
        fn a_started_call_is_found_wherever_its_record_lies_among_the_others() {
            let prompt = typed("p", BEFORE, "go");
            let ran = call_started("toolu_1", RAN);
            let other = call_started("toolu_2", AFTER);
            for lines in [
                vec![prompt.clone(), call("toolu_1"), ran.clone()],
                vec![prompt.clone(), ran.clone(), call("toolu_1")],
                vec![
                    prompt,
                    call("toolu_1"),
                    ran.clone(),
                    other,
                    said(AFTER, "Also this."),
                    crate::fixtures::bookkeeping("last-prompt"),
                ],
                vec![ran],
            ] {
                let s = setup(&lines);
                assert_eq!(start_of(&started(&s, None)), Some(since(RAN)), "{lines:?}");
            }
        }

        /// What Claude Code writes when the user turns `id` down.
        fn refused(id: &str, at: &str) -> String {
            let text = "The user doesn't want to proceed with this tool use.";
            result_of(id, text, true, at, "")
        }

        #[test]
        fn a_call_with_a_result_is_over_whatever_the_result_says_and_whatever_follows() {
            for result in [
                refused("toolu_1", RAN),
                result_of("toolu_1", "ok", false, RAN, ""),
            ] {
                let s = setup(&[
                    call("toolu_1"),
                    call_started("toolu_1", RAN),
                    result,
                    said(AFTER, "Another way, then."),
                ]);
                let over = Some(CallSeen::Over(since(RAN)));
                assert_eq!(seen_of(&started(&s, None)), over);
            }
        }

        #[test]
        fn a_refusal_that_stopped_the_turn_is_an_interrupt() {
            let s = setup(&[
                call("toolu_1"),
                refused("toolu_1", RAN),
                stopped("p", AFTER, "[Request interrupted by user for tool use]"),
            ]);
            assert!(matches!(started(&s, None), Probe::Interrupted(..)));
        }

        #[test]
        fn every_result_in_a_record_is_read() {
            let part = |id| format!(r#"{{"type":"tool_result","tool_use_id":"{id}"}}"#);
            let both = user("p", RAN, &format!("[{},{}]", part("x"), part("y")), "");
            let probe = probe(&setup(&[both]), &asking_about(&["x", "y"]), None);
            let Probe::Calls(_, seen) = &probe else {
                panic!("{probe:?}");
            };
            for id in ["x", "y"] {
                let over = Some(CallSeen::Over(since(RAN)));
                assert_eq!(seen.of_call(&ToolId::new(id)), over);
            }
        }

        #[test]
        fn only_a_whole_record_naming_the_call_and_a_time_says_it_started_or_is_over() {
            let ran = call_started("toolu_1", RAN);
            let over = refused("toolu_1", RAN);
            let aside = |record: &str| record.replacen('{', r#"{"isSidechain":true,"#, 1);
            for record in [
                call("toolu_1"),
                call_started("toolu_2", RAN),
                call_started("toolu_1", "yesterday"),
                ran.replace(r#""timestamp""#, r#""when""#),
                ran.replace("call-started", "call-queued"),
                ran[..ran.len() - 1].to_string(),
                aside(&ran),
                refused("toolu_2", RAN),
                refused("toolu_1", "yesterday"),
                over.replace("tool_result", "tool_reference"),
                over[..over.len() - 1].to_string(),
                aside(&over),
            ] {
                let s = setup(&[typed("p", MARKER, "go"), record, said(AFTER, "Hm.")]);
                let probe = started(&s, None);
                assert!(matches!(probe, Probe::Going(_)), "{probe:?}");
            }
        }

        #[test]
        fn the_latest_start_of_a_call_that_started_twice_is_the_one_given() {
            let s = setup(&[
                call_started("toolu_1", MARKER),
                call_started("toolu_1", RAN),
                call("toolu_1"),
            ]);
            assert_eq!(start_of(&started(&s, None)), Some(since(RAN)));
        }

        #[test]
        fn a_half_written_start_is_found_once_it_is_whole() {
            let s = setup(&[typed("p", MARKER, "go"), call_started("toolu_1", RAN)]);
            let whole = std::fs::read_to_string(&s.file).expect("reads");
            std::fs::write(&s.file, &whole[..whole.len() - 20]).expect("writes");
            assert_eq!(started(&s, None), Probe::Unchanged);
            std::fs::write(&s.file, whole).expect("writes");
            assert_eq!(start_of(&started(&s, None)), Some(since(RAN)));
        }

        #[test]
        fn an_activity_stopped_after_its_call_started_is_interrupted() {
            let s = setup(&[
                call("toolu_1"),
                call_started("toolu_1", RAN),
                stopped("p", AFTER, "[Request interrupted by user]"),
            ]);
            assert!(matches!(started(&s, None), Probe::Interrupted(..)));
        }

        #[test]
        fn a_start_is_looked_for_further_back_than_the_last_record_but_not_past_the_bound() {
            let transcript = |bytes| {
                let mut lines = vec![call_started("toolu_1", RAN)];
                lines.extend(filler(bytes));
                lines.push(said(AFTER, "Also this."));
                setup(&lines)
            };
            let within = transcript(PROBE_BYTES * 2);
            assert_eq!(start_of(&started(&within, None)), Some(since(RAN)));

            let beyond = transcript(TAIL_BYTES + PROBE_BYTES);
            let Probe::Going(stamp) = started(&beyond, None) else {
                panic!("it is out of reach");
            };
            assert_eq!(
                started(&beyond, Some(&stamp)),
                Probe::Unchanged,
                "reading the same end again would find no more"
            );
        }

        #[test]
        fn a_file_unchanged_since_its_stamp_is_not_read_again_for_a_start() {
            let s = setup(&[typed("p", MARKER, "go")]);
            let Probe::Going(stamp) = started(&s, None) else {
                panic!("nothing started");
            };
            assert_eq!(started(&s, Some(&stamp)), Probe::Unchanged);

            let mut lines = vec![typed("p", MARKER, "go")];
            lines.push(call_started("toolu_1", RAN));
            std::fs::write(&s.file, lines.join("\n") + "\n").expect("writes");
            assert_eq!(start_of(&started(&s, Some(&stamp))), Some(since(RAN)));
        }

        #[test]
        fn a_path_outside_the_projects_directory_is_no_transcript() {
            let s = setup(&marker());
            let outside = s
                .file
                .parent()
                .expect("a dir")
                .join("../../elsewhere.jsonl");
            std::fs::write(&outside, "").expect("writes");
            let at = TranscriptRef::new(outside.to_string_lossy());
            assert_eq!(
                s.claude
                    .probe(&at, &going_since(BEFORE), None)
                    .expect("refused quietly"),
                Probe::NoTranscript
            );
        }
    }
}
