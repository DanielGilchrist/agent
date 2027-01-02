use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::activity::{
    Activity, AgentId, Current, Launched, MainEvent, Move, Reported, Run, Standing, TaskId,
    TranscriptRef,
};
use crate::branches::{
    Backing, Base, BranchAge, BranchState, LocalBranch, RemoteBranch, RepoRefs, RepoWorktrees,
    Trunk, WorktreeStart,
};
use crate::changes::{BranchLog, Change, Compared, DiffBase, FileDiff, RangeFiles, WorktreeFacts};
use crate::contents::own_repo::Stage;
use crate::contents::{NestedRepo, Unsaved};
use crate::conversation::OwnConversation;
use crate::model::{self, Group, Head, Running};
use crate::names::{
    BranchName, GivenTitle, HarnessId, HostName, NameLimit, Prompt, PullRequest, SessionName,
};
use crate::paths::{AgentWorktree, RepoRoot, Searchable};
use crate::process::{CommandError, LaunchSpec};
use crate::pulls::{Fetch, Heard, PullChecks, PullRequestHead};
use crate::record::{AgentRecord, PendingPrompt, Seen};
use crate::revision::{BranchBase, BranchRange, CommitSha, DiffRange, ReadRange};
use crate::sentence::Sentence;
use crate::sessions::{
    Attachment, Began, ClientId, Extent, Liveness, Observation, PaneCommand, Rendering,
    SessionInfo, Sighting, WhenDown, Window, Word,
};
use crate::tenancy::{Deletable, DeletableSession, OwnName};
use crate::transcript::{
    ActivityDetail, CommandOutput, ConversationHistory, Log, Probe, ReadTo, TitleRead,
    TranscriptStamp,
};

