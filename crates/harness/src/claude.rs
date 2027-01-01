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
use agent_core::conversation::OwnConversation;
use agent_core::names::{GivenTitle, Prompt};
use agent_core::ports::{
    ActivityDetail, CommandOutput, Harness, HarnessError, HarnessIcon, HarnessId, LaunchCtx,
    Launching, Log, Lookup, Maker, Outcome, PendingPrompt, Probe, ReadTo, Seen, TitleRead,
    TranscriptStamp, UsersWords, ends_with_report,
};
use agent_core::process::{LaunchSpec, quiet};
use serde::Deserialize;

use crate::background::{Found, JobId, ProcStart, Survivor};
use crate::conversation::{Chains, Conversation, SessionId};
use crate::output::{Located, Locations, OUTPUT_BYTES, OutputFile, Refusal, TaskFiles};
use crate::settings::ClaudeSettings;
use crate::shared::{NonEmpty, lost_note, reported};
use crate::stopping::{Patience, Processes};
use crate::{LONG, SNIPPET, activity, background, shared, stopping, transcript, transcript_ref};

const ASK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const STOP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
pub(super) const PS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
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
/// How much of the end of a subagent's transcript is read for its log, and
/// the most it widens to when that holds no whole record.
pub(super) const TAIL_BYTES: u64 = 1024 * 1024;
pub(super) const TAIL_BYTES_MAX: u64 = 8 * 1024 * 1024;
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
                notes.push(lost_note(ctx.session, &at));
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

pub(super) fn claude_id() -> HarnessId {
    "claude".parse().expect("valid id")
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
pub(super) fn read_whole_lines(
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

pub(super) fn contains(line: &[u8], marker: &[u8]) -> bool {
    line.windows(marker.len()).any(|window| window == marker)
}

/// Whether the user has said anything in the transcript at `path`. The
/// first user prompt comes early, so this reads little of a long file.
pub(super) fn has_user_prompt(path: &Path) -> io::Result<bool> {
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
pub(super) enum Tail {
    /// They reach the start of the file.
    FromStart(String),
    /// Older records were left unread.
    Partial(String),
}

impl Tail {
    pub(super) fn text(&self) -> &str {
        match self {
            Self::FromStart(text) | Self::Partial(text) => text,
        }
    }

    pub(super) fn reaches_start(&self) -> bool {
        matches!(self, Self::FromStart(_))
    }
}

/// The last `window` bytes of a `len` byte file, and one byte before them
/// when there is one, so a line starting exactly at the window's edge is known
/// to start there.
pub(super) struct Window {
    pub(super) bytes: Vec<u8>,
    /// Where in the file the last `window` bytes start.
    pub(super) start: u64,
}

pub(super) fn read_window(file: &mut std::fs::File, len: u64, window: u64) -> io::Result<Window> {
    let start = len.saturating_sub(window);
    let back = start.min(1);
    file.seek(SeekFrom::Start(start - back))?;
    let mut bytes = Vec::new();
    file.by_ref().take(window + back).read_to_end(&mut bytes)?;
    Ok(Window { bytes, start })
}

/// `path` resolved through links, with where it lies under `root` (resolved
/// too), or `None` when it isn't under it.
pub(super) fn resolved_inside(root: &Path, path: &Path) -> io::Result<Option<(PathBuf, PathBuf)>> {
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
pub(super) fn read_tail(
    file: &mut std::fs::File,
    len: u64,
    mut window: u64,
    max: u64,
) -> io::Result<Tail> {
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
pub(super) fn text_of(content: &serde_json::Value) -> String {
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
pub(super) const NOTIFICATION_PREFIXES: &[&str] = &["<agent-message", "<task-notification"];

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
pub(super) fn claude_event(payload: &str) -> Option<Reported> {
    let Payload {
        agent_id,
        transcript_path,
        hook,
    } = serde_json::from_str(payload).ok()?;
    let agent = agent_id.map(AgentId::new);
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
        } => pre_tool_use(ToolId::new(tool_use_id), tool_name.into(), &tool_input),
        Hook::PostToolUse {
            tool_use_id,
            tool_input,
            tool_response,
        } => post_tool_use(ToolId::new(tool_use_id), &tool_input, tool_response.get()),
        Hook::PostToolUseFailure { tool_use_id }
        | Hook::PermissionDenied {
            tool_use_id: Some(tool_use_id),
        } => Routed::Common(Common::ToolFinished {
            id: ToolId::new(tool_use_id),
        }),
        Hook::PermissionDenied { tool_use_id: None } => Routed::Common(Common::Declined),
        // Its question already arrived with its PreToolUse.
        Hook::PermissionRequest { tool_name, .. } if tool_name.as_str() == "AskUserQuestion" => {
            return None;
        }
        Hook::PermissionRequest {
            tool_name,
            tool_input,
        } => permission_request(tool_name.into(), &tool_input),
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
        (Routed::Common(event), agent) => reported(agent, event),
        (Routed::Main(event), None) => Reported::main(event),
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
        AgentId::new(launched.clone()),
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
mod tests;