pub trait Worktrees: Send + Sync {
    /// The repo containing `dir`, or `None` when it isn't in one.
    fn repo_of(&self, dir: Searchable<'_>) -> Result<Option<RepoRoot>, CommandError>;
    fn worktrees(&self, repo: &RepoRoot) -> Result<RepoWorktrees, CommandError>;
    fn head(&self, checkout: &model::Checkout) -> Result<Head, CommandError>;
    /// `None` when the repo has no commit to start from.
    fn base(&self, repo: &RepoRoot) -> Result<Option<Base>, CommandError>;
    fn add_worktree(
        &self,
        repo: &RepoRoot,
        at: &AgentWorktree,
        start: &WorktreeStart,
    ) -> Result<(), CommandError>;
    fn prune_worktrees(&self, repo: &RepoRoot) -> Result<(), CommandError>;
    /// Modified, staged and untracked files in a worktree.
    fn dirty_files(&self, checkout: &model::Checkout) -> Result<usize, CommandError>;
    /// Commits reachable from the worktree's HEAD but from no branch or
    /// remote ref (work on a detached HEAD).
    fn unreachable_commits(&self, checkout: &model::Checkout) -> Result<usize, CommandError>;
    /// The local branches created in `worktree` while it existed, read from
    /// reflogs, which `git worktree prune` deletes with the worktree's
    /// admin dir: call it before. A branch counts when its own reflog
    /// starts with its creation and the worktree's HEAD reflog shows HEAD
    /// arriving on it at the same commit within a second of that (`git
    /// checkout -b`, `git switch -c`, `git worktree add -b`). Renames of the
    /// checked-out branch are followed. Missing or expired reflogs leave a
    /// branch out, never in.
    fn created_branches(&self, worktree: &AgentWorktree) -> Result<Vec<LocalBranch>, CommandError>;
    /// Whether `branch` existed before `worktree` was made, read from the
    /// same reflogs as [`Worktrees::created_branches`], so call it before pruning
    /// too. Only a complete record of the worktree's first entry and an
    /// older entry in the branch's own log prove it.
    fn branch_age(
        &self,
        worktree: &AgentWorktree,
        branch: &BranchName,
    ) -> Result<BranchAge, CommandError>;
}

pub trait Refs: Send + Sync {
    /// The repo's local branches and the branches on origin it knows of,
    /// from its refs alone: nothing is fetched. The trunk is as
    /// [`Refs::trunk`] gives it.
    fn refs(&self, repo: &RepoRoot) -> Result<RepoRefs, CommandError>;
    fn local_branch(
        &self,
        repo: &RepoRoot,
        branch: &BranchName,
    ) -> Result<Option<LocalBranch>, CommandError>;
    fn remote_branch(
        &self,
        repo: &RepoRoot,
        branch: &BranchName,
    ) -> Result<Option<RemoteBranch>, CommandError>;
    /// Fetches one ref from origin into its remote-tracking branch, so a
    /// branch pushed since the last fetch, or a pull request's head, can
    /// be found. A ref origin lacks is nothing fetched, not a failure.
    fn fetch(&self, repo: &RepoRoot, what: &Fetch) -> Result<(), CommandError>;
    fn branch_state(
        &self,
        repo: &RepoRoot,
        branch: &BranchName,
    ) -> Result<BranchState, CommandError>;
    fn delete_branch(&self, repo: &RepoRoot, branch: LocalBranch) -> Result<(), CommandError>;
    /// Drops the tracking refs of branches origin no longer has. Does nothing
    /// without an origin.
    fn prune(&self, repo: &RepoRoot) -> Result<(), CommandError>;
    /// The local branches by name, but for the trunk and those checked out in
    /// any worktree.
    fn deletable(&self, repo: &RepoRoot) -> Result<Vec<(LocalBranch, Backing)>, CommandError>;
    fn trunk(&self, repo: &RepoRoot) -> Result<Trunk, CommandError>;
}

pub trait NestedRepos: Send + Sync {
    /// What deleting the directory `repo` is in would lose of it. Commits and
    /// stashes kept in a git directory outside that one aren't lost. Commits
    /// only a remote on this machine has are, since that can go too.
    fn unsaved(&self, repo: &NestedRepo) -> Result<Option<Unsaved>, CommandError>;
    /// Fails unless git takes the directory of `repo` for a main worktree that
    /// keeps its commits in its own `.git`.
    fn check_whole(&self, repo: &NestedRepo) -> Result<(), CommandError>;
    /// Makes a repo in the directory `at`, as the user's own config says to
    /// there. What it says of where the repo goes next (`includeIf "gitdir:"`)
    /// isn't followed.
    fn init(&self, at: &Stage) -> Result<(), CommandError>;
}

pub trait Diffs: Send + Sync {
    /// What a worktree has done since it forked, without taking locks the
    /// agent working in it might need. The base is what `stacked` has for the
    /// branch that is checked out, or origin's default branch when it has
    /// none, that is gone, or the default is nearer, as in
    /// [`Diffs::range_log`]. [`WorktreeFacts::compared`] says which, and is
    /// what the log and the diffs of the same page are read against.
    fn facts(
        &self,
        checkout: &model::Checkout,
        stacked: &BTreeMap<BranchName, BranchBase>,
    ) -> Result<WorktreeFacts, CommandError>;
    /// The commits `compared` has on top of its base, and the worktree's
    /// uncommitted files. Slow on a big repo: call it off the UI thread.
    fn branch_log(
        &self,
        checkout: &model::Checkout,
        compared: &Compared,
    ) -> Result<BranchLog, CommandError>;
    /// The files commit `sha` changed, each with its diff against its
    /// first parent. Slow on big commits: call it off the UI thread.
    fn commit_diff(
        &self,
        checkout: &model::Checkout,
        sha: &CommitSha,
    ) -> Result<Vec<(Change, FileDiff)>, CommandError>;
    /// `change`'s file against `base`. A new untracked file is shown whole.
    /// Slow on big diffs: call it off the UI thread.
    fn file_diff(
        &self,
        checkout: &model::Checkout,
        change: &Change,
        base: &DiffBase,
    ) -> Result<FileDiff, CommandError>;
    /// Slow on a big range: call it off the UI thread.
    fn range_changes(&self, repo: &RepoRoot, range: &DiffRange)
    -> Result<RangeFiles, CommandError>;
    fn range_file_diff(
        &self,
        repo: &RepoRoot,
        range: &ReadRange,
        change: &Change,
    ) -> Result<FileDiff, CommandError>;
    /// The commits of `range`, newest first. They and the files of the range
    /// are read against origin's default branch when the head was moved onto
    /// it off the range's own base, or shares nothing with that.
    /// [`BranchLog::base`] and [`RangeFiles::read`] say which.
    fn range_log(&self, repo: &RepoRoot, range: &BranchRange) -> Result<BranchLog, CommandError>;
}

pub trait Vcs: Worktrees + Refs + NestedRepos + Diffs {}

impl<T: Worktrees + Refs + NestedRepos + Diffs> Vcs for T {}

/// The code host, for what git alone can't answer.
pub trait Forge: Send + Sync {
    /// The branch a pull request was opened from, and whether from a fork.
    fn pull_request_head(&self, pr: &PullRequest) -> Result<PullRequestHead, CommandError>;
    /// The pull request of each of `branches` that has one, by
    /// [`BranchPullRequest::local_branch`](crate::pulls::BranchPullRequest::local_branch): a `pr/N` branch is pull
    /// request N from a fork, any other the one opened from it in `repo`.
    fn branch_pull_requests(&self, repo: &RepoRoot, branches: &[BranchName]) -> Heard;
    /// The CI checks on `pr`'s head commit and its review threads.
    fn pull_request_checks(
        &self,
        repo: &RepoRoot,
        pr: &PullRequest,
    ) -> Result<PullChecks, CommandError>;
}

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    #[error("{context}: {source}")]
    Io {
        context: Sentence,
        #[source]
        source: io::Error,
    },
    #[error("couldn't detach client {client}: {reason}")]
    Detach { client: ClientId, reason: String },
    /// Starting a session failed and it is live: another start won, or its
    /// host came up late.
    #[error("{}", self.told())]
    Live(SessionName),
    /// The session that was to be stopped or deleted is gone, or was started
    /// again since.
    #[error("{}", self.told())]
    Replaced(SessionName),
}

impl HostError {
    /// What it says, with the agent it is about kept apart.
    pub fn told(&self) -> Sentence {
        match self {
            Self::Io { context, source } => context.clone().then(&format!(": {source}")),
            Self::Detach { .. } => self.to_string().into(),
            Self::Live(name) => Sentence::opening(name, " is already running"),
            Self::Replaced(name) => Sentence::opening(name, " is gone or was started again since"),
        }
    }
}

/// Hosts whose sessions accept several clients can report and detach them.
pub trait ClientControl: Send + Sync {
    /// The windows of every running session. Clients of `own` and of
    /// anything it spawned are not windows, nor are the previews of any TUI.
    /// Closing them (`detach`) is what moving the session here does. A
    /// session that ends during the look is left out.
    fn windows(&self, own: Option<ClientId>) -> Result<Vec<Sighting>, HostError>;
    /// Closes the windows.
    fn detach(&self, windows: &[Window]) -> Result<(), HostError>;
}

/// The word of the program in a session that was just started. Dropping it
/// leaves the program to carry on unheard.
pub trait Handover: std::fmt::Debug + Send + Sync {
    /// Blocks until the program hands over, or fails and its session is over,
    /// `within` at the longest.
    fn wait(self: Box<Self>, within: Duration) -> Began;
}

/// A session no host can start while this is held.
pub trait Reserved {
    fn delete(self: Box<Self>) -> Result<(), HostError>;
}

pub trait SessionHost: Send + Sync {
    /// What the host accepts as a session name.
    fn name_limit(&self) -> NameLimit;
    fn sessions(&self) -> Result<Vec<SessionInfo>, HostError>;
    /// Which sessions are alive, from the host's own listing alone: no
    /// session is asked where its terminal is. A host that doesn't answer
    /// within `within` is an error, so a prompt never waits on it.
    fn liveness(&self, within: Duration) -> Result<Vec<(SessionName, Liveness)>, HostError>;
    /// Attach to an existing session in the foreground.
    fn attach(&self, name: &SessionName, how: Attachment, when_down: WhenDown) -> LaunchSpec;
    /// Observe a live session without joining it.
    fn observe(&self, name: &SessionName) -> Result<Observation, HostError>;
    /// Create `name` running `pane`, replacing a dead session of the same
    /// name. Over a live one it fails with [`HostError::Live`].
    fn create(&self, name: &HostName, pane: &PaneCommand) -> Result<Word, HostError>;
    /// Run `name` with no client attached. A live session is left alone.
    /// Otherwise it starts with the pane its last `create` set up.
    fn start_detached(&self, name: &SessionName) -> Result<Word, HostError>;
    /// Stop a session. It can be resurrected later. Another start of its
    /// name that is running is left, and is [`HostError::Replaced`].
    fn kill(&self, session: &Running) -> Result<(), HostError>;
    /// Keeps a session that isn't running from being started until what this
    /// returns is dropped. It stays listed as exited, and starting it fails.
    /// One that is running, gone or another start is left, and is
    /// [`HostError::Replaced`].
    fn reserve(&self, session: &DeletableSession) -> Result<Box<dyn Reserved + '_>, HostError>;
    /// Raw input for the session's focused pane.
    fn write(&self, name: &SessionName, bytes: &[u8]) -> Result<(), HostError>;
    fn screen(
        &self,
        name: &SessionName,
        extent: Extent,
        rendering: Rendering,
    ) -> Result<String, HostError>;
    fn clients(&self) -> Option<&dyn ClientControl>;
    /// The session this host runs the caller in, read from the environment
    /// variable the host sets for its programs. `var` reads one variable.
    fn own_session(&self, var: &dyn Fn(&str) -> Option<String>) -> Option<SessionName>;
    /// Environment variables to drop so a client can run inside the host.
    fn nesting_env(&self) -> Vec<String>;
}

pub struct LaunchCtx<'a> {
    pub session: &'a SessionName,
    pub workdir: &'a Path,
    pub conversation: &'a OwnConversation,
    pub bootstrap: Option<&'a Prompt>,
    /// The agent binary. Harnesses with hooks report through it with
    /// `<report> event <session>`, the hook's JSON payload on stdin.
    pub report: &'a Path,
    /// The agent's own directory for temporary files, its `TMPDIR`, which
    /// the harness lets it write to as freely as its working directory. A
    /// harness keeps its own temporary files there too where it can be told
    /// to, so they go when the agent is removed.
    pub scratch: Option<&'a Path>,
    /// Optional model override chosen for this agent.
    pub model: Option<&'a crate::names::ModelName>,
}

/// Whether a harness reports its own startup event once ready for input.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Startup {
    #[default]
    Reports,
    /// The harness emits no event when idle on launch or resume, so `agent`
    /// transitions the session directly to live once the launch is recorded.
    Silent,
}

/// How to start a harness, and the conversation it opens, which the harness
/// settles before it starts. The command to run only comes out by storing that,
/// so no agent runs in a conversation that isn't known to be its own.
#[derive(Debug)]
pub struct Launching {
    spec: LaunchSpec,
    opens: Current,
    startup: Startup,
}

impl Launching {
    pub fn new(spec: LaunchSpec, opens: Current) -> Self {
        Self {
            spec,
            opens,
            startup: Startup::Reports,
        }
    }

    #[must_use]
    pub fn silent(mut self) -> Self {
        self.startup = Startup::Silent;
        self
    }

    #[cfg(any(test, feature = "testing"))]
    pub fn spec(&self) -> &LaunchSpec {
        &self.spec
    }

    #[cfg(any(test, feature = "testing"))]
    pub fn opens(&self) -> &Current {
        &self.opens
    }

    #[cfg(any(test, feature = "testing"))]
    pub fn startup(&self) -> Startup {
        self.startup
    }

    /// Reports the conversation, then stores `record` in place of `read` with
    /// it, so a first launch that fails at either leaves the record never
    /// launched. When another start replaced `read` meanwhile, only the
    /// conversation is added to that start's record, whose prompt isn't this
    /// launch's. `None` when `name` has no record any more.
    pub(crate) fn recorded(
        self,
        store: &dyn Store,
        name: &SessionName,
        run: Run,
        mut read: AgentRecord,
        mut record: AgentRecord,
    ) -> Result<Option<LaunchSpec>, StoreError> {
        let launched = Launched::Into {
            join: self.spec.join(),
            opens: self.opens.clone(),
            run,
        };
        store.report(name, Reported::main(MainEvent::Launched(launched)))?;
        if self.startup == Startup::Silent {
            store.report(name, Reported::main(MainEvent::Ready))?;
        }
        loop {
            record.launch_into(self.opens.at.clone());
            match store.replace_record(name, Some(&read), &record)? {
                Replaced::Done => return Ok(Some(self.spec)),
                Replaced::Changed => {}
            }
            let Some(theirs) = store.record(name)? else {
                return Ok(None);
            };
            record = theirs.clone();
            read = theirs;
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{context}: {source}")]
pub struct HarnessError {
    pub context: String,
    #[source]
    pub source: io::Error,
}

/// Whether a harness process that outlived its session is mid-task. Stopping
/// a later one interrupts more.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SurvivorState {
    Idle,
    Busy,
}

/// How a harness stops a process it found. The harness builds one that
/// holds whatever it needs to do that, so nothing else can stop the process.
pub trait Stop: Send {
    /// Stops the process and returns once it has exited, or says why it
    /// hasn't.
    fn stop(self: Box<Self>) -> Result<(), HarnessError>;
}

/// A harness process still running after its session was killed, and the
/// means to stop it.
pub struct Survivor {
    state: SurvivorState,
    process: Box<dyn Stop>,
}

impl Survivor {
    pub fn new(state: SurvivorState, process: Box<dyn Stop>) -> Self {
        Self { state, process }
    }

    pub fn state(&self) -> SurvivorState {
        self.state
    }

    pub fn stop(self) -> Result<(), HarnessError> {
        self.process.stop()
    }
}

impl fmt::Debug for Survivor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Survivor")
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

/// What looking for a conversation's leftover process found.
#[derive(Debug)]
pub enum Lookup {
    Survivor(Survivor),
    /// A process of the conversation is alive but can't be stopped yet, as
    /// when the harness hasn't noticed its terminal went. It may become a
    /// survivor, or exit.
    NotYet(SurvivorState),
    /// A process of the conversation is alive in a terminal somewhere other
    /// than the agent's checkout, which nothing here can stop.
    Elsewhere,
    Gone,
}

impl Lookup {
    /// Whether what is there is mid-task, if anything is there.
    pub fn state(&self) -> Option<SurvivorState> {
        match self {
            Self::Survivor(survivor) => Some(survivor.state),
            Self::NotYet(state) => Some(*state),
            Self::Elsewhere | Self::Gone => None,
        }
    }

    /// Whether what is there is mid-task, if it is something that can be
    /// stopped now.
    pub fn stoppable_state(&self) -> Option<SurvivorState> {
        match self {
            Self::Survivor(survivor) => Some(survivor.state),
            Self::NotYet(_) | Self::Elsewhere | Self::Gone => None,
        }
    }
}

/// Who made what is at a path in an agent's scratch directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Maker {
    /// The harness, for itself, along with anything under it.
    Harness,
    /// The agent, or not only the harness.
    Agent,
}

/// PNG icon variants for a harness, chosen by terminal backdrop and agent
/// liveness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HarnessIcon {
    pub dark_active: &'static [u8],
    pub dark_dim: &'static [u8],
    pub light_active: &'static [u8],
    pub light_dim: &'static [u8],
}

/// Fixed 3-character ASCII tag shown in `[tag]` when inline icons aren't used,
/// so every row's harness column is the same width.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HarnessTag([u8; 3]);

impl HarnessTag {
    pub const fn new(bytes: [u8; 3]) -> Self {
        assert!(
            bytes[0].is_ascii_graphic()
                && bytes[1].is_ascii_graphic()
                && bytes[2].is_ascii_graphic()
        );
        Self(bytes)
    }

    pub fn from_id(id: &HarnessId) -> Self {
        let mut out = [b' '; 3];
        for (slot, byte) in out.iter_mut().zip(id.as_str().bytes()) {
            if byte.is_ascii_graphic() {
                *slot = byte;
            }
        }
        Self(out)
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).expect("ascii tag")
    }
}

/// A coding agent (Claude Code, …): how to start or resume it in a worktree
/// and how to type into it.
pub trait Harness: Send + Sync {
    fn id(&self) -> &HarnessId;
    /// A human name, e.g. "Claude Code" or "Antigravity".
    fn label(&self) -> &'static str;
    /// Fixed 3-character tag for text-only harness indicators.
    fn tag(&self) -> HarnessTag {
        HarnessTag::from_id(self.id())
    }
    /// Optional PNG icon variants for terminals that support inline graphics.
    fn icon(&self) -> Option<HarnessIcon> {
        None
    }
    /// What the user is told to expect when an agent is first started in a new
    /// repo.
    fn new_repo_notice(&self) -> Option<&'static str> {
        None
    }
    /// Who made what is at `inside`, a path within a scratch directory.
    fn maker(&self, _inside: &Path) -> Maker {
        Maker::Agent
    }
    /// The program `launch` starts, as a path or a name to find on the
    /// `PATH`. Nothing is created or stopped for a launch it is missing for.
    fn program(&self) -> &OsStr;
    /// Resume the agent's own conversation if there is one, otherwise start a
    /// new one. One that was spoken in and whose transcript is gone is noted in
    /// the spec, and never replaced by another found in the folder. Either way `bootstrap`, if
    /// any, is sent as the next prompt.
    fn launch(&self, ctx: &LaunchCtx<'_>) -> Result<Launching, HarnessError>;
    /// What a hook payload reported through `agent event` means, if it's
    /// anything the TUI shows. `known` are the conversations the agent was in,
    /// the last first, for a harness that can say where one will be before it
    /// is there. Reads files.
    fn event(&self, _payload: &str, _known: &[&TranscriptRef]) -> Option<Reported> {
        None
    }
    /// Whether the conversation recorded at `from` went on at `to`, for a
    /// harness that can move one to another process. Reads files.
    fn continued(&self, from: &TranscriptRef, to: &TranscriptRef) -> bool {
        let _ = (from, to);
        false
    }
    /// Evidence the agent was active after `pending` was recorded, so it has
    /// seen the prompt.
    fn acknowledged(
        &self,
        workdir: &Path,
        own: &OwnConversation,
        pending: &PendingPrompt,
    ) -> Result<Option<Seen>, HarnessError>;
    /// The bytes that type `prompt` into a running agent and submit it.
    fn submit(&self, prompt: &Prompt) -> Vec<u8>;
    /// The bytes that make a running agent attach the image on the clipboard
    /// of the machine it runs on to its prompt, which the agent reads itself,
    /// or `None` for a harness with no such key.
    fn paste_image(&self) -> Option<Vec<u8>>;
    /// A one-shot, non-interactive answer to `question` from the harness's
    /// quickest model (`claude -p`, `codex exec`, …), or `None` if it can't
    /// answer one-off questions. May take seconds: call it off the UI thread.
    fn ask(&self, question: &Prompt) -> Result<Option<String>, HarnessError> {
        let _ = question;
        Ok(None)
    }
    /// The process still running the agent's conversation after its session
    /// was killed, for a harness that keeps one. The default is right for a
    /// harness whose process dies with its session. Reads files: call it off
    /// the UI thread. `workdir` is the agent's, `None` when it isn't known.
    fn survivor(
        &self,
        workdir: Option<&Path>,
        own: &OwnConversation,
    ) -> Result<Lookup, HarnessError> {
        let _ = (workdir, own);
        Ok(Lookup::Gone)
    }
    /// What subagent `id` of the agent working in `workdir` was told and has
    /// done, or `None` when the harness keeps no record of it (yet). Reads
    /// files: call it off the UI thread.
    fn subagent(
        &self,
        workdir: &Path,
        own: &OwnConversation,
        id: &AgentId,
    ) -> Result<Option<Log>, HarnessError> {
        let _ = (workdir, own, id);
        Ok(None)
    }
    /// The agent's current activity, cut at its last prompt, or `None` when the
    /// harness keeps no record of one. Reads files: call it off the UI thread.
    fn activity_detail(
        &self,
        workdir: &Path,
        own: &OwnConversation,
    ) -> Result<Option<ActivityDetail>, HarnessError> {
        let _ = (workdir, own);
        Ok(None)
    }
    /// Recent user and assistant turns from the agent's conversation, for
    /// handing context to another harness on switch. Reads files: call it off
    /// the UI thread.
    fn conversation(
        &self,
        workdir: &Path,
        own: &OwnConversation,
    ) -> Result<Option<ConversationHistory>, HarnessError> {
        let _ = (workdir, own);
        Ok(None)
    }
    /// The end of what the background command `task` of the agent working in
    /// `workdir` has printed. `scratch` is the agent's scratch directory, as
    /// [`LaunchCtx::scratch`] gave it. The default says the harness doesn't
    /// know where its commands write. Reads files: call it off the UI thread.
    fn command_output(
        &self,
        workdir: &Path,
        scratch: Option<&Path>,
        own: &OwnConversation,
        task: &TaskId,
    ) -> Result<CommandOutput, HarnessError> {
        let _ = (workdir, scratch, own, task);
        Ok(CommandOutput::Unlocated)
    }
    /// What the end of the transcript at `at` shows of what `standing` asks,
    /// for a harness that sends no event for it. A record written before
    /// [`Standing::after`] counts only as a start or an end of
    /// [`Standing::calls`]. One that can't be read, or lies further back than
    /// the harness reads, is not reported. It reads nothing when `seen` still
    /// describes the file. Reads files: call it off the UI thread.
    fn probe(
        &self,
        at: &TranscriptRef,
        standing: &Standing,
        seen: Option<&TranscriptStamp>,
    ) -> Result<Probe, HarnessError> {
        let _ = (at, standing, seen);
        Ok(Probe::NoTranscript)
    }
    /// The newest title written in the conversation at `at` past `from`, or
    /// anywhere in it without one, for a harness that gives them. `None` when
    /// there is no transcript. Reads files: call it off the UI thread.
    fn title(
        &self,
        at: &TranscriptRef,
        from: Option<&ReadTo>,
    ) -> Result<Option<TitleRead>, HarnessError> {
        let _ = (at, from);
        Ok(None)
    }
}

pub trait Harnesses: Send + Sync {
    fn get(&self, id: &HarnessId) -> Option<&dyn Harness>;
    fn default_harness(&self) -> &dyn Harness;
    fn all(&self) -> Vec<&dyn Harness>;
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{path}: {detail}")]
    Corrupt { path: PathBuf, detail: String },
    #[error(transparent)]
    OtherCase(#[from] OtherCase),
}

/// What is kept under another spelling of a name, on a disk that ignores case.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OtherCase {
    #[error("{0} has that name, since case is ignored")]
    Agent(SessionName),
    /// Only this scratch directory, so no agent is found by its name.
    #[error("{} is in the way, since case is ignored", .0.display())]
    Scratch(PathBuf),
}

/// Why the config wasn't replaced. It is as it was.
#[derive(Debug, thiserror::Error)]
pub enum ReplaceError {
    #[error("{} changed while it was being saved", .0.display())]
    Changed(PathBuf),
    #[error("{} is read-only", .0.display())]
    ReadOnly(PathBuf),
    #[error("{} has other hard links, which wouldn't get the change", .0.display())]
    HardLinked(PathBuf),
    #[error("writing {}: {error}", .path.display())]
    Io { path: PathBuf, error: io::Error },
}

/// The config the user writes by hand.
pub trait ConfigFile: Send + Sync {
    fn path(&self) -> &Path;

    /// `None` when there is no file.
    fn text(&self) -> io::Result<Option<String>>;

    /// Refused when the file no longer holds `seen`.
    fn replace(&self, seen: Option<&str>, text: &str) -> Result<(), ReplaceError>;
}

/// A one-time message to the user, shown once per state directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hint {
    /// Where to choose the leave key and the always-on chords.
    Keys,
}

impl Hint {
    pub fn name(self) -> &'static str {
        match self {
            Self::Keys => "keys",
        }
    }
}

/// On a disk that ignores case, what is kept under a name can be another
/// spelling's. Reading it then finds nothing, and changing it is refused as
/// [`StoreError::OtherCase`].
pub trait Store: Send + Sync {
    /// Whether `hint` was shown before.
    fn hint_shown(&self, hint: Hint) -> Result<bool, StoreError>;
    /// Records that `hint` was shown.
    fn mark_hint_shown(&self, hint: Hint) -> Result<(), StoreError>;
    /// Pinned sessions in pin order.
    fn pinned(&self) -> Result<Vec<SessionName>, StoreError>;
    /// Pins `name` last. Already pinned is fine.
    fn pin(&self, name: &SessionName) -> Result<(), StoreError>;
    /// Unpinned already is fine.
    fn unpin(&self, name: &SessionName) -> Result<(), StoreError>;
    fn record(&self, name: &SessionName) -> Result<Option<AgentRecord>, StoreError>;
    /// Stores `record` for `name` if its record is still `before`, in one step
    /// no other write can come between. Otherwise nothing is written. Refused
    /// for any name with an [`other_case`](Self::other_case).
    fn replace_record(
        &self,
        name: &SessionName,
        before: Option<&AgentRecord>,
        record: &AgentRecord,
    ) -> Result<Replaced, StoreError>;
    /// [`replace_record`](Self::replace_record), which also writes nothing
    /// unless the record of `from` is still the one it was made with, in the
    /// same step.
    fn replace_record_from(
        &self,
        from: &Deletable,
        name: &SessionName,
        before: Option<&AgentRecord>,
        record: &AgentRecord,
    ) -> Result<Replaced, StoreError>;
    /// Drops the session's pin, record and activity if its record is still
    /// the one `session` was made with. Otherwise nothing is dropped. With no
    /// record there is none to refuse for, so another spelling's is left.
    fn forget(&self, session: &Deletable) -> Result<Replaced, StoreError>;
    /// `name`'s own directory for temporary files, made if missing. It
    /// outlives the session, and only [`remove_scratch`](Self::remove_scratch)
    /// deletes it. The agent can change what is there, so a link in its place
    /// is taken away.
    fn scratch(&self, name: &SessionName) -> Result<PathBuf, StoreError>;
    /// Keeps the conversation handed over to `name` in its scratch directory
    /// and gives the file. A link the agent left there is replaced.
    fn save_handoff(&self, name: &SessionName, markdown: &str) -> Result<PathBuf, StoreError>;
    /// `name`'s scratch directory if one has been made, never making one, so
    /// a read can't bring back one that removal deleted.
    fn existing_scratch(&self, name: &SessionName) -> Result<Option<PathBuf>, StoreError>;
    /// Keeps the scratch directory of `from` under `to` instead. Nothing when
    /// `from` has none, and an error when `to` has one with something in it.
    fn move_scratch(&self, from: &Deletable, to: &SessionName) -> Result<(), StoreError>;
    /// Deletes the scratch directory kept under the name and everything in it.
    /// One never made is nothing to delete.
    fn remove_scratch(&self, own: &OwnName) -> Result<(), StoreError>;
    /// Appends `message` to the error log. It can't fail the caller.
    fn note(&self, message: &str);
    /// Applies what `name`'s harness reported to its activity.
    fn report(&self, name: &SessionName, event: Reported) -> Result<(), StoreError>;
    /// The user has looked at `name`: a finished activity stops being news.
    fn acknowledge(&self, name: &SessionName) -> Result<(), StoreError>;
    /// Applies what `name`'s transcript showed to its activity. One that has
    /// moved on since `to` was proved is left alone.
    fn apply(&self, name: &SessionName, to: &Move) -> Result<(), StoreError>;
    /// Keeps `title` with `name`'s activity while it is still in the
    /// conversation at `at`.
    fn entitle(
        &self,
        name: &SessionName,
        at: &TranscriptRef,
        title: &GivenTitle,
    ) -> Result<(), StoreError>;
    /// The sessions that have a record, without reading the records.
    fn recorded(&self) -> Result<Vec<SessionName>, StoreError>;
    /// What another spelling of `name` has where it would be kept under
    /// `name`.
    fn other_case(&self, name: &SessionName) -> Option<OtherCase>;
    /// `name`'s latest activity, if it has any.
    fn activity(&self, name: &SessionName) -> Result<Option<Activity>, StoreError>;
    /// Every agent's latest activity.
    fn activities(&self) -> Result<HashMap<SessionName, Activity>, StoreError>;
    /// The agent last selected in the TUI, to start on next time.
    fn last_selected(&self) -> Result<Option<SessionName>, StoreError>;
    fn set_last_selected(&self, name: &SessionName) -> Result<(), StoreError>;
    /// Repos listed in the TUI whether or not anything runs in them, in
    /// the order they were listed.
    fn repos(&self) -> Result<Vec<RepoRoot>, StoreError>;
    /// Lists `repo` last.
    fn list_repo(&self, repo: &RepoRoot) -> Result<Listing, StoreError>;
    fn unlist_repo(&self, repo: &RepoRoot) -> Result<Unlisting, StoreError>;
    /// The groups the user closed in the TUI, listed or not. What isn't
    /// understood is left out, and every write keeps it for the version that
    /// wrote it.
    fn closed_groups(&self) -> Result<HashSet<Group>, StoreError>;
    /// Closed already is fine.
    fn close_group(&self, group: &Group) -> Result<(), StoreError>;
    /// Open already is fine.
    fn open_group(&self, group: &Group) -> Result<(), StoreError>;
}

/// What replacing or forgetting a record did.
#[must_use = "a record that had changed was left as it is"]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Replaced {
    Done,
    Changed,
}

/// What listing a repo did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Listing {
    Added,
    AlreadyListed,
}

/// What unlisting a repo did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unlisting {
    Dropped,
    NotListed,
}
