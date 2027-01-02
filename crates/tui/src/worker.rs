use std::collections::{BTreeSet, HashMap, HashSet};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use agent_core::actions::CommandLine;

use agent_core::activity::{Activity, AgentId, Hold, Standing, TaskId, TranscriptRef};
use agent_core::branches::RepoRefs;
use agent_core::changes::{FileDiff, RangeFiles};
use agent_core::complete::{SOURCE_BUDGET, bounded};
use agent_core::config::{SavedEntry, Sources, add_source};
use agent_core::discover::{self, Catalogue, RepoFolder, Searched, SourceKind};
use agent_core::model::{Checkout, Group, Removable, Snapshot, Startable};
use agent_core::names::{
    AgentName, BranchName, HarnessId, Prompt, PullRequest, SessionName, WebLink,
};
use agent_core::ops::{
    self, Approved, Backend, BackgroundFate, BranchChoices, DeletedBranches, Fleet, Kill, Launch,
    ListedBranches, MovePlan, Reached, RemovalPlan, Removed, Restart, RestartApproval, Services,
    StartFailed, Switch, SwitchApproval, SwitchTo,
};
use agent_core::paths::{AgentWorktree, RepoRoot};
use agent_core::ports::{Hint, HostError, StoreError, Worktrees};
use agent_core::process::LaunchSpec;
use agent_core::pulls::{Heard, PullChecks, PullRequestHead};
use agent_core::revision::DiffRange;
use agent_core::sessions::{
    ClientId, Extent, Observation, Place, Rendering, SessionInfo, Sighting,
};
use agent_core::transcript::{
    ActivityDetail, CommandOutput, Log, Probe, ReadTo, TitleRead, TranscriptStamp,
};
use crossterm::event::{KeyEvent, MouseEvent};

use crate::cause::Cause;
use crate::document::{DiffOf, Doc, Key, assemble};
use crate::folders::{self, FolderRead, NoFolders};
use crate::model::{
    CheckoutNaming, Company, Finish, Found, Inspected, Launchable, Look, Need, PromptEdit,
    RepoChoice, Stacking, Ticket, Tips, starting,
};
use crate::pull_checks::{self, ListedAs};
use crate::switcher::PullAsk;

/// How much of a failed action's stderr is read for its last line.
const STDERR_TAIL: u64 = 64 * 1024;

/// Threads reading git facts, so a slow repo holds up only its own agents.
const INSPECTORS: NonZeroUsize = NonZeroUsize::MIN.saturating_add(1);

/// Threads reading subagent transcripts.
const SUBAGENT_READERS: NonZeroUsize = NonZeroUsize::MIN;

/// Threads reading transcripts for what the user did.
const PROBERS: NonZeroUsize = NonZeroUsize::MIN.saturating_add(1);

/// Threads reading transcripts for their titles. The first read of a long one
/// takes a while, and mustn't hold up a prober.
const TITLE_READERS: NonZeroUsize = NonZeroUsize::MIN.saturating_add(1);

/// Threads reading diffs and branch logs.
const DOCUMENT_READERS: NonZeroUsize = NonZeroUsize::MIN.saturating_add(1);

/// How often the refresh thread checks what agents reported through hooks.
const ACTIVITY_POLL: Duration = Duration::from_millis(500);

pub enum Msg {
    Key(KeyEvent),
    Mouse(MouseEvent),
    Paste(String),
    Resize,
    Snapshot(Result<(Snapshot, Vec<String>), Cause>),
    HarnessesDetected {
        ticket: Ticket,
        installed: Vec<HarnessId>,
    },
    HandoffEstimated {
        ticket: Ticket,
        preview: Option<agent_core::handoff::HandoffPreview>,
    },
    DefaultHarnessSet {
        ticket: Ticket,
        result: Result<(HarnessId, agent_core::config::SavedHarness), Cause>,
    },
    Launched {
        ticket: Ticket,
        result: Result<Arrived, Cause>,
    },
    /// The launch asked for under `ticket` made its agent, which then didn't
    /// start.
    MadeNotStarted {
        ticket: Ticket,
        worktree: AgentWorktree,
        why: Cause,
    },
    /// What came of making the agent with no repo asked for under `ticket`. It
    /// follows a snapshot that lists the agent. An error left no agent.
    Made {
        ticket: Ticket,
        result: Result<Startable, Cause>,
    },
    /// What the move asked about for `ticket` would do.
    MovePlanned {
        ticket: Ticket,
        result: Result<MovePlan, Cause>,
    },
    /// What came of the move `ticket` began. It follows a snapshot that lists
    /// the agent where it is now.
    Moved {
        ticket: Ticket,
        result: Result<Moved, Cause>,
    },
    /// What came of the session shown for `ticket`, which always follows it.
    Started {
        name: SessionName,
        ticket: Ticket,
        how: Result<Reached, StartFailed>,
    },
    /// The text of a session's terminal, as `Job::ReadScrollback` asked.
    ScrollbackRead(ScrollbackRead),
    /// A session can be observed at this size, or why it can't.
    Observed {
        ticket: Ticket,
        result: Result<Observation, Cause>,
    },
    RemovalPlanned {
        ticket: Ticket,
        result: Result<RemovalPlan, Cause>,
    },
    BranchesListed(BranchesListed),
    RestartPlanned {
        ticket: Ticket,
        result: Result<RestartApproval, Cause>,
    },
    SwitchPlanned {
        ticket: Ticket,
        result: Result<SwitchApproval, Cause>,
    },
    FleetPlanned {
        ticket: Ticket,
        result: Result<Fleet, Cause>,
    },
    /// The restart thread finished with `name`. It sends a snapshot first, so
    /// the one this arrives behind already shows the session it started.
    Restarted {
        name: SessionName,
        finish: Finish,
    },
    Done(Result<Outcome, Cause>),
    Removed {
        name: SessionName,
        result: Result<Gone, Cause>,
    },
    /// The message sent under `ticket` was typed into `to`, or wasn't.
    Sent {
        to: SessionName,
        ticket: Ticket,
        result: Result<(), SendError>,
    },
    /// `to` was asked to attach the clipboard's image, and did or didn't.
    ImagePasted {
        to: SessionName,
        result: Result<(), ImageError>,
    },
    /// The windows besides this TUI's showing each session that has any,
    /// for the look `ticket` asked for, or why that couldn't be told.
    Elsewhere {
        ticket: Ticket,
        found: Sightings,
    },
    /// GitHub said which branch the pull request the lookup `ticket` asked
    /// about is from, or why it couldn't.
    PullRequestBranch {
        ticket: Ticket,
        result: Result<PullRequestHead, Cause>,
    },
    /// The pull requests of branches of the repo at `repo`.
    PullRequests {
        repo: RepoRoot,
        heard: Heard,
    },
    RepoRefs {
        repo: RepoRoot,
        result: Result<RepoRefs, Cause>,
    },
    /// Whether a browser was told to open `link`.
    LinkOpened {
        link: WebLink,
        result: Result<(), Cause>,
    },
    /// Individual CI checks for `pr`.
    PullChecks {
        pr: PullRequest,
        listed: ListedAs,
        result: Result<PullChecks, Cause>,
    },
    /// Committed file changes in a ref range or single commit for `name`.
    RangeChanges {
        name: SessionName,
        range: DiffRange,
        tips: Tips,
        result: Result<RangeFiles, Cause>,
    },
    /// The harness's model named the prompt as of `edit` (or couldn't).
    NameSuggested {
        edit: PromptEdit,
        name: Option<AgentName>,
    },
    /// Other windows showing `name` were closed, or couldn't be.
    ClosedElsewhere {
        name: SessionName,
        closed: Result<usize, Cause>,
    },
    /// What is at `path`.
    DirChecked {
        path: PathBuf,
        found: Found,
    },
    FoldersRead {
        text: String,
        found: Result<Vec<String>, NoFolders>,
    },
    /// What is at a path typed in the repo picker.
    LookedAt {
        path: PathBuf,
        kind: Result<SourceKind, Cause>,
    },
    SourceAdded(SourceAdded),
    /// The terminal gained or lost focus.
    Focus(crate::model::TerminalFocus),
    /// What every agent's harness last reported, when it changed.
    Activities(HashMap<SessionName, Activity>),
    /// The repos under `[repos] dirs` and what couldn't be read there, when
    /// either changed or the dirs did.
    Catalogue {
        searched: Vec<Searched>,
        warnings: Vec<String>,
    },
    /// Git facts about an agent's checkout.
    Inspected {
        name: SessionName,
        /// What it was asked for with.
        stacking: Stacking,
        read: Result<Inspected, Cause>,
        /// The branches made in its worktree.
        created: Result<Vec<BranchName>, Cause>,
    },
    /// A document, read for `key`.
    Document {
        key: Key,
        result: Result<Doc, Cause>,
    },
    /// What a subagent was told and has done, or `None` when its harness
    /// has no record of it yet.
    Subagent {
        name: SessionName,
        id: AgentId,
        detail: Result<Option<Log>, Cause>,
    },
    /// An agent's current activity, or `None` when its harness has no record of
    /// one.
    Activity {
        name: SessionName,
        detail: Result<Option<ActivityDetail>, Cause>,
    },
    /// What a background command of an agent has printed, read for the request
    /// `ticket` made.
    CommandOutput(OutputRead),
    /// What reading an agent's transcript found, for the activity `standing`
    /// proves. What moved the activity is already recorded.
    Probed {
        name: SessionName,
        standing: Standing,
        result: Result<Probe, Cause>,
    },
    /// The conversation at `at` was read for its title, as far as `result`
    /// says. `None` is no transcript.
    TitleRead {
        name: SessionName,
        at: TranscriptRef,
        result: Result<Option<TitleRead>, Cause>,
    },
}

/// A request for the end of a background command's output.
pub struct OutputRequest {
    pub name: SessionName,
    pub id: TaskId,
    pub ticket: Ticket,
    pub workdir: PathBuf,
}

/// The answer to the [`OutputRequest`] made under `ticket`.
pub struct OutputRead {
    pub name: SessionName,
    pub id: TaskId,
    pub ticket: Ticket,
    pub result: Result<CommandOutput, Cause>,
}

pub struct NewSource {
    pub folder: Arc<RepoFolder>,
    pub ticket: Ticket,
}

/// What came of the [`NewSource`] asked for under `ticket`.
pub struct SourceAdded {
    pub folder: Arc<RepoFolder>,
    pub ticket: Ticket,
    pub result: Result<SavedEntry, Cause>,
}

pub enum Outcome {
    Killed {
        name: SessionName,
        background: BackgroundFate,
    },
    Pinned(SessionName),
    Unpinned(SessionName),
    BranchesDeleted(DeletedBranches),
    /// A repo was asked into the list.
    Listed(ops::Listed),
    /// A configured action's process started.
    Started(String),
    /// It exited successfully.
    Finished(String),
}

/// What a removal that went through left to say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gone {
    pub background: BackgroundFate,
    pub branches: Option<NonZeroUsize>,
    pub warnings: Vec<Cause>,
}

/// A request to make an agent with no repo, which isn't started.
pub struct Making {
    pub task: Prompt,
    pub harness: HarnessId,
    pub ticket: Ticket,
}

pub struct Move {
    pub plan: MovePlan,
    pub ticket: Ticket,
}

/// Where an agent was moved, and what is left to say of it.
pub struct Moved {
    pub repo: RepoRoot,
    pub background: BackgroundFate,
    pub notice: Option<&'static str>,
    /// Why no session was made for it there. How one that was gets on follows.
    pub launch: Result<(), Cause>,
}

/// A session a launch reached, to show before it is known how it got on.
pub struct Arrived {
    pub session: SessionName,
    pub spec: LaunchSpec,
}

/// Why a message wasn't typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendError {
    /// The store says typing would reach a menu or a session that isn't
    /// ready.
    Held(Hold),
    Failed(Cause),
}

/// Why an image wasn't pasted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageError {
    /// The store says typing would reach a menu or a session that isn't
    /// ready.
    Held(Hold),
    /// The agent's harness has no key for pasting an image.
    NoKey,
    Failed(Cause),
}

pub struct ListBranches {
    pub repo: RepoRoot,
    pub removal: Option<Box<RemovalPlan>>,
    pub ticket: Ticket,
}

pub struct BranchesListed {
    pub ticket: Ticket,
    pub removal: Option<Box<RemovalPlan>>,
    pub result: Result<ListedBranches, Cause>,
}

/// A switch to another harness that was asked for.
#[derive(Debug)]
pub struct SwitchAsked {
    pub at: Startable,
    /// The session it was shown with.
    pub shown: Option<SessionInfo>,
    pub to: SwitchTo,
    pub ticket: Ticket,
}

pub enum Job {
    /// Type a message into an agent and submit it, if the store still says
    /// nothing holds it.
    Reply {
        to: SessionName,
        prompt: Prompt,
        ticket: Ticket,
    },
    /// Have an agent attach the clipboard's image, if the store still says
    /// nothing holds it. Runs in order with [`Job::Reply`], so the image's
    /// key is written before a message queued after it.
    PasteImage {
        to: SessionName,
    },
    /// Resurrect an exited session the host replays.
    Resurrect {
        name: SessionName,
        ticket: Ticket,
    },
    Start {
        at: Startable,
        harness: HarnessId,
        ticket: Ticket,
    },
    /// What the new-agent form decided, carried out as decided.
    Launch {
        launch: Launchable,
        harness: HarnessId,
        ticket: Ticket,
    },
    /// Find the size to observe `name` at.
    Observe {
        name: SessionName,
        ticket: Ticket,
    },
    /// Read everything a session's terminal shows and has scrolled off, as
    /// plain text.
    ReadScrollback {
        name: SessionName,
        root: PathBuf,
        ticket: Ticket,
    },
    /// Estimate how many tokens switching `at` to another harness transfers.
    EstimateHandoff {
        at: Startable,
        ticket: Ticket,
    },
    PlanSwitch(SwitchAsked),
    /// Give an agent another harness.
    Switch {
        go: Switch,
        ticket: Ticket,
    },
    /// Probe which registered harnesses are currently installed.
    DetectHarnesses {
        ticket: Ticket,
    },
    /// Save `[harness] default` to the config file.
    SetDefaultHarness {
        id: HarnessId,
        home: Option<PathBuf>,
        ticket: Ticket,
    },
    Kill(Kill),
    PlanRemoval {
        target: Removable,
        ticket: Ticket,
    },
    ListBranches(ListBranches),
    /// With the branches to delete once the agent is gone.
    Remove(Approved, Option<BranchChoices>),
    DeleteBranches(BranchChoices),
    /// What moving the agent `name` to `to` would do.
    PlanMove {
        name: SessionName,
        to: PathBuf,
        ticket: Ticket,
    },
    PlanRestart {
        /// The session it is shown with.
        shown: Option<SessionInfo>,
        at: Startable,
        ticket: Ticket,
    },
    PlanRestarts {
        ticket: Ticket,
        /// Agents that had anything underway when it was asked for, which it
        /// leaves out.
        busy: Vec<SessionName>,
    },
    Pin(SessionName),
    Unpin(SessionName),
    /// List the repo holding this directory.
    ListRepo(PathBuf),
    /// Remember the selection for the next start.
    Select(SessionName),
    /// Record that a one-time hint was shown.
    MarkHint(Hint),
    /// Look at the filesystem for a typed repo path.
    CheckDir(PathBuf),
    /// Close the other windows showing `name`, which moves it here.
    CloseElsewhere {
        name: SessionName,
        own: Option<ClientId>,
    },
    /// The user saw an agent's finished activity.
    Acknowledge(SessionName),
    /// Keep a group closed for the next start.
    CloseGroup(Group),
    OpenGroup(Group),
    /// Start a configured action's process. A failure is reported when it exits.
    Run {
        label: String,
        launch: CommandLine,
    },
}

/// Whether a job has the snapshot refreshed, and which goes first.
enum Refreshes {
    Never,
    AfterAnswer,
    /// What it did shows before it is said to be done.
    BeforeAnswer,
}

impl Job {
    fn refreshes(&self) -> Refreshes {
        match self {
            Self::Remove(..) => Refreshes::BeforeAnswer,
            Self::Start { .. }
            | Self::Resurrect { .. }
            | Self::Launch { .. }
            | Self::Switch { .. }
            | Self::Kill(_)
            | Self::DeleteBranches(_)
            | Self::Pin(_)
            | Self::Unpin(_)
            | Self::ListRepo(_) => Refreshes::AfterAnswer,
            Self::PlanRemoval { .. }
            | Self::ListBranches(_)
            | Self::PlanMove { .. }
            | Self::PlanRestart { .. }
            | Self::PlanSwitch(_)
            | Self::PlanRestarts { .. }
            | Self::Select(_)
            | Self::MarkHint(_)
            | Self::CheckDir(_)
            | Self::CloseElsewhere { .. }
            | Self::Observe { .. }
            | Self::EstimateHandoff { .. }
            | Self::ReadScrollback { .. }
            | Self::Acknowledge(_)
            | Self::CloseGroup(_)
            | Self::OpenGroup(_)
            | Self::Reply { .. }
            | Self::PasteImage { .. }
            | Self::Run { .. }
            | Self::DetectHarnesses { .. }
            | Self::SetDefaultHarness { .. } => Refreshes::Never,
        }
    }
}

/// What `Job::ReadScrollback` found, with what the editor needs to open it.
pub struct ScrollbackRead {
    pub ticket: Ticket,
    pub name: SessionName,
    pub root: PathBuf,
    pub result: Result<String, Cause>,
}

fn read_scrollback(
    svc: agent_core::ops::Services<'_>,
    name: SessionName,
    root: PathBuf,
    ticket: Ticket,
) -> Msg {
    let result = svc
        .host
        .screen(&name, Extent::Scrollback, Rendering::Plain)
        .map_err(|e| Cause::of(&e));
    Msg::ScrollbackRead(ScrollbackRead {
        ticket,
        name,
        root,
        result,
    })
}

pub struct Workers {
    pub jobs: Lane<Job>,
    /// Restarts run one at a time, in the order sent, on a thread of their
    /// own because stopping a harness can take seconds.
    pub restarts: Lane<Restart>,
    /// Agents with no repo are made on a thread of their own, so a removal in
    /// progress doesn't hold one up.
    pub makings: Lane<Making>,
    /// Agents are moved on a thread of their own, since stopping one and
    /// making its repo can take seconds.
    pub moves: Lane<Move>,
    stopping: Arc<AtomicBool>,
    inspector: Arc<Inspector>,
    subagents: Arc<SubagentReader>,
    activities: Arc<ActivityReader>,
    outputs: Arc<OutputReader>,
    probers: Arc<Prober>,
    titles: Arc<Titles>,
    documents: Arc<DocumentReader>,
    namer: Arc<Namer>,
    heads: Arc<HeadLookups>,
    folders: Arc<FolderReader>,
    looker: Arc<Looker>,
    catalogues: Lane<Ask>,
    pulls: Arc<PullLists>,
    repo_refs: Arc<RepoRefsReader>,
    pull_checks: Arc<PullChecksReader>,
    range_changes: Arc<RangeChangesReader>,
    lookouts: Lookouts,
    /// Each may bring what to send once the snapshot was.
    pub refresh: Sender<Option<Msg>>,
    msgs: Sender<Msg>,
}

impl Workers {
    /// Asks for git facts about an agent's checkout.
    /// The answer carries `events`, how many the agent has reported, and
    /// `stacking`.
    pub fn inspect(
        &self,
        name: SessionName,
        checkout: Checkout,
        events: Option<u64>,
        stacking: Stacking,
    ) {
        self.inspector.request(name, (checkout, events, stacking));
    }

    /// Asks for a document about the agent's `checkout`.
    /// `reuse` holds diffs already read, for a folder's to take.
    pub fn read_document(&self, key: Key, checkout: Checkout, reuse: Vec<(PathBuf, FileDiff)>) {
        self.documents.request(key.slot(), (checkout, key, reuse));
    }

    /// Asks for what subagent `id` of an agent working in `workdir` has done.
    pub fn read_subagent(&self, name: SessionName, id: AgentId, workdir: PathBuf) {
        self.subagents.request((name, id), workdir);
    }

    /// Asks for what the agent working in `workdir` has done this activity.
    pub fn read_activity(&self, name: SessionName, workdir: PathBuf) {
        self.activities.request(name, workdir);
    }

    /// Asks what background command `id` of the agent working in `workdir` has
    /// printed. A request for it still waiting is replaced and never answered.
    pub fn read_command_output(&self, request: OutputRequest) {
        let OutputRequest {
            name,
            id,
            ticket,
            workdir,
        } = request;
        self.outputs.request((name, id), (workdir, ticket));
    }

    /// Asks what the transcript at `at` says of the activity `standing` proves,
    /// and records it if it moved. Nothing is read while `seen` still
    /// describes the file.
    pub fn probe(
        &self,
        name: SessionName,
        at: TranscriptRef,
        standing: Standing,
        seen: Option<TranscriptStamp>,
    ) {
        self.probers.request(name, Probing { at, standing, seen });
    }

    /// Reads what the harness calls the conversation at `at`, going on from
    /// `from`, and records it.
    pub fn read_title(&self, name: SessionName, at: TranscriptRef, from: Option<ReadTo>) {
        self.titles.request(name, (at, from));
    }

    /// Asks which windows besides this TUI's show any session, on threads of
    /// their own so no slow job delays the answer. A decision's ask has a thread
    /// to itself, so a refresh scan still running can't make it late. Only
    /// the latest ask of each kind is answered.
    pub fn look_elsewhere(&self, look: Look) {
        self.lookouts.request(look);
    }

    /// Asks the harness's model to name `prompt`. A request still waiting
    /// when a newer one comes is dropped, so only the latest is answered.
    pub fn suggest_name(&self, prompt: Prompt, harness: HarnessId, edit: PromptEdit) {
        self.namer.request((), (prompt, harness, edit));
    }

    /// Asks GitHub which branch `pr` is from. Only the latest waiting
    /// lookup is answered.
    pub fn look_up_branch(&self, pr: PullRequest, ticket: Ticket) {
        self.heads.request((), (pr, ticket));
    }

    /// Only the latest waiting ask is answered.
    pub fn read_folders(&self, read: FolderRead) {
        self.folders.request((), read);
    }

    /// Asks what is at a typed path. Only the latest waiting ask is answered.
    pub fn look_at(&self, path: PathBuf) {
        self.looker.request((), path);
    }

    /// Saves a folder of repos in the config and has it searched from now on.
    pub fn add_source(&self, new: NewSource) {
        let _ = self.catalogues.send(Ask::Add(new));
    }

    /// Asks the forge for the pull requests of a repo's branches.
    pub fn list_pull_requests(&self, ask: PullAsk) {
        self.pulls.request(ask.repo, ask.with.branches);
    }

    pub fn read_repo_refs(&self, repo: RepoRoot) {
        self.repo_refs.request(repo, ());
    }

    pub fn read_pull_checks(&self, repo: RepoRoot, pr: PullRequest, listed: ListedAs) {
        self.pull_checks.request(pr, (repo, listed));
    }

    pub fn read_range_changes(
        &self,
        name: SessionName,
        repo: RepoRoot,
        range: DiffRange,
        tips: Tips,
    ) {
        self.range_changes.request((name, range), (repo, tips));
    }

    pub fn open_url(&self, link: WebLink) {
        let msgs = self.msgs.clone();
        thread::spawn(move || {
            let result = open_with(OPENER, &link);
            let _ = msgs.send(Msg::LinkOpened { link, result });
        });
    }
}

const OPENER: &str = if cfg!(target_os = "macos") {
    "open"
} else {
    "xdg-open"
};

/// The browser may be started by this, so it gets the user's own environment.
fn opening(opener: &str, link: &WebLink) -> Command {
    let mut cmd = Command::new(opener);
    cmd.arg(link.as_str())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

/// Waits for `opener`, which may be the browser itself, for as long as it runs.
fn open_with(opener: &str, link: &WebLink) -> Result<(), Cause> {
    let status = opening(opener, link)
        .status()
        .map_err(|e| Cause::message(format!("running {opener}: {e}")))?;
    if status.success() {
        Ok(())
    } else {
        Err(Cause::message(format!("{opener} failed ({status})")))
    }
}

impl Drop for Workers {
    /// Runs before the lanes drop. Each then finishes what it was sent, however
    /// the TUI exits, so quitting can't interrupt a removal, a making or a move
    /// halfway. Restarts still waiting are dropped, and the one in flight
    /// finishes.
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::SeqCst);
    }
}

/// A thread that is sent what to do, one at a time. Dropping it waits for the
/// thread, which still gets what was waiting. The sender has to drop before the
/// thread is joined, so it is the first field.
pub struct Lane<T> {
    sender: Arc<Sender<T>>,
    _thread: JoinedOnDrop,
}

impl<T: Send + 'static> Lane<T> {
    fn new(work: impl FnOnce(Receiver<T>) + Send + 'static) -> Self {
        let (sender, sent) = mpsc::channel();
        Self {
            sender: Arc::new(sender),
            _thread: JoinedOnDrop(Some(thread::spawn(move || work(sent)))),
        }
    }

    pub fn send(&self, asked: T) -> Result<(), mpsc::SendError<T>> {
        self.sender.send(asked)
    }

    /// For another thread to send on. It doesn't keep this one waiting for
    /// more once the lane is dropped.
    fn sender(&self) -> Weak<Sender<T>> {
        Arc::downgrade(&self.sender)
    }
}

struct JoinedOnDrop(Option<JoinHandle<()>>);

impl Drop for JoinedOnDrop {
    fn drop(&mut self) {
        if let Some(thread) = self.0.take() {
            let _ = thread.join();
        }
    }
}

/// Requests keyed by `K`, served by several threads, one request per key at
/// a time. A request for a key already being served waits its turn, and one
/// waiting is replaced by a newer one, so the answer reflects the latest.
struct Queue<K, V> {
    queue: Mutex<Requests<K, V>>,
    ready: Condvar,
}

struct Requests<K, V> {
    waiting: Vec<(K, V)>,
    serving: HashSet<K>,
}

impl<K: Clone + Eq + std::hash::Hash, V> Queue<K, V> {
    fn new() -> Self {
        Self {
            queue: Mutex::new(Requests {
                waiting: Vec::new(),
                serving: HashSet::new(),
            }),
            ready: Condvar::new(),
        }
    }

    /// A request still waiting for `key` is replaced and never answered.
    /// `Documents` relies on it: its answer to the newer request drops the
    /// older ones for the same slot from `requested`, which would
    /// otherwise wait forever.
    fn request(&self, key: K, value: V) {
        let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        match queue.waiting.iter_mut().find(|(k, _)| *k == key) {
            Some(waiting) => waiting.1 = value,
            None => queue.waiting.push((key, value)),
        }
        self.ready.notify_one();
    }

    /// The oldest request for a key that isn't being served.
    fn next(&self) -> (Taken<'_, K, V>, V) {
        let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            let free = queue
                .waiting
                .iter()
                .position(|(key, _)| !queue.serving.contains(key));
            if let Some(at) = free {
                let (key, value) = queue.waiting.remove(at);
                queue.serving.insert(key.clone());
                return (Taken { key, from: self }, value);
            }
            queue = self
                .ready
                .wait(queue)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// A request being served. Its key is free again only once it is answered, so
/// a newer request for the key can't be answered first and then overwritten by
/// this one.
struct Taken<'a, K: Clone + Eq + std::hash::Hash, V> {
    key: K,
    from: &'a Queue<K, V>,
}

impl<K: Clone + Eq + std::hash::Hash, V> Taken<'_, K, V> {
    fn answer(self, answers: Vec<Msg>, msgs: &Sender<Msg>) -> Result<(), mpsc::SendError<()>> {
        let mut answers = answers.into_iter();
        let sent = answers.try_for_each(|msg| msgs.send(msg).map_err(|_| mpsc::SendError(())));
        let mut queue = self
            .from
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        queue.serving.remove(&self.key);
        self.from.ready.notify_all();
        sent
    }
}

/// Serves a queue on `threads` threads until nobody hears the answers. `read`
/// does one request and says what came back.
fn serve<K, V>(
    threads: NonZeroUsize,
    msgs: &Sender<Msg>,
    read: impl Fn(&K, V) -> Vec<Msg> + Send + Sync + 'static,
) -> Arc<Queue<K, V>>
where
    K: Clone + Eq + std::hash::Hash + Send + 'static,
    V: Send + 'static,
{
    let queue = Arc::new(Queue::new());
    let read = Arc::new(read);
    for _ in 0..threads.get() {
        let (queue, read, msgs) = (Arc::clone(&queue), Arc::clone(&read), msgs.clone());
        thread::spawn(move || {
            loop {
                let (taken, value) = queue.next();
                let answers = read(&taken.key, value);
                if taken.answer(answers, &msgs).is_err() {
                    return;
                }
            }
        });
    }
    queue
}

/// Reads git facts on [`INSPECTORS`] threads.
type Inspector = Queue<SessionName, (Checkout, Option<u64>, Stacking)>;

fn spawn_inspectors(backend: &Arc<Backend>, msgs: &Sender<Msg>) -> Arc<Inspector> {
    spawn_readers(
        backend,
        msgs,
        INSPECTORS,
        |backend, name, (checkout, asked_events, stacking)| {
            let read = backend
                .vcs
                .facts(&checkout, &stacking.bases)
                .map(|facts| Inspected {
                    facts,
                    real_root: std::fs::canonicalize(checkout.path()).ok(),
                    asked_events,
                })
                .map_err(|e| Cause::of(&e));
            vec![Msg::Inspected {
                stacking,
                name: name.clone(),
                read,
                created: created_in(backend.vcs.as_ref(), &checkout),
            }]
        },
    )
}

/// Reads documents (diffs and branch logs) on [`DOCUMENT_READERS`] threads,
/// one per agent and file at a time.
type DocumentReader = Queue<crate::document::Slot, (Checkout, Key, Vec<(PathBuf, FileDiff)>)>;

fn created_in(vcs: &dyn Worktrees, checkout: &Checkout) -> Result<Vec<BranchName>, Cause> {
    match checkout {
        Checkout::Agent(worktree) => vcs
            .created_branches(worktree)
            .map(|made| made.iter().map(|b| b.name().clone()).collect())
            .map_err(|e| Cause::of(&e)),
        Checkout::Main(_) | Checkout::External(_) => Ok(Vec::new()),
    }
}

fn spawn_document_readers(backend: &Arc<Backend>, msgs: &Sender<Msg>) -> Arc<DocumentReader> {
    spawn_readers(
        backend,
        msgs,
        DOCUMENT_READERS,
        |backend, _, (checkout, key, reuse)| {
            let file_diff = |change: &_, of: &DiffOf| match of {
                DiffOf::Checkout { base, .. } => backend.vcs.file_diff(&checkout, change, base),
                DiffOf::Range { repo, read, .. } => backend.vcs.range_file_diff(repo, read, change),
            };
            let result =
                match &key {
                    Key::Diff(diff) => file_diff(&diff.change, &diff.of).map(Doc::Diff),
                    Key::Branch(branch) => backend
                        .vcs
                        .branch_log(&checkout, &branch.compared)
                        .map(Doc::Branch),
                    Key::Commit(commit) => backend
                        .vcs
                        .commit_diff(&checkout, &commit.commit.sha)
                        .map(|files| {
                            let changes: Vec<_> = files.iter().map(|(c, _)| c.clone()).collect();
                            let diffs = files.into_iter().map(|(c, d)| (c.path, d)).collect();
                            Doc::Folder(assemble(&changes, diffs, |_| {
                                Err(Cause::message("not read".into()))
                            }))
                        }),
                    Key::Folder(folder) => Ok(Doc::Folder(assemble(&folder.files, reuse, |c| {
                        file_diff(c, &folder.of).map_err(|e| Cause::of(&e))
                    }))),
                    Key::RangeBranch(branch) => backend
                        .vcs
                        .range_log(&branch.repo, &branch.range)
                        .map(Doc::Branch),
                }
                .map_err(|e| Cause::of(&e));
            vec![Msg::Document { key, result }]
        },
    )
}

/// Reads subagent transcripts.
type SubagentReader = Queue<(SessionName, AgentId), PathBuf>;

/// Reads agents' current activities.
type ActivityReader = Queue<SessionName, PathBuf>;

/// Serves reads of what the `backend` reaches.
fn spawn_readers<K, V>(
    backend: &Arc<Backend>,
    msgs: &Sender<Msg>,
    threads: NonZeroUsize,
    read: fn(&Backend, &K, V) -> Vec<Msg>,
) -> Arc<Queue<K, V>>
where
    K: Clone + Eq + std::hash::Hash + Send + 'static,
    V: Send + 'static,
{
    let backend = Arc::clone(backend);
    serve(threads, msgs, move |key, value| read(&backend, key, value))
}

fn spawn_subagent_readers(backend: &Arc<Backend>, msgs: &Sender<Msg>) -> Arc<SubagentReader> {
    spawn_readers(
        backend,
        msgs,
        SUBAGENT_READERS,
        |backend, (name, id), workdir| {
            vec![Msg::Subagent {
                name: name.clone(),
                id: id.clone(),
                detail: ops::subagent(backend.services(), name, &workdir, id)
                    .map_err(|e| Cause::of(&e)),
            }]
        },
    )
}

/// Reads what the transcripts and the files they name say.
fn spawn_transcript_readers(
    backend: &Arc<Backend>,
    msgs: &Sender<Msg>,
) -> (Arc<ActivityReader>, Arc<OutputReader>) {
    (
        spawn_activity_readers(backend, msgs),
        spawn_output_readers(backend, msgs),
    )
}

fn spawn_activity_readers(backend: &Arc<Backend>, msgs: &Sender<Msg>) -> Arc<ActivityReader> {
    spawn_readers(backend, msgs, SUBAGENT_READERS, |backend, name, workdir| {
        vec![Msg::Activity {
            name: name.clone(),
            detail: ops::activity_detail(backend.services(), name, &workdir)
                .map_err(|e| Cause::of(&e)),
        }]
    })
}

/// Reads what background commands have printed.
type OutputReader = Queue<(SessionName, TaskId), (PathBuf, Ticket)>;

fn spawn_output_readers(backend: &Arc<Backend>, msgs: &Sender<Msg>) -> Arc<OutputReader> {
    spawn_readers(
        backend,
        msgs,
        SUBAGENT_READERS,
        |backend, (name, id), (workdir, ticket)| {
            vec![Msg::CommandOutput(OutputRead {
                name: name.clone(),
                id: id.clone(),
                ticket,
                result: ops::command_output(backend.services(), name, &workdir, id)
                    .map_err(|e| Cause::of(&e)),
            })]
        },
    )
}

struct Probing {
    at: TranscriptRef,
    standing: Standing,
    seen: Option<TranscriptStamp>,
}

type Prober = Queue<SessionName, Probing>;

/// Reads a transcript for what `probing` asks. An answer that moved the
/// activity is followed by every agent's activity as the store now has it,
/// so the change shows without waiting for the next poll.
fn probe(backend: &Backend, name: &SessionName, probing: &Probing) -> Vec<Msg> {
    let result = ops::probe_transcript(
        backend.services(),
        name,
        &probing.at,
        &probing.standing,
        probing.seen.as_ref(),
    );
    let moved = matches!(result, Ok((_, Some(_))));
    let mut msgs = vec![Msg::Probed {
        name: name.clone(),
        standing: probing.standing.clone(),
        result: result.map(|(probe, _)| probe).map_err(|e| Cause::of(&e)),
    }];
    if moved {
        match backend.store.activities() {
            Ok(activities) => msgs.push(Msg::Activities(activities)),
            Err(e) => msgs.push(Msg::Done(Err(Cause::of(&e)))),
        }
    }
    msgs
}

type Titles = Queue<SessionName, (TranscriptRef, Option<ReadTo>)>;

fn read_title(
    backend: &Backend,
    name: &SessionName,
    (at, from): (TranscriptRef, Option<ReadTo>),
) -> Vec<Msg> {
    let read = ops::read_title(backend.services(), name, &at, from.as_ref());
    vec![Msg::TitleRead {
        name: name.clone(),
        at,
        result: read.map_err(|e| Cause::of(&e)),
    }]
}

/// Asks the model to name prompts on one thread, one at a time. A model
/// call takes seconds, so the form's typing pauses must not each start one.
type Namer = Queue<(), (Prompt, HarnessId, PromptEdit)>;

fn spawn_namer(
    ask: impl Fn(&Prompt, &HarnessId) -> Option<AgentName> + Send + Sync + 'static,
    msgs: &Sender<Msg>,
) -> Arc<Namer> {
    spawn_one_at_a_time(
        move |(prompt, harness, edit)| Msg::NameSuggested {
            edit,
            name: ask(&prompt, &harness),
        },
        msgs,
    )
}

/// Asks GitHub for pull requests' branches on one thread, one at a time.
type HeadLookups = Queue<(), (PullRequest, Ticket)>;

fn spawn_head_lookups(backend: &Arc<Backend>, msgs: &Sender<Msg>) -> Arc<HeadLookups> {
    let backend = Arc::clone(backend);
    spawn_one_at_a_time(
        move |(pr, ticket)| Msg::PullRequestBranch {
            ticket,
            result: backend
                .forge
                .pull_request_head(&pr)
                .map_err(|e| Cause::of(&e)),
        },
        msgs,
    )
}

/// Reads the folders of typed paths on one thread, one at a time.
type FolderReader = Queue<(), FolderRead>;

/// The paths being read. One that hangs stays, so it has one thread.
#[derive(Clone, Default)]
struct BeingRead(Arc<Mutex<HashSet<PathBuf>>>);

/// Held while its path is read.
struct Claim {
    path: PathBuf,
    of: BeingRead,
}

impl BeingRead {
    /// `None` while another has it.
    fn claim(&self, path: &Path) -> Option<Claim> {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        held.insert(path.to_path_buf()).then(|| Claim {
            path: path.to_path_buf(),
            of: self.clone(),
        })
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let mut held = self.of.0.lock().unwrap_or_else(PoisonError::into_inner);
        held.remove(&self.path);
    }
}

fn read_folders(being_read: &BeingRead, FolderRead { text, dir }: FolderRead) -> Msg {
    let found = if let Some(claim) = being_read.claim(&dir) {
        let text = text.clone();
        let read = bounded("reading the folders", SOURCE_BUDGET, move || {
            let found = folders_in(&dir, folders::split(&text).1);
            drop(claim);
            found
        });
        read.unwrap_or(Err(NoFolders::Slow))
    } else {
        Err(NoFolders::StillReading)
    };
    Msg::FoldersRead { text, found }
}

type Looker = Queue<(), PathBuf>;

/// How long the next look waits for one still going on. That one is left to
/// answer when it can, so a folder that hangs holds up no other.
const LOOK_HEAD: Duration = Duration::from_millis(250);

/// A look sends its own answer, since the next can begin before it is done.
fn spawn_looker(
    look: impl Fn(&Path) -> Result<SourceKind, Cause> + Send + Sync + 'static,
    msgs: &Sender<Msg>,
) -> Arc<Looker> {
    let look = Arc::new(look);
    let being_read = BeingRead::default();
    let late = msgs.clone();
    serve(NonZeroUsize::MIN, msgs, move |(), path: PathBuf| {
        if let Some(claim) = being_read.claim(&path) {
            let (look, late) = (Arc::clone(&look), late.clone());
            let _ = bounded("looking at a path", LOOK_HEAD, move || {
                let kind = look(&path);
                // Before the answer goes, so an ask that finds the path
                // held is always answered by it.
                drop(claim);
                let _ = late.send(Msg::LookedAt { path, kind });
            });
        }
        Vec::new()
    })
}

/// A path inside a repo stands for that repo. A folder of repos doesn't when
/// that one is the home directory or above it, which would hide every folder
/// of a user who keeps their home directory in git.
fn look_at(backend: &Backend, home: Option<&Path>, path: &Path) -> Result<SourceKind, Cause> {
    let kind = SourceKind::of(path, home, &backend.layout);
    if matches!(kind, SourceKind::Repo(_)) {
        return Ok(kind);
    }
    let around = ops::repo_for(backend.services(), path).map_err(|e| Cause::of(&e))?;
    let around = around.filter(|root| {
        !matches!(kind, SourceKind::Folder(_)) || !discover::too_wide(root.path(), home)
    });
    Ok(around.map_or(kind, SourceKind::Repo))
}

/// The folders in `dir` whose name starts with `start`, ignoring case. Hidden
/// ones only when that starts with a dot, and none that can't be typed.
fn folders_in(dir: &Path, start: &str) -> Result<Vec<String>, NoFolders> {
    let unreadable = |e: std::io::Error| NoFolders::Unreadable(e.kind());
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(unreadable)? {
        let entry = entry.map_err(unreadable)?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let wanted = starting(&name, start).is_some()
            && (start.starts_with('.') || !name.starts_with('.'))
            && !name.contains(char::is_control);
        if !wanted || !entry.path().is_dir() {
            continue;
        }
        if found.len() == folders::MOST {
            return Err(NoFolders::TooMany);
        }
        found.push(name);
    }
    found.sort_by_cached_key(|name| (name.to_lowercase(), name.clone()));
    Ok(found)
}

/// Asks for the pull requests of repos' branches, one thread per slow repo at
/// most.
type PullLists = Queue<RepoRoot, BTreeSet<BranchName>>;

/// Threads listing pull requests.
const PULL_LISTERS: NonZeroUsize = NonZeroUsize::MIN.saturating_add(1);

fn spawn_pull_listers(backend: &Arc<Backend>, msgs: &Sender<Msg>) -> Arc<PullLists> {
    spawn_readers(backend, msgs, PULL_LISTERS, |backend, root, branches| {
        vec![Msg::PullRequests {
            repo: root.clone(),
            heard: ops::branch_pull_requests(backend.services(), root, branches),
        }]
    })
}

/// Threads reading what is committed in a repo. More than one, so a slow repo
/// holds up only itself.
const GIT_READERS: NonZeroUsize = NonZeroUsize::MIN.saturating_add(1);

type RepoRefsReader = Queue<RepoRoot, ()>;

fn spawn_repo_refs_readers(backend: &Arc<Backend>, msgs: &Sender<Msg>) -> Arc<RepoRefsReader> {
    spawn_readers(backend, msgs, GIT_READERS, |backend, repo, ()| {
        vec![Msg::RepoRefs {
            repo: repo.clone(),
            result: backend.vcs.refs(repo).map_err(|e| Cause::of(&e)),
        }]
    })
}

type PullChecksReader = Queue<PullRequest, (RepoRoot, ListedAs)>;

fn spawn_pull_checks_readers(backend: &Arc<Backend>, msgs: &Sender<Msg>) -> Arc<PullChecksReader> {
    spawn_readers(
        backend,
        msgs,
        pull_checks::AT_ONCE,
        |backend, pr, (repo, listed)| {
            let result = backend
                .forge
                .pull_request_checks(&repo, pr)
                .map_err(|e| Cause::of(&e));
            vec![Msg::PullChecks {
                pr: pr.clone(),
                listed,
                result,
            }]
        },
    )
}

type RangeChangesReader = Queue<(SessionName, DiffRange), (RepoRoot, Tips)>;

fn spawn_range_changes_readers(
    backend: &Arc<Backend>,
    msgs: &Sender<Msg>,
) -> Arc<RangeChangesReader> {
    spawn_readers(
        backend,
        msgs,
        GIT_READERS,
        |backend, (name, range), (repo, tips)| {
            let result = backend
                .vcs
                .range_changes(&repo, range)
                .map_err(|e| Cause::of(&e));
            vec![Msg::RangeChanges {
                name: name.clone(),
                range: range.clone(),
                tips,
                result,
            }]
        },
    )
}

/// Answers requests on one thread of its own. A request still waiting when
/// a newer one comes is dropped, so only the latest is answered.
fn spawn_one_at_a_time<V: Send + 'static>(
    answer: impl Fn(V) -> Msg + Send + Sync + 'static,
    msgs: &Sender<Msg>,
) -> Arc<Queue<(), V>> {
    serve(NonZeroUsize::MIN, msgs, move |(), request| {
        vec![answer(request)]
    })
}

type Lookout = Queue<(), Look>;

/// What a scan for windows found of each running session, or why it
/// couldn't scan at all.
pub type Sightings = Result<HashMap<SessionName, Result<Company, Cause>>, Cause>;
type Scan = Arc<dyn Fn(Option<ClientId>) -> Sightings + Send + Sync>;

/// Looks for other windows on a thread each for the refresh's looks and for
/// the ones a decision waits on, the newest ask replacing
/// a waiting one.
struct Lookouts {
    refresh: Arc<Lookout>,
    decision: Arc<Lookout>,
}

impl Lookouts {
    fn request(&self, look: Look) {
        let queue = match look.need {
            Need::Refresh => &self.refresh,
            Need::Decision => &self.decision,
        };
        queue.request((), look);
    }
}

/// The company of every session the host answered for, and why it couldn't
/// for the rest.
fn companies(sightings: Vec<Sighting>) -> HashMap<SessionName, Result<Company, Cause>> {
    sightings
        .into_iter()
        .map(|Sighting { session, windows }| {
            let company = windows
                .map(|windows| {
                    let mut places: Vec<Place> = windows.into_iter().map(|w| w.place).collect();
                    places.sort();
                    Company::of(places)
                })
                .map_err(|e| Cause::of(&e));
            (session, company)
        })
        .collect()
}

fn host_scan(backend: &Arc<Backend>) -> Scan {
    let backend = Arc::clone(backend);
    Arc::new(move |own| {
        backend
            .services()
            .host
            .clients()
            .map_or(Ok(Vec::new()), |c| c.windows(own))
            .map(companies)
            .map_err(|e| Cause::of(&e))
    })
}

fn spawn_lookouts(scan: &Scan, msgs: &Sender<Msg>) -> Lookouts {
    Lookouts {
        refresh: spawn_lookout(scan, msgs),
        decision: spawn_lookout(scan, msgs),
    }
}

fn spawn_lookout(scan: &Scan, msgs: &Sender<Msg>) -> Arc<Lookout> {
    let scan = Arc::clone(scan);
    let look = move |Look { own, ticket, .. }| Msg::Elsewhere {
        ticket,
        found: scan(own),
    };
    spawn_one_at_a_time(look, msgs)
}

pub fn spawn(
    backend: Arc<Backend>,
    sources: Sources,
    home: Option<PathBuf>,
    msgs: Sender<Msg>,
) -> Workers {
    let snapshots = Arc::new(Snapshots::new(Arc::clone(&backend), msgs.clone()));
    let stopping = Arc::new(AtomicBool::new(false));
    let layout = backend.layout.clone();
    let cataloguer = spawn_cataloguer(
        move |dir| discover::catalogue(&[dir.to_path_buf()], &layout),
        Arc::clone(&backend),
        sources,
        home.clone(),
        Arc::clone(&stopping),
        msgs.clone(),
    );
    let refresh = spawn_refresher(
        Arc::clone(&backend),
        Arc::clone(&snapshots),
        &cataloguer,
        msgs.clone(),
    );
    let inspector = spawn_inspectors(&backend, &msgs);
    let subagents = spawn_subagent_readers(&backend, &msgs);
    let (activities, outputs) = spawn_transcript_readers(&backend, &msgs);
    let probers = spawn_readers(&backend, &msgs, PROBERS, |backend, name, probing| {
        probe(backend, name, &probing)
    });
    let titles = spawn_readers(&backend, &msgs, TITLE_READERS, read_title);
    let documents = spawn_document_readers(&backend, &msgs);
    let lookouts = spawn_lookouts(&host_scan(&backend), &msgs);
    let namer = {
        let backend = Arc::clone(&backend);
        spawn_namer(
            move |prompt, harness| {
                let limit = backend.host.name_limit();
                let question = agent_core::naming::question(prompt, limit);
                backend
                    .harnesses
                    .get(harness)
                    .and_then(|h| h.ask(&question).ok().flatten())
                    .as_deref()
                    .and_then(|reply| agent_core::naming::from_model(reply, limit))
            },
            &msgs,
        )
    };
    let heads = spawn_head_lookups(&backend, &msgs);
    let being_read = BeingRead::default();
    let folders = spawn_one_at_a_time(move |read| read_folders(&being_read, read), &msgs);
    let looker = {
        let backend = Arc::clone(&backend);
        spawn_looker(move |path| look_at(&backend, home.as_deref(), path), &msgs)
    };
    let pulls = spawn_pull_listers(&backend, &msgs);
    let repo_refs = spawn_repo_refs_readers(&backend, &msgs);
    let pull_checks = spawn_pull_checks_readers(&backend, &msgs);
    let range_changes = spawn_range_changes_readers(&backend, &msgs);
    let restarts = spawn_restarter(
        Arc::clone(&backend),
        Arc::clone(&snapshots),
        msgs.clone(),
        &stopping,
    );
    let makings = spawn_in_order(&backend, &snapshots, &msgs, make);
    let moves = spawn_in_order(&backend, &snapshots, &msgs, carry_out);
    let jobs = spawn_job_queue(backend, msgs.clone(), refresh.clone());
    Workers {
        jobs,
        restarts,
        makings,
        moves,
        stopping,
        inspector,
        subagents,
        activities,
        outputs,
        probers,
        titles,
        documents,
        namer,
        heads,
        folders,
        looker,
        catalogues: cataloguer.asks,
        pulls,
        repo_refs,
        pull_checks,
        range_changes,
        lookouts,
        refresh,
        msgs,
    }
}

/// Refreshes the snapshot when asked, coalescing requests, then sends what they
/// brought, and passes on what the harnesses reported in between. A refresh has
/// the catalogue read again, and goes by the last one read.
fn spawn_refresher(
    backend: Arc<Backend>,
    snapshots: Arc<Snapshots>,
    cataloguer: &Cataloguer,
    msgs: Sender<Msg>,
) -> Sender<Option<Msg>> {
    let (asks, latest) = (cataloguer.asks.sender(), Arc::clone(&cataloguer.latest));
    let (refresh, refresh_rx) = mpsc::channel::<Option<Msg>>();
    thread::spawn(move || {
        let mut heard = HashMap::new();
        loop {
            let msg = match refresh_rx.recv_timeout(ACTIVITY_POLL) {
                Ok(first) => {
                    let asked = std::iter::once(first).chain(refresh_rx.try_iter());
                    let brought: Vec<Msg> = asked.flatten().collect();
                    if let Some(asks) = Weak::upgrade(&asks) {
                        let _ = asks.send(Ask::Reread);
                    }
                    let latest = latest.lock();
                    let latest = latest.unwrap_or_else(PoisonError::into_inner).clone();
                    if snapshots.refresh(latest.as_deref()).is_err() {
                        return;
                    }
                    for msg in brought {
                        let _ = msgs.send(msg);
                    }
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => match backend.store.activities() {
                    Ok(activities) if activities != heard => {
                        heard.clone_from(&activities);
                        Msg::Activities(activities)
                    }
                    Ok(_) => continue,
                    Err(e) => Msg::Done(Err(Cause::of(&e))),
                },
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            };
            if msgs.send(msg).is_err() {
                return;
            }
        }
    });
    refresh
}

enum Ask {
    Reread,
    Add(NewSource),
}

struct Cataloguer {
    asks: Lane<Ask>,
    /// The last catalogue read.
    latest: Arc<Mutex<Option<Arc<Catalogue>>>>,
}

/// Searches one source after the other, each on a thread of its own for up to
/// [`SOURCE_BUDGET`].
struct Searches<F> {
    search: Arc<F>,
    being_read: BeingRead,
    /// What each source last gave, also one that took too long.
    found: Arc<Mutex<HashMap<PathBuf, Vec<Searched>>>>,
}

impl<F: Fn(&Path) -> Catalogue + Send + Sync + 'static> Searches<F> {
    /// `None` once `stopping`.
    fn read(&self, sources: &Sources, stopping: &AtomicBool) -> Option<Catalogue> {
        let mut all = Catalogue::default();
        for dir in sources.dirs() {
            if stopping.load(Ordering::SeqCst) {
                return None;
            }
            let read = self.source(dir);
            all.searched.extend(read.searched);
            all.warnings.extend(read.warnings);
        }
        Some(all)
    }

    fn keep(&self, folder: &RepoFolder) {
        let mut found = self.found.lock().unwrap_or_else(PoisonError::into_inner);
        let searched = vec![Searched::Folder(folder.searched())];
        found.insert(folder.path().to_path_buf(), searched);
    }

    fn source(&self, dir: &Path) -> Catalogue {
        let read = self.being_read.claim(dir).and_then(|claim| {
            let (search, found) = (Arc::clone(&self.search), Arc::clone(&self.found));
            let dir = dir.to_path_buf();
            let read = bounded("searching a source", SOURCE_BUDGET, move || {
                let read = search(&dir);
                let mut found = found.lock().unwrap_or_else(PoisonError::into_inner);
                found.insert(dir, read.searched.clone());
                drop(claim);
                read
            });
            read.ok()
        });
        read.unwrap_or_else(|| {
            let found = self.found.lock().unwrap_or_else(PoisonError::into_inner);
            Catalogue {
                searched: found.get(dir).cloned().unwrap_or_default(),
                warnings: vec![discover::Warning::Slow { dir: dir.into() }],
            }
        })
    }
}

fn offer((searched, warnings): (Vec<Searched>, Vec<String>)) -> Msg {
    Msg::Catalogue { searched, warnings }
}

/// Puts the repos of a folder that was saved where the next search will.
fn put(searched: &mut Vec<Searched>, folder: &RepoFolder, saved: &SavedEntry) {
    let new = folder.searched();
    let dir = match saved {
        SavedEntry::Added => new.dir(),
        SavedEntry::Covered(entry) => entry,
    };
    let there = searched.iter_mut().find_map(|searched| match searched {
        Searched::Folder(there) if there.dir() == dir => Some(there),
        Searched::Folder(_) | Searched::Repo(_) => None,
    });
    match there {
        Some(there) => there.add(new.repos().iter().cloned()),
        None => searched.insert(0, Searched::Folder(new)),
    }
}

/// Reads the catalogue when asked, coalescing requests, and adds folders to
/// the sources it is read from, on a thread of its own since a source can be
/// slow. Adds are carried out in order, also those still waiting when `asks`
/// drops, whether or not anyone hears the answer.
fn spawn_cataloguer(
    search: impl Fn(&Path) -> Catalogue + Send + Sync + 'static,
    backend: Arc<Backend>,
    mut sources: Sources,
    home: Option<PathBuf>,
    stopping: Arc<AtomicBool>,
    msgs: Sender<Msg>,
) -> Cataloguer {
    let latest = Arc::new(Mutex::new(None));
    let kept = Arc::clone(&latest);
    let searches = Searches {
        search: Arc::new(search),
        being_read: BeingRead::default(),
        found: Arc::default(),
    };
    let asks = Lane::new(move |asked: Receiver<Ask>| {
        let mut offered: Option<(Vec<Searched>, Vec<String>)> = None;
        while let Ok(first) = asked.recv() {
            for ask in std::iter::once(first).chain(asked.try_iter()) {
                let Ask::Add(NewSource { folder, ticket }) = ask else {
                    continue;
                };
                let file = backend.config.as_ref();
                let saved = add_source(file, home.as_deref(), &backend.layout, &folder);
                let result = saved.map_err(|e| Cause::of(&e)).map(|saved| {
                    sources = saved.sources;
                    searches.keep(&folder);
                    let new = offered.get_or_insert_default();
                    put(&mut new.0, &folder, &saved.entry);
                    let _ = msgs.send(offer(new.clone()));
                    saved.entry
                });
                let _ = msgs.send(Msg::SourceAdded(SourceAdded {
                    folder,
                    ticket,
                    result,
                }));
            }
            let Some(catalogue) = searches.read(&sources, &stopping) else {
                continue;
            };
            let warnings = catalogue.warnings.iter().map(ToString::to_string);
            let found = (catalogue.searched.clone(), warnings.collect());
            *kept.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(catalogue));
            if offered.as_ref() != Some(&found) {
                let _ = msgs.send(offer(found.clone()));
                offered = Some(found);
            }
        }
    });
    Cataloguer { asks, latest }
}

/// The one queue every [`Job`] goes through: they run one at a time in the
/// order sent, so what the user did first reaches an agent first.
fn spawn_job_queue(
    backend: Arc<Backend>,
    msgs: Sender<Msg>,
    refresh: Sender<Option<Msg>>,
) -> Lane<Job> {
    Lane::new(move |jobs: Receiver<Job>| {
        for job in jobs {
            let refreshes = job.refreshes();
            let answer = run(&backend, job, &msgs);
            if let Refreshes::BeforeAnswer = refreshes {
                let _ = refresh.send(answer);
                continue;
            }
            if answer.is_some_and(|msg| msgs.send(msg).is_err()) {
                return;
            }
            if let Refreshes::AfterAnswer = refreshes {
                let _ = refresh.send(None);
            }
        }
    })
}

fn spawn_in_order<T: Send + 'static>(
    backend: &Arc<Backend>,
    snapshots: &Arc<Snapshots>,
    msgs: &Sender<Msg>,
    each: fn(&Backend, &Snapshots, T, &Sender<Msg>),
) -> Lane<T> {
    let (backend, snapshots) = (Arc::clone(backend), Arc::clone(snapshots));
    let msgs = msgs.clone();
    Lane::new(move |sent| {
        for asked in sent {
            each(&backend, &snapshots, asked, &msgs);
        }
    })
}

/// The snapshot goes first, so the row it is said to be in is there. A move
/// that failed can have stopped and started the agent, so it has one too.
fn carry_out(
    backend: &Backend,
    snapshots: &Snapshots,
    Move { plan, ticket }: Move,
    msgs: &Sender<Msg>,
) {
    let moved = ops::move_to_repo(backend.services(), plan);
    let _ = snapshots.take();
    let (result, launch) = match moved {
        Ok(moved) => {
            let (launch, started) = match moved.launch {
                Ok(launch) => (Ok(()), Some(launch)),
                Err(why) => (Err(Cause::of(&why)), None),
            };
            let moved = Moved {
                repo: moved.repo,
                background: moved.background,
                notice: moved.new_repo_notice,
                launch,
            };
            (Ok(moved), started)
        }
        Err(why) => (Err(Cause::of(&why)), None),
    };
    let _ = msgs.send(Msg::Moved { ticket, result });
    if let Some(launch) = launch {
        follow_up(launch, ticket, msgs);
    }
}

/// The snapshot goes first, so what is said of the agent calls it by its title.
fn make(backend: &Backend, snapshots: &Snapshots, making: Making, msgs: &Sender<Msg>) {
    let Making {
        task,
        harness,
        ticket,
    } = making;
    let svc = backend.services();
    let made = svc
        .harness(&harness)
        .and_then(|harness| ops::make_no_repo(svc, &task, harness));
    if made.is_ok() {
        let _ = snapshots.take();
    }
    let _ = msgs.send(Msg::Made {
        ticket,
        result: made.map_err(|e| Cause::of(&e)),
    });
}

/// Runs restarts in the order they come, each answered with a snapshot and
/// then its own message. Once `stopping`, the ones still waiting are dropped.
/// A flag does that because a receiver goes on yielding what was sent
/// before its sender dropped.
fn spawn_restarter(
    backend: Arc<Backend>,
    snapshots: Arc<Snapshots>,
    msgs: Sender<Msg>,
    stopping: &Arc<AtomicBool>,
) -> Lane<Restart> {
    let stopping = Arc::clone(stopping);
    Lane::new(move |restarts: Receiver<Restart>| {
        for go in restarts {
            if stopping.load(Ordering::SeqCst) {
                return;
            }
            let name = go.name();
            let finish = match ops::restart(backend.services(), go) {
                Ok(restarted) => Finish::Restarted {
                    end: restarted.end,
                    label: restarted.label,
                },
                Err(ops::Error::WouldStop { stops, .. }) => Finish::Skipped(*stops),
                Err(e) => Finish::Failed(Cause::of(&e)),
            };
            let restarted = Msg::Restarted { name, finish };
            if snapshots.take().is_err() || msgs.send(restarted).is_err() {
                return;
            }
        }
    })
}

/// Starts the action detached from the TUI's terminal, reports that it
/// started, then waits for it alone (not for anything it backgrounds). A
/// failure comes back with its last line of stderr. Stderr goes to an
/// unlinked file rather than a pipe so the action never depends on the TUI
/// reading it, or dies writing to it after the TUI quits.
fn run_action(label: &str, launch: &CommandLine, msgs: &Sender<Msg>) -> Result<Outcome, Cause> {
    use std::io::{Read, Seek};
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let failed = |e: std::io::Error| Cause::message(format!("{label}: {e}"));
    if let Some(cwd) = launch.cwd.as_deref().filter(|cwd| !cwd.is_dir()) {
        return Err(Cause::message(format!(
            "{label}: {} is gone",
            cwd.display()
        )));
    }
    let mut log = tempfile::tempfile().map_err(failed)?;
    let mut command = Command::new(&launch.program);
    command.args(&launch.args);
    if let Some(cwd) = &launch.cwd {
        command.current_dir(cwd);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log.try_clone().map_err(failed)?)
        .process_group(0)
        .spawn()
        .map_err(|e| {
            Cause::message(format!(
                "{label}: starting {}: {e}",
                launch.program.display()
            ))
        })?;
    let _ = msgs.send(Msg::Done(Ok(Outcome::Started(label.to_string()))));
    let status = child.wait().map_err(failed)?;
    if status.success() {
        return Ok(Outcome::Finished(label.to_string()));
    }
    let mut stderr = String::new();
    let _ = log
        .rewind()
        .and_then(|()| log.take(STDERR_TAIL).read_to_string(&mut stderr));
    let last = stderr
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or_default();
    Err(Cause::message(format!(
        "{label} failed ({status}){}",
        if last.is_empty() {
            String::new()
        } else {
            format!(": {last}")
        }
    )))
}

/// Sends the snapshots the threads take. Each is taken and sent before the next
/// is begun, so none arrives after one that saw more.
struct Snapshots {
    backend: Arc<Backend>,
    msgs: Mutex<Sender<Msg>>,
}

impl Snapshots {
    fn new(backend: Arc<Backend>, msgs: Sender<Msg>) -> Self {
        Self {
            backend,
            msgs: Mutex::new(msgs),
        }
    }

    /// Without a `catalogue` nothing says whether a pin still stands for a
    /// repo in it, so all are kept.
    fn refresh(&self, catalogue: Option<&Catalogue>) -> Result<(), mpsc::SendError<()>> {
        let Some(catalogue) = catalogue else {
            return self.take();
        };
        self.send(|svc| {
            let refreshed = ops::refresh(svc, catalogue)?;
            ops::unpin_vanished(svc, &refreshed.vanished);
            Ok((refreshed.snapshot, refreshed.warnings))
        })
    }

    fn take(&self) -> Result<(), mpsc::SendError<()>> {
        self.send(ops::snapshot)
    }

    fn send(
        &self,
        take: impl FnOnce(Services<'_>) -> ops::Result<(Snapshot, Vec<discover::Warning>)>,
    ) -> Result<(), mpsc::SendError<()>> {
        let msgs = self.msgs.lock().unwrap_or_else(PoisonError::into_inner);
        msgs.send(Msg::Snapshot(
            take(self.backend.services())
                .map(|(snapshot, warnings)| {
                    (snapshot, warnings.iter().map(ToString::to_string).collect())
                })
                .map_err(|e| Cause::of(&e)),
        ))
        .map_err(|_| mpsc::SendError(()))
    }
}

fn image_error(result: ops::Result<()>) -> Result<(), ImageError> {
    result.map_err(|e| match e {
        ops::Error::Held { hold, .. } => ImageError::Held(hold),
        ops::Error::NoImagePaste(_) => ImageError::NoKey,
        e => ImageError::Failed(Cause::of(&e)),
    })
}

fn send_error(result: ops::Result<()>) -> Result<(), SendError> {
    result.map_err(|e| match e {
        ops::Error::Held { hold, .. } => SendError::Held(hold),
        e => SendError::Failed(Cause::of(&e)),
    })
}

fn detect_harnesses_msg(svc: agent_core::ops::Services<'_>, ticket: Ticket) -> Msg {
    Msg::HarnessesDetected {
        ticket,
        installed: ops::detect_harnesses(svc.harnesses)
            .into_iter()
            .filter(|h| h.availability == ops::HarnessAvailability::Installed)
            .map(|h| h.id)
            .collect(),
    }
}

fn set_default_harness_msg(
    backend: &Arc<Backend>,
    id: HarnessId,
    home: Option<&Path>,
    ticket: Ticket,
) -> Msg {
    let result = agent_core::config::set_default_harness(backend.config.as_ref(), home, &id)
        .map(|saved| (id, saved))
        .map_err(|e| Cause::message(e.to_string()));
    Msg::DefaultHarnessSet { ticket, result }
}

fn run_start(
    svc: agent_core::ops::Services<'_>,
    at: &Startable,
    harness: &HarnessId,
    ticket: Ticket,
    msgs: &Sender<Msg>,
) -> Option<Msg> {
    let result = svc
        .harness(harness)
        .and_then(|h| ops::start(svc, at, h, None))
        .map_err(|e| Cause::of(&e));
    launched(ticket, result, msgs)
}

fn run_estimate_handoff(svc: agent_core::ops::Services<'_>, at: &Startable, ticket: Ticket) -> Msg {
    Msg::HandoffEstimated {
        ticket,
        preview: ops::handoff_preview(svc, at),
    }
}

fn plan_switch(svc: Services<'_>, asked: SwitchAsked) -> Msg {
    let shown = ops::Asked::Shown(asked.shown);
    Msg::SwitchPlanned {
        ticket: asked.ticket,
        result: ops::plan_switch(svc, asked.at, shown, asked.to).map_err(|e| Cause::of(&e)),
    }
}

/// Runs `job`, returning its reply. An action replies later from its own
/// thread instead.
fn run(backend: &Arc<Backend>, job: Job, msgs: &Sender<Msg>) -> Option<Msg> {
    let svc = backend.services();
    let err = |e: ops::Error| Cause::of(&e);
    Some(match job {
        Job::CheckDir(path) => check_dir(path),
        Job::Run { label, launch } => {
            let msgs = msgs.clone();
            thread::spawn(move || {
                let _ = msgs.send(Msg::Done(run_action(&label, &launch, &msgs)));
            });
            return None;
        }
        Job::Start {
            at,
            harness,
            ticket,
        } => return run_start(svc, &at, &harness, ticket, msgs),
        Job::Resurrect { name, ticket } => {
            let result = ops::resurrect(svc, &name).map_err(err);
            return launched(ticket, result, msgs);
        }
        Job::EstimateHandoff { at, ticket } => run_estimate_handoff(svc, &at, ticket),
        Job::PlanSwitch(asked) => plan_switch(svc, asked),
        Job::Switch { go, ticket } => {
            return launched(ticket, ops::switch(svc, go).map_err(err), msgs);
        }
        Job::Launch {
            launch,
            harness,
            ticket,
        } => {
            return run_launch(svc, launch, &harness, ticket, msgs);
        }
        Job::Reply { to, prompt, ticket } => {
            let result = send_error(ops::inject(svc, &to, ops::Injection::Message(&prompt)));
            Msg::Sent { to, ticket, result }
        }
        Job::PasteImage { to } => {
            let result = image_error(ops::inject(svc, &to, ops::Injection::ImagePaste));
            Msg::ImagePasted { to, result }
        }
        Job::Observe { name, ticket } => Msg::Observed {
            ticket,
            result: svc.host.observe(&name).map_err(|e| Cause::of(&e)),
        },
        Job::ReadScrollback { name, root, ticket } => read_scrollback(svc, name, root, ticket),
        Job::DetectHarnesses { ticket } => detect_harnesses_msg(svc, ticket),
        Job::SetDefaultHarness { id, home, ticket } => {
            set_default_harness_msg(backend, id, home.as_deref(), ticket)
        }
        Job::Kill(kill) => Msg::Done(stop(svc, &kill).map_err(err)),
        Job::PlanRemoval { target, ticket } => Msg::RemovalPlanned {
            ticket,
            result: ops::plan_removal(svc, target)
                .and_then(ops::Planned::elsewhere)
                .map_err(err),
        },
        Job::PlanMove { name, to, ticket } => plan_move(svc, &name, &to, ticket),
        Job::ListBranches(asked) => list_branches(svc, asked),
        Job::Remove(approved, choices) => Msg::Removed {
            name: approved.name(),
            result: remove(svc, approved).map(|gone| with_branches(svc, gone, choices)),
        },
        Job::DeleteBranches(choices) => Msg::Done(Ok(Outcome::BranchesDeleted(
            ops::delete_selected(svc, choices),
        ))),
        Job::PlanRestart { at, shown, ticket } => Msg::RestartPlanned {
            ticket,
            result: ops::plan_restart(svc, at, ops::Asked::Shown(shown))
                .and_then(ops::Planned::elsewhere)
                .map_err(err),
        },
        Job::PlanRestarts { ticket, busy } => Msg::FleetPlanned {
            ticket,
            result: ops::plan_restarts(svc, &busy).map_err(err),
        },
        Job::CloseElsewhere { name, own } => Msg::ClosedElsewhere {
            closed: close_elsewhere(svc, &name, own).map_err(|e| Cause::of(&e)),
            name,
        },
        Job::Acknowledge(name) => return report_failure(svc.store.acknowledge(&name)),
        Job::Select(name) => return report_failure(svc.store.set_last_selected(&name)),
        Job::CloseGroup(group) => return unsaved(svc.store.close_group(&group)),
        Job::OpenGroup(group) => return unsaved(svc.store.open_group(&group)),
        Job::MarkHint(hint) => return report_failure(svc.store.mark_hint_shown(hint)),
        Job::Pin(name) => Msg::Done(
            svc.store
                .pin(&name)
                .map(|()| Outcome::Pinned(name))
                .map_err(|e| Cause::of(&e)),
        ),
        Job::Unpin(name) => Msg::Done(
            svc.store
                .unpin(&name)
                .map(|()| Outcome::Unpinned(name))
                .map_err(|e| Cause::of(&e)),
        ),
        Job::ListRepo(dir) => {
            Msg::Done(ops::list_repo(svc, &dir).map(Outcome::Listed).map_err(err))
        }
    })
}

fn check_dir(path: PathBuf) -> Msg {
    let found = if path.is_dir() {
        Found::Dir
    } else {
        Found::Nothing
    };
    Msg::DirChecked { path, found }
}

fn plan_move(svc: Services<'_>, name: &SessionName, to: &Path, ticket: Ticket) -> Msg {
    let planned = ops::movable(svc, name).and_then(|folder| ops::plan_move(svc, &folder, to));
    Msg::MovePlanned {
        ticket,
        result: planned
            .and_then(ops::Planned::elsewhere)
            .map_err(|e| Cause::of(&e)),
    }
}

/// The session is shown at once, and how it got on follows.
fn launched(ticket: Ticket, result: Result<Launch, Cause>, msgs: &Sender<Msg>) -> Option<Msg> {
    let launch = match result {
        Ok(launch) => launch,
        Err(why) => {
            return Some(Msg::Launched {
                ticket,
                result: Err(why),
            });
        }
    };
    let shown = Arrived {
        session: launch.session.clone(),
        spec: launch.spec.clone(),
    };
    let _ = msgs.send(Msg::Launched {
        ticket,
        result: Ok(shown),
    });
    follow_up(launch, ticket, msgs);
    None
}

/// Sends how `launch` got on. The wait has a thread of its own, since it can
/// take seconds, which starts once the session was sent to be shown so its
/// answer can't come first.
fn follow_up(launch: Launch, ticket: Ticket, msgs: &Sender<Msg>) {
    let msgs = msgs.clone();
    thread::spawn(move || {
        let name = launch.session.clone();
        let how = launch.wait();
        let _ = msgs.send(Msg::Started { name, ticket, how });
    });
}

/// What a job with nothing to report unless it failed replies.
fn report_failure<E: std::error::Error + 'static>(result: Result<(), E>) -> Option<Msg> {
    result.err().map(|e| Msg::Done(Err(Cause::of(&e))))
}

/// A group that couldn't be saved is still as the user put it until they quit.
fn unsaved(result: Result<(), StoreError>) -> Option<Msg> {
    let said = |e| Cause::message(format!("couldn't save what is collapsed: {e}"));
    result.err().map(|e| Msg::Done(Err(said(e))))
}

fn run_launch(
    svc: ops::Services<'_>,
    launch: Launchable,
    harness: &HarnessId,
    ticket: Ticket,
    msgs: &Sender<Msg>,
) -> Option<Msg> {
    let result = match launch_session(svc, launch, harness) {
        Err(ops::Unfinished::AgentMade { worktree, why }) => {
            return Some(Msg::MadeNotStarted {
                ticket,
                worktree: *worktree,
                why: Cause::of(&why),
            });
        }
        result => result.map_err(|e| Cause::of(&ops::Error::from(e))),
    };
    launched(ticket, result, msgs)
}

fn launch_session(
    svc: ops::Services<'_>,
    launch: Launchable,
    harness: &HarnessId,
) -> Result<ops::Launch, ops::Unfinished> {
    let repo_of = |choice: RepoChoice| match choice {
        RepoChoice::Known(root) => Ok(root),
        RepoChoice::Path(path) => ops::repo_for(svc, &path)?.ok_or(ops::Error::NotARepo(path)),
    };
    Ok(match launch {
        Launchable::Create { name, repo, task } => ops::create(
            svc,
            &name,
            &repo_of(repo)?,
            task.as_ref(),
            svc.harness(harness)?,
        )?,
        Launchable::Continue {
            name,
            repo,
            task,
            from,
        } => ops::continue_in(
            svc,
            &name,
            &repo_of(repo)?,
            task.as_ref(),
            &from,
            svc.harness(harness)?,
        )?,
        Launchable::Attach { name, task } => ops::join(svc, &name.session(), task.as_ref())?,
        Launchable::Checkout {
            name,
            naming,
            repo,
            target,
        } => ops::checkout_launch(
            svc,
            &repo_of(repo)?,
            &target,
            match naming {
                CheckoutNaming::Form => Some(name),
                CheckoutNaming::Branch => None,
            },
            svc.harness(harness)?,
        )?,
        Launchable::Resurrect(name) => ops::resurrect(svc, &name.session())?,
        Launchable::Start { at, task } => ops::start(svc, &at, svc.harness(harness)?, task)?,
    })
}

fn stop(svc: ops::Services<'_>, kill: &Kill) -> ops::Result<Outcome> {
    let background = ops::kill(svc, kill)?;
    let name = kill.name().clone();
    Ok(Outcome::Killed { name, background })
}

fn remove(svc: ops::Services<'_>, approved: Approved) -> Result<Gone, Cause> {
    match ops::remove(svc, approved).map_err(|e| Cause::of(&e))? {
        Removed::Session { background, .. } => Ok(Gone {
            background,
            branches: None,
            warnings: Vec::new(),
        }),
        Removed::Agent {
            worktree,
            background,
            warnings,
            ..
        } => Ok(trashed(svc, &[worktree], background, warnings)),
        Removed::Folder {
            background,
            warnings,
            ..
        } => Ok(trashed(svc, &[], background, warnings)),
    }
}

fn list_branches(svc: Services<'_>, asked: ListBranches) -> Msg {
    Msg::BranchesListed(BranchesListed {
        ticket: asked.ticket,
        removal: asked.removal,
        result: ops::list_branches(svc, asked.repo).map_err(|e| Cause::of(&e)),
    })
}

fn with_branches(svc: Services<'_>, mut gone: Gone, choices: Option<BranchChoices>) -> Gone {
    if let Some(choices) = choices {
        let deleted = ops::delete_selected(svc, choices);
        gone.branches = deleted.count;
        let kept = deleted.warnings.into_iter().map(Cause::message);
        gone.warnings.extend(kept);
    }
    gone
}

/// Starts emptying the trash a removal filled, and says how it went.
fn trashed(
    svc: ops::Services<'_>,
    removed: &[AgentWorktree],
    background: BackgroundFate,
    warnings: Vec<String>,
) -> Gone {
    let mut warnings: Vec<_> = warnings.into_iter().map(Cause::message).collect();
    if let Err(e) = ops::spawn_sweep(svc, removed) {
        warnings.push(Cause::of(&e));
    }
    Gone {
        background,
        branches: None,
        warnings,
    }
}

fn close_elsewhere(
    svc: ops::Services<'_>,
    name: &SessionName,
    own: Option<ClientId>,
) -> Result<usize, HostError> {
    let Some(clients) = svc.host.clients() else {
        return Ok(0);
    };
    let Some(sighting) = clients
        .windows(own)?
        .into_iter()
        .find(|sighting| sighting.session == *name)
    else {
        return Ok(0);
    };
    let others = sighting.windows?;
    clients.detach(&others)?;
    Ok(others.len())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use agent_core::discover::SearchedFolder;

    use super::*;
    use agent_core::revision::ReadRange;

    use crate::document::CommitKey;
    use crate::fixtures::PATIENCE;

    fn ticket_of(reply: &Msg) -> Ticket {
        match reply {
            Msg::Elsewhere { ticket, .. } => *ticket,
            _ => panic!("a look's answer"),
        }
    }

    #[test]
    fn a_browser_is_opened_in_the_users_own_locale() {
        let link = crate::fixtures::link("https://example.com");
        assert_eq!(opening("xdg-open", &link).get_envs().count(), 0);
    }

    #[test]
    fn an_opener_that_fails_or_is_missing_is_an_error() {
        let link = crate::fixtures::link("https://example.com");
        assert!(open_with("true", &link).is_ok());
        for opener in ["false", "no-such-opener"] {
            assert!(open_with(opener, &link).is_err(), "{opener}");
        }
    }

    #[test]
    fn a_prompt_look_is_answered_while_a_refresh_scan_is_still_running() {
        let (msgs, replies) = mpsc::channel();
        let (release, gate) = mpsc::channel::<()>();
        let gate = Mutex::new(gate);
        let (began, scanning) = mpsc::channel();
        let calls = Arc::new(AtomicUsize::new(0));
        let scan: Scan = {
            let calls = Arc::clone(&calls);
            Arc::new(move |_| {
                if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    let _ = began.send(());
                    let _ = gate.lock().expect("gate").recv_timeout(PATIENCE);
                }
                Ok(HashMap::new())
            })
        };
        let lookouts = spawn_lookouts(&scan, &msgs);
        let mut m = crate::fixtures::fleet(1);
        let (slow, quick) = (m.start_look(), m.start_look());
        let look = |ticket, need| Look {
            own: None,
            ticket,
            need,
        };
        lookouts.request(look(slow, Need::Refresh));
        scanning
            .recv_timeout(PATIENCE)
            .expect("the refresh scan began");
        lookouts.request(look(quick, Need::Decision));
        let first = replies.recv_timeout(PATIENCE).expect("an answer");
        assert_eq!(
            ticket_of(&first),
            quick,
            "the refresh scan is still blocked"
        );
        release.send(()).expect("released");
        let second = replies.recv_timeout(PATIENCE).expect("the refresh answer");
        assert_eq!(ticket_of(&second), slow);
    }

    struct SharedHost(Arc<agent_core::testing::FakeHost>);

    impl agent_core::ports::SessionHost for SharedHost {
        fn name_limit(&self) -> agent_core::names::NameLimit {
            self.0.name_limit()
        }
        fn sessions(
            &self,
        ) -> Result<Vec<agent_core::sessions::SessionInfo>, agent_core::ports::HostError> {
            self.0.sessions()
        }
        fn liveness(
            &self,
            within: std::time::Duration,
        ) -> Result<Vec<(SessionName, agent_core::sessions::Liveness)>, agent_core::ports::HostError>
        {
            self.0.liveness(within)
        }
        fn attach(
            &self,
            name: &SessionName,
            how: agent_core::sessions::Attachment,
            when_down: agent_core::sessions::WhenDown,
        ) -> agent_core::process::LaunchSpec {
            self.0.attach(name, how, when_down)
        }
        fn observe(
            &self,
            name: &SessionName,
        ) -> Result<agent_core::sessions::Observation, agent_core::ports::HostError> {
            self.0.observe(name)
        }
        fn create(
            &self,
            name: &agent_core::names::HostName,
            pane: &agent_core::sessions::PaneCommand,
        ) -> Result<agent_core::sessions::Word, agent_core::ports::HostError> {
            self.0.create(name, pane)
        }
        fn start_detached(
            &self,
            name: &SessionName,
        ) -> Result<agent_core::sessions::Word, agent_core::ports::HostError> {
            self.0.start_detached(name)
        }
        fn kill(
            &self,
            session: &agent_core::model::Running,
        ) -> Result<(), agent_core::ports::HostError> {
            self.0.kill(session)
        }
        fn reserve(
            &self,
            session: &agent_core::tenancy::DeletableSession,
        ) -> Result<Box<dyn agent_core::ports::Reserved + '_>, agent_core::ports::HostError>
        {
            self.0.reserve(session)
        }
        fn write(
            &self,
            name: &SessionName,
            bytes: &[u8],
        ) -> Result<(), agent_core::ports::HostError> {
            self.0.write(name, bytes)
        }
        fn screen(
            &self,
            name: &SessionName,
            extent: agent_core::sessions::Extent,
            rendering: agent_core::sessions::Rendering,
        ) -> Result<String, agent_core::ports::HostError> {
            self.0.screen(name, extent, rendering)
        }
        fn clients(&self) -> Option<&dyn agent_core::ports::ClientControl> {
            self.0.clients()
        }
        fn own_session(&self, var: &dyn Fn(&str) -> Option<String>) -> Option<SessionName> {
            self.0.own_session(var)
        }
        fn nesting_env(&self) -> Vec<String> {
            self.0.nesting_env()
        }
    }

    fn backend_in(
        dir: &std::path::Path,
        host: impl agent_core::ports::SessionHost + 'static,
    ) -> (Arc<Backend>, RepoRoot) {
        use agent_core::testing::{FakeForge, FakeHarnesses, FakeVcs, MemStore};
        let root = dir.join("src/api");
        std::fs::create_dir_all(&root).expect("creates");
        let vcs = FakeVcs::new(&root);
        let repo = vcs.root.clone();
        let backend = Backend {
            vcs: Box::new(vcs),
            forge: Box::new(FakeForge::default()),
            host: Box::new(host),
            store: Box::new(MemStore::default()),
            harnesses: Box::new(FakeHarnesses::default()),
            config: Box::new(agent_core::testing::MemConfigFile::default()),
            layout: agent_core::paths::Layout::new(dir.join("w")).expect("absolute"),
            exe: "/bin/agent".into(),
            own: None,
            attachment: agent_core::sessions::Attachment::Window,
        };
        (Arc::new(backend), repo)
    }

    #[test]
    fn a_launch_that_made_its_agent_and_didnt_start_it_says_so() {
        use agent_core::testing::{FakeHost, Journal};
        let dir = tempfile::tempdir().expect("a temp dir");
        let host = Arc::new(FakeHost::with(Journal::default()));
        *host.create_fails.lock().expect("lock") = true;
        let (backend, repo) = backend_in(dir.path(), SharedHost(Arc::clone(&host)));
        let harness = backend.services().harnesses.default_harness().id().clone();
        let folder = backend.layout.own_folder("stats".parse().expect("parses"));
        std::fs::create_dir_all(folder.path()).expect("creates");
        let (msgs, _replies) = mpsc::channel();
        let job = Job::Launch {
            launch: Launchable::Continue {
                name: "fix".parse().expect("parses"),
                repo: RepoChoice::Known(repo),
                task: None,
                from: agent_core::predecessor::Predecessor {
                    folder,
                    title: None,
                },
            },
            harness,
            ticket: crate::fixtures::fleet(1).ticket(),
        };
        let answer = run(&backend, job, &msgs);
        assert!(matches!(answer, Some(Msg::MadeNotStarted { .. })));
    }

    #[test]
    fn an_image_paste_and_a_message_run_on_one_queue_in_the_order_they_were_sent() {
        use agent_core::ports::SessionHost;
        use agent_core::testing::{FakeHost, Journal};
        let dir = tempfile::tempdir().expect("a temp dir");
        let host = Arc::new(FakeHost::with(Journal::default()));
        let (backend, _) = backend_in(dir.path(), SharedHost(Arc::clone(&host)));
        let (msgs, replies) = mpsc::channel();
        let (refresh, _) = mpsc::channel();
        let jobs = spawn_job_queue(backend, msgs, refresh);
        let to: SessionName = "fix".parse().expect("parses");
        let mut m = crate::fixtures::fleet(1);
        jobs.send(Job::PasteImage { to: to.clone() }).expect("sent");
        jobs.send(Job::Reply {
            to: to.clone(),
            prompt: "hi".parse().expect("a prompt"),
            ticket: m.ticket(),
        })
        .expect("sent");
        drop(jobs);
        let answers: Vec<&str> = replies
            .try_iter()
            .map(|msg| match msg {
                Msg::ImagePasted { .. } => "image",
                Msg::Sent { .. } => "message",
                _ => "other",
            })
            .collect();
        assert_eq!(answers, ["image", "message"]);
        let written: Vec<Vec<u8>> = host
            .written
            .lock()
            .expect("lock")
            .iter()
            .map(|(_, bytes)| bytes.clone())
            .collect();
        assert_eq!(written, [b"<image>".to_vec(), b"hi\r".to_vec()]);
        let _ = host.name_limit();
    }

    #[test]
    fn a_session_is_shown_before_it_is_known_why_it_didnt_start() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let host = agent_core::testing::FakeHost::default();
        let program = host.listens();
        let (backend, repo) = backend_in(dir.path(), host);
        let harness = backend.services().harnesses.default_harness().id().clone();
        let (msgs, replies) = mpsc::channel();
        let ticket = crate::fixtures::fleet(1).ticket();
        let job = Job::Launch {
            launch: Launchable::Create {
                name: "fix".parse().expect("parses"),
                repo: RepoChoice::Known(repo),
                task: None,
            },
            harness,
            ticket,
        };
        let worker = thread::spawn(move || run(&backend, job, &msgs).is_none());
        let shown = replies.recv_timeout(PATIENCE);
        assert!(matches!(shown, Ok(Msg::Launched { result: Ok(_), .. })));
        assert!(replies.try_recv().is_err(), "the program is still starting");
        program
            .send(agent_core::sessions::Began::Failed(
                agent_core::sessions::Reason::said("no such program"),
            ))
            .expect("is waited for");
        assert!(worker.join().expect("runs"), "nothing else is answered");
        let Ok(Msg::Started {
            name,
            ticket: answered,
            how: Err(why),
        }) = replies.recv_timeout(PATIENCE)
        else {
            panic!("the failure follows");
        };
        assert_eq!((name.as_str(), answered), ("fix", ticket));
        assert!(
            why.to_string()
                .starts_with("fix didn't start: no such program"),
            "{why}"
        );
    }

    fn making(backend: &Backend) -> Making {
        Making {
            task: "pull stats".parse().expect("a prompt"),
            harness: backend.services().harnesses.default_harness().id().clone(),
            ticket: crate::fixtures::fleet(1).ticket(),
        }
    }

    #[test]
    fn an_agent_made_and_not_started_is_an_idle_row_that_enter_starts_with_its_task() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let host = Arc::new(agent_core::testing::FakeHost::default());
        let (backend, _) = backend_in(dir.path(), SharedHost(Arc::clone(&host)));
        let (msgs, replies) = mpsc::channel();
        let snapshots = Snapshots::new(Arc::clone(&backend), msgs.clone());
        make(&backend, &snapshots, making(&backend), &msgs);
        let listed = replies.try_recv().expect("a snapshot comes first");
        let Ok(Msg::Made { result: Ok(at), .. }) = replies.try_recv() else {
            panic!("then the agent");
        };
        assert!(host.created.lock().expect("lock").is_empty());

        let mut m = crate::fixtures::fleet(0);
        m.harnesses.set_default(making(&backend).harness);
        crate::update::update(&mut m, listed);
        m.set_cursor(crate::model::Cursor::Entry(at.name()));
        assert_eq!(m.called(&at.name()).to_string(), "pull stats");
        let enter = KeyEvent::from(crossterm::event::KeyCode::Enter);
        let mut effects = crate::update::update(&mut m, Msg::Key(enter));
        let Some(crate::update::Effect::Job(job @ Job::Start { .. })) = effects.pop() else {
            panic!("it starts");
        };
        assert!(run(&backend, job, &msgs).is_none());
        assert_eq!(host.created.lock().expect("lock").len(), 1);
        let record = backend.store.record(&at.name()).expect("reads");
        let record = record.expect("is kept");
        assert!(
            record
                .pending()
                .is_some_and(agent_core::record::PendingPrompt::has_a_task)
        );
        assert_eq!(record.task().map(Prompt::as_str), Some("pull stats"));
    }

    #[test]
    fn a_snapshot_begun_before_an_agent_was_made_never_follows_the_one_that_lists_it() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let host = agent_core::testing::FakeHost::default();
        let (backend, _) = backend_in(dir.path(), host);
        let (msgs, replies) = mpsc::channel();
        let snapshots = Snapshots::new(Arc::clone(&backend), msgs.clone());
        let (began, begun) = mpsc::channel();
        let (finish, finished) = mpsc::channel::<()>();
        thread::scope(|s| {
            let snapshots = &snapshots;
            s.spawn(move || {
                snapshots.send(|svc| {
                    let older = ops::snapshot(svc);
                    began.send(()).expect("is waited for");
                    let _ = finished.recv_timeout(PATIENCE);
                    older
                })
            });
            begun.recv_timeout(PATIENCE).expect("one is being taken");
            s.spawn(|| make(&backend, snapshots, making(&backend), &msgs));
            let early = replies.recv_timeout(std::time::Duration::from_millis(200));
            finish.send(()).expect("is waited for");
            assert!(early.is_err(), "a newer one waits for it");
        });
        let agents = |msg| match msg {
            Ok(Msg::Snapshot(Ok((snapshot, _)))) => snapshot.entries().count(),
            _ => panic!("a snapshot"),
        };
        let older = agents(replies.try_recv());
        assert_eq!(agents(replies.try_recv()), older + 1);
        assert!(matches!(
            replies.try_recv(),
            Ok(Msg::Made { result: Ok(_), .. })
        ));
    }

    #[test]
    fn a_making_that_made_nothing_is_an_error_with_no_snapshot() {
        let dir = tempfile::tempdir().expect("a temp dir");
        std::fs::create_dir_all(dir.path().join("w")).expect("creates");
        std::os::unix::fs::symlink(dir.path(), dir.path().join("w/.no-repo")).expect("links");
        let host = agent_core::testing::FakeHost::default();
        let (backend, _) = backend_in(dir.path(), host);
        let (msgs, replies) = mpsc::channel();
        let snapshots = Snapshots::new(Arc::clone(&backend), msgs.clone());
        make(&backend, &snapshots, making(&backend), &msgs);
        let answer = replies.try_recv();
        assert!(matches!(answer, Ok(Msg::Made { result: Err(_), .. })));
        assert!(replies.try_recv().is_err(), "nothing else is answered");
    }

    #[test]
    fn a_busy_action_worker_holds_up_no_making_and_quitting_finishes_one() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let host = Arc::new(agent_core::testing::FakeHost::default());
        let (backend, _) = backend_in(dir.path(), SharedHost(Arc::clone(&host)));
        let (msgs, replies) = mpsc::channel();
        let sources = Sources::default();
        let workers = spawn(Arc::clone(&backend), sources, None, msgs);
        let busy = host.written.lock().expect("lock");
        let to = "fix".parse().expect("parses");
        workers.jobs.send(Job::PasteImage { to }).expect("sent");
        workers.makings.send(making(&backend)).expect("sent");
        let made = |msg: Msg| matches!(msg, Msg::Made { result: Ok(_), .. });
        let mut answers = std::iter::from_fn(|| replies.recv_timeout(PATIENCE).ok());
        assert!(answers.any(made), "while the action worker waits");
        drop(busy);

        workers.makings.send(making(&backend)).expect("sent");
        drop(workers);
        assert!(replies.try_iter().any(made), "before quitting returns");
    }

    #[test]
    fn folders_are_read_as_the_disk_has_them_and_what_is_no_folder_is_left_out() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let at = dir.path();
        for name in ["Repos", "reports", ".rc", "other", "re\nd"] {
            std::fs::create_dir(at.join(name)).expect("creates");
        }
        std::fs::write(at.join("readme"), "").expect("writes");
        std::os::unix::fs::symlink(at.join("other"), at.join("relink")).expect("links");
        std::os::unix::fs::symlink(at.join("none"), at.join("rebroken")).expect("links");
        let being_read = BeingRead::default();
        let read = |dir: &Path, start: &str| {
            let text = format!("~/{start}");
            let dir = dir.to_path_buf();
            let (asked, Msg::FoldersRead { text, found }) = (
                text.clone(),
                read_folders(&being_read, FolderRead { text, dir }),
            ) else {
                panic!("an answer about the folders");
            };
            assert_eq!(text, asked);
            found
        };
        let names = |names: &[&str]| Ok(names.iter().map(ToString::to_string).collect());
        assert_eq!(read(at, "re"), names(&["relink", "reports", "Repos"]));
        assert_eq!(read(at, "RE"), names(&["relink", "reports", "Repos"]));
        assert_eq!(
            read(at, ""),
            names(&["other", "relink", "reports", "Repos"])
        );
        assert_eq!(read(at, "."), names(&[".rc"]));
        assert_eq!(read(at, "x"), names(&[]));
        let unreadable = |kind| Err(NoFolders::Unreadable(kind));
        let missing = read(&at.join("none"), "");
        assert_eq!(missing, unreadable(std::io::ErrorKind::NotFound));
        let file = read(&at.join("readme"), "");
        assert_eq!(file, unreadable(std::io::ErrorKind::NotADirectory));
        for n in 0..=folders::MOST {
            std::fs::create_dir(at.join(format!("many{n}"))).expect("creates");
        }
        assert_eq!(read(at, "many"), Err(NoFolders::TooMany));
        assert_eq!(read(at, "many1000"), names(&["many1000"]));
        let claim = being_read.claim(at);
        assert!(claim.is_some());
        assert_eq!(read(at, "re"), Err(NoFolders::StillReading));
        assert_eq!(read(&at.join("other"), ""), names(&[]), "only that one");
        drop(claim);
        assert!(read(at, "x").is_ok());
    }

    #[test]
    fn a_path_that_hangs_holds_up_no_other_and_is_answered_when_it_can_be() {
        let (msgs, replies) = mpsc::channel();
        let (free, held) = mpsc::channel::<()>();
        let held = Mutex::new(held);
        let (begins, begun) = mpsc::channel();
        let look = move |path: &Path| {
            if path.ends_with("hung") {
                begins.send(()).expect("sent");
                let _ = held.lock().expect("a lock").recv();
            }
            Ok(SourceKind::Neither)
        };
        let looker = spawn_looker(look, &msgs);
        let answered = || match replies.recv_timeout(PATIENCE) {
            Ok(Msg::LookedAt { path, .. }) => path,
            _ => panic!("an answer about a path"),
        };
        looker.request((), "/hung".into());
        begun.recv_timeout(PATIENCE).expect("begins");
        looker.request((), "/fine".into());
        assert_eq!(answered(), Path::new("/fine"));
        free.send(()).expect("sent");
        assert_eq!(answered(), Path::new("/hung"));
    }

    #[test]
    fn a_path_inside_a_repo_is_that_repo_also_when_it_holds_others() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let host = agent_core::testing::FakeHost::default();
        let (backend, repo) = backend_in(dir.path(), host);
        let inside = repo.path().join("src");
        let vendor = repo.path().join("vendor");
        std::fs::create_dir_all(&inside).expect("creates");
        std::fs::create_dir_all(vendor.join("lib/.git")).expect("creates");
        for path in [&inside, &vendor] {
            let kind = look_at(&backend, None, path).expect("looks");
            assert!(matches!(kind, SourceKind::Repo(root) if root == repo));
        }
        let home = Some(repo.path());
        let kind = look_at(&backend, home, &vendor).expect("looks");
        assert!(matches!(kind, SourceKind::Folder(_)), "a home in git");
    }

    #[test]
    fn a_pin_goes_only_once_a_catalogue_was_read_that_no_source_is_missing_from() {
        for (source, kept) in [("/hung", 1), ("/fine", 0)] {
            let world = agent_core::testing::World::new();
            world.agent("fix", agent_core::testing::Doing::Idle);
            let (backend, _dir) = world.into_backend();
            let backend = Arc::new(backend);
            let gone = "gone".parse().expect("a name");
            backend.store.pin(&gone).expect("pins");
            let (search, _free) = held_search();
            let (cataloguer, replies, msgs) = catalogue_of(&backend, search, &[source]);
            let snapshots = Arc::new(Snapshots::new(Arc::clone(&backend), msgs.clone()));
            let refresh = spawn_refresher(Arc::clone(&backend), snapshots, &cataloguer, msgs);
            let next = || {
                let mut answers = std::iter::from_fn(|| replies.recv_timeout(PATIENCE).ok());
                let answer = answers.find(|msg| !matches!(msg, Msg::Activities(_)));
                answer.expect("an answer")
            };
            let pins = || backend.store.pinned().expect("reads").len();
            refresh.send(None).expect("sent");
            let first = [next(), next()];
            assert!(first.iter().any(|msg| matches!(msg, Msg::Catalogue { .. })));
            assert_eq!(pins(), 1, "before one was read");
            refresh.send(None).expect("sent");
            assert!(matches!(next(), Msg::Snapshot(Ok(_))));
            assert_eq!(pins(), kept, "{source}");
        }
    }

    /// A search of sources that hangs in `/hung` until the sender drops, and
    /// finds a repo in each.
    fn held_search() -> (
        impl Fn(&Path) -> Catalogue + Send + Sync + 'static,
        Sender<()>,
    ) {
        let (free, held) = mpsc::channel::<()>();
        let held = Mutex::new(held);
        let search = move |dir: &Path| {
            if dir == Path::new("/hung") {
                let _ = held.lock().expect("a lock").recv();
            }
            Catalogue {
                searched: vec![Searched::Folder(SearchedFolder::new(
                    dir.into(),
                    dir.into(),
                    RepoRoot::new(dir.join("repo")),
                ))],
                warnings: Vec::new(),
            }
        };
        (search, free)
    }

    fn catalogue_of(
        backend: &Arc<Backend>,
        search: impl Fn(&Path) -> Catalogue + Send + Sync + 'static,
        sources: &[&str],
    ) -> (Cataloguer, mpsc::Receiver<Msg>, Sender<Msg>) {
        let (msgs, replies) = mpsc::channel();
        let sources = Sources::new(sources.iter().map(PathBuf::from).collect());
        let backend = Arc::clone(backend);
        let stopping = Arc::default();
        let cataloguer = spawn_cataloguer(search, backend, sources, None, stopping, msgs.clone());
        (cataloguer, replies, msgs)
    }

    fn offered(replies: &mpsc::Receiver<Msg>) -> (Vec<PathBuf>, usize) {
        let Ok(Msg::Catalogue { searched, warnings }) = replies.recv_timeout(PATIENCE) else {
            panic!("a catalogue");
        };
        let repos = discover::by_name(&searched).into_iter();
        let repos = repos.map(|repo| repo.path().to_path_buf()).collect();
        (repos, warnings.len())
    }

    /// `repos` in `dir`, with a repo in it, to add.
    fn new_source(dir: &Path) -> NewSource {
        let at = dir.canonicalize().expect("exists").join("repos");
        let SourceKind::Folder(folder) = crate::fixtures::source_at(&at, &["api"]) else {
            panic!("holds a repo");
        };
        NewSource {
            folder: Arc::new(folder),
            ticket: crate::fixtures::fleet(0).ticket(),
        }
    }

    #[test]
    fn a_source_that_hangs_keeps_its_repos_and_holds_up_no_other_and_no_add() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let (backend, _) = backend_in(dir.path(), agent_core::testing::FakeHost::default());
        let (search, free) = held_search();
        let (cataloguer, replies, _msgs) = catalogue_of(&backend, search, &["/hung", "/fine"]);
        let ask = |ask| cataloguer.asks.send(ask).expect("sent");
        let (fine, hung) = (PathBuf::from("/fine/repo"), PathBuf::from("/hung/repo"));
        free.send(()).expect("sent");
        ask(Ask::Reread);
        let both = vec![fine, hung];
        assert_eq!(offered(&replies), (both.clone(), 0));
        ask(Ask::Reread);
        assert_eq!(offered(&replies), (both.clone(), 1), "it hangs now");

        ask(Ask::Add(new_source(dir.path())));
        let (added, warnings) = offered(&replies);
        assert_eq!((added.len(), warnings), (3, 1));
        let added = replies.recv_timeout(PATIENCE);
        assert!(matches!(
            added,
            Ok(Msg::SourceAdded(SourceAdded { result: Ok(_), .. }))
        ));
    }

    #[test]
    fn a_folders_repos_are_offered_before_it_is_said_to_be_added_then_read_again() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let (backend, _) = backend_in(dir.path(), agent_core::testing::FakeHost::default());
        let (search, _free) = held_search();
        let (cataloguer, replies, _msgs) = catalogue_of(&backend, search, &["/old"]);
        let new = new_source(dir.path());
        let at = new.folder.path().to_path_buf();
        cataloguer.asks.send(Ask::Reread).expect("sent");
        assert_eq!(offered(&replies), (vec!["/old/repo".into()], 0));
        cataloguer.asks.send(Ask::Add(new)).expect("sent");
        let (repos, _) = offered(&replies);
        assert_eq!(repos, [at.join("api"), "/old/repo".into()]);
        let Ok(Msg::SourceAdded(SourceAdded { result, .. })) = replies.recv_timeout(PATIENCE)
        else {
            panic!("an answer about the folder");
        };
        assert_eq!(result, Ok(SavedEntry::Added));
        assert_eq!(offered(&replies), (vec![at.join("repo")], 0), "the config");
    }

    #[test]
    fn repos_of_a_folder_an_entry_covers_go_under_that_entry() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let folder = new_source(dir.path()).folder;
        let old = RepoRoot::new("/old/repo".into()).expect("absolute");
        let mut searched = vec![crate::fixtures::searched("/old", [old.clone()])];
        put(&mut searched, &folder, &SavedEntry::Covered("/old".into()));
        let api = RepoRoot::new(folder.path().join("api")).expect("absolute");
        assert_eq!(searched, [crate::fixtures::searched("/old", [api, old])]);
    }

    #[test]
    fn a_catalogue_is_sent_again_only_when_it_changed() {
        let world = agent_core::testing::World::new();
        let (backend, _dir) = world.into_backend();
        let (search, _free) = held_search();
        let (cataloguer, replies, msgs) = catalogue_of(&Arc::new(backend), search, &["/old"]);
        drop(msgs);
        cataloguer.asks.send(Ask::Reread).expect("sent");
        offered(&replies);
        cataloguer.asks.send(Ask::Reread).expect("sent");
        drop(cataloguer);
        assert_eq!(std::iter::from_fn(|| replies.recv().ok()).count(), 0);
    }

    #[test]
    fn quitting_right_after_a_folder_was_asked_for_still_saves_it() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let (backend, _) = backend_in(dir.path(), agent_core::testing::FakeHost::default());
        let home = dir.path().canonicalize().expect("exists");
        let (msgs, replies) = mpsc::channel();
        let sources = Sources::default();
        let workers = spawn(Arc::clone(&backend), sources, Some(home), msgs);
        workers.refresh.send(None).expect("sent");
        workers.add_source(new_source(dir.path()));
        drop(replies);
        drop(workers);
        let text = backend.config.text().expect("reads").expect("a file");
        assert_eq!(text, "[repos]\ndirs = [\"~/repos\"]\n");
    }

    #[test]
    fn quitting_keeps_what_was_just_closed_and_a_failure_is_said() {
        let world = agent_core::testing::World::new();
        let journal = world.journal().clone();
        let (backend, _dir) = world.into_backend();
        let backend = Arc::new(backend);
        let (msgs, _replies) = mpsc::channel();
        let workers = spawn(Arc::clone(&backend), Sources::default(), None, msgs);
        let close = Job::CloseGroup(Group::OneOffs);
        workers.jobs.send(close).expect("sent");
        drop(workers);
        let closed = || backend.store.closed_groups().expect("reads");
        assert_eq!(closed(), HashSet::from([Group::OneOffs]));

        let helpcentre = RepoRoot::new("/src/helpcentre".into()).expect("absolute");
        let helpcentre = Group::Repo(helpcentre);
        journal.goes_wrong_after(0, agent_core::testing::Mishap::Fails);
        let (msgs, _) = mpsc::channel();
        let said = run(&backend, Job::OpenGroup(Group::OneOffs), &msgs);
        let Some(Msg::Done(Err(why))) = said else {
            panic!("the failure is answered");
        };
        let why = why.says(&crate::fixtures::fleet(0));
        assert_eq!(why, "couldn't save what is collapsed: /state: a mishap");
        assert_eq!(closed().len(), 1);

        journal.goes_wrong_after(0, agent_core::testing::Mishap::Fails);
        let close = Job::CloseGroup(helpcentre);
        let said = run(&backend, close, &msgs);
        assert!(matches!(said, Some(Msg::Done(Err(_)))), "closing too");
        assert_eq!(closed().len(), 1);
    }

    /// A move of `stats`, which is running, to `ideas`, and what carries it out.
    fn moving() -> (Arc<Backend>, Move, tempfile::TempDir) {
        let world = agent_core::testing::World::new();
        let live = |cwd| agent_core::sessions::SessionStatus::Live { cwd };
        let plan = crate::fixtures::planned_move(&world, "stats", "ideas", live);
        let ticket = crate::fixtures::fleet(1).ticket();
        let (backend, dir) = world.into_backend();
        (Arc::new(backend), Move { plan, ticket }, dir)
    }

    #[test]
    fn a_moved_agent_is_listed_where_it_is_before_it_is_said_to_be_there() {
        let (backend, moving, _dir) = moving();
        let (msgs, replies) = mpsc::channel();
        let snapshots = Snapshots::new(Arc::clone(&backend), msgs.clone());
        carry_out(&backend, &snapshots, moving, &msgs);
        let Ok(Msg::Snapshot(Ok((listed, _)))) = replies.try_recv() else {
            panic!("a snapshot comes first");
        };
        let named = |name: &str| listed.entry(&name.parse().expect("a name")).is_some();
        assert!(named("ideas") && !named("stats"));
        let Ok(Msg::Moved { result: Ok(at), .. }) = replies.recv_timeout(PATIENCE) else {
            panic!("then the move");
        };
        assert!(at.launch.is_ok() && at.repo.path().ends_with("repos/ideas"));
        let Ok(Msg::Started { name, how, .. }) = replies.recv_timeout(PATIENCE) else {
            panic!("then how it got on");
        };
        assert!(how.is_ok() && name.as_str() == "ideas");
    }

    #[test]
    fn a_move_refused_as_it_runs_says_why_after_a_snapshot_with_the_agent_where_it_was() {
        let (backend, moving, _dir) = moving();
        std::fs::create_dir_all(moving.plan.destination().path()).expect("creates");
        let (msgs, replies) = mpsc::channel();
        let snapshots = Snapshots::new(Arc::clone(&backend), msgs.clone());
        carry_out(&backend, &snapshots, moving, &msgs);
        let Ok(Msg::Snapshot(Ok((listed, _)))) = replies.try_recv() else {
            panic!("a snapshot comes first");
        };
        assert!(listed.entry(&"stats".parse().expect("a name")).is_some());
        let answer = replies.try_recv();
        assert!(matches!(answer, Ok(Msg::Moved { result: Err(_), .. })));
        assert!(replies.try_recv().is_err(), "nothing else is answered");
    }

    #[test]
    fn quitting_finishes_a_move() {
        let (backend, moving, _dir) = moving();
        let to = moving.plan.destination().path().to_path_buf();
        let (msgs, replies) = mpsc::channel();
        let workers = spawn(backend, Sources::default(), None, msgs);
        workers.moves.send(moving).expect("sent");
        drop(workers);
        let moved = |msg: Msg| matches!(msg, Msg::Moved { result: Ok(_), .. });
        assert!(replies.try_iter().any(moved) && to.is_dir());
    }

    #[test]
    fn a_removed_agent_is_off_the_list_before_it_is_said_to_be_removed() {
        let world = agent_core::testing::World::new();
        world.own_folder("stats");
        let plan = crate::fixtures::planned_removal(&world, "stats");
        let approved = plan.approve().expect("nothing would be lost");
        let (backend, _dir) = world.into_backend();
        let (msgs, replies) = mpsc::channel();
        let workers = spawn(Arc::new(backend), Sources::default(), None, msgs);
        workers
            .jobs
            .send(Job::Remove(approved, None))
            .expect("sent");
        let mut answers = std::iter::from_fn(|| replies.recv_timeout(PATIENCE).ok())
            .filter(|msg| matches!(msg, Msg::Snapshot(_) | Msg::Removed { .. }));
        let Some(Msg::Snapshot(Ok((listed, _)))) = answers.next() else {
            panic!("a snapshot comes first");
        };
        assert!(listed.entry(&"stats".parse().expect("a name")).is_none());
        assert!(matches!(
            answers.next(),
            Some(Msg::Removed { result: Ok(_), .. })
        ));
    }

    #[test]
    fn a_move_is_planned_only_for_an_agent_with_no_repo_that_is_still_there() {
        let (backend, _, dir) = moving();
        let (msgs, _replies) = mpsc::channel();
        let ticket = crate::fixtures::fleet(1).ticket();
        let plan = |name: &str| Job::PlanMove {
            name: name.parse().expect("a name"),
            to: dir.path().join("elsewhere"),
            ticket,
        };
        let gone = run(&backend, plan("gone"), &msgs);
        assert!(matches!(
            gone,
            Some(Msg::MovePlanned { result: Err(_), .. })
        ));
        let to = dir
            .path()
            .canonicalize()
            .expect("exists")
            .join("repos/ideas");
        let job = Job::PlanMove {
            name: "stats".parse().expect("a name"),
            to,
            ticket,
        };
        let there = run(&backend, job, &msgs);
        assert!(matches!(
            there,
            Some(Msg::MovePlanned { result: Ok(_), .. })
        ));
    }

    #[test]
    fn a_look_gives_each_session_its_places_sorted_or_why_it_could_not_be_asked() {
        let window = |client, session: &str, place| agent_core::sessions::Window {
            client: ClientId::new(client),
            session: session.parse().expect("a name"),
            place,
            handle: agent_core::sessions::WindowHandle::new(client),
        };
        let sighting = |session: &str, windows| Sighting {
            session: session.parse().expect("a name"),
            windows,
        };
        let found = companies(vec![
            sighting(
                "fix",
                Ok(vec![
                    window(3, "fix", Place::Ssh),
                    window(1, "fix", Place::Nvim),
                ]),
            ),
            sighting("other", Ok(vec![window(2, "other", Place::Tmux)])),
            sighting("quiet", Ok(Vec::new())),
            sighting(
                "lost",
                Err(HostError::Io {
                    context: "reaching lost".into(),
                    source: std::io::Error::other("no socket"),
                }),
            ),
        ]);
        let of = |name: &str| found.get(&name.parse::<SessionName>().expect("a name"));
        assert_eq!(
            of("fix"),
            Some(&Ok(Company::of(vec![Place::Nvim, Place::Ssh])))
        );
        assert_eq!(of("other"), Some(&Ok(Company::of(vec![Place::Tmux]))));
        assert_eq!(of("quiet"), Some(&Ok(Company::Alone)));
        assert!(matches!(of("lost"), Some(Err(_))), "never alone");
    }

    /// Asks for one key over and over, so one request is always waiting while
    /// another is answered. `answered` gives the number an answer was asked with.
    fn answers_come_in_order(ask: impl Fn(u64), answered: impl Fn() -> u64) {
        const ANSWERS: u64 = 20_000;
        const ASKS_EACH: u64 = 20;
        let mut newest = None;
        for round in 0..ANSWERS {
            (round * ASKS_EACH..(round + 1) * ASKS_EACH).for_each(&ask);
            let next = Some(answered());
            assert!(next > newest, "{next:?} came after {newest:?}");
            newest = next;
        }
    }

    #[test]
    fn older_git_facts_never_arrive_after_newer_ones() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let (backend, _) = backend_in(dir.path(), agent_core::testing::FakeHost::default());
        let (msgs, replies) = mpsc::channel();
        let inspector = spawn_inspectors(&backend, &msgs);
        let name: SessionName = "fix".parse().expect("a name");
        // Nothing is there, so a read is short enough for a newer one to overtake.
        let gone = Checkout::Main(RepoRoot::new("/gone".into()).expect("absolute"));
        answers_come_in_order(
            |n| inspector.request(name.clone(), (gone.clone(), Some(n), Stacking::default())),
            || match replies.recv_timeout(PATIENCE) {
                Ok(Msg::Inspected { read: Ok(read), .. }) => read.asked_events.expect("a number"),
                _ => panic!("git facts"),
            },
        );
    }

    #[test]
    fn an_older_document_never_arrives_after_a_newer_one() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let (backend, repo) = backend_in(dir.path(), agent_core::testing::FakeHost::default());
        let (msgs, replies) = mpsc::channel();
        let documents = spawn_document_readers(&backend, &msgs);
        let key = |n: u64| {
            Key::Commit(CommitKey {
                name: "fix".parse().expect("a name"),
                commit: agent_core::testing::commit("a1", &n.to_string()),
            })
        };
        answers_come_in_order(
            |n| {
                let read = (Checkout::Main(repo.clone()), key(n), Vec::new());
                documents.request(key(n).slot(), read);
            },
            || match replies.recv_timeout(PATIENCE) {
                Ok(Msg::Document {
                    key: Key::Commit(commit),
                    ..
                }) => commit.commit.subject.parse().expect("a number"),
                _ => panic!("a document"),
            },
        );
    }

    #[test]
    fn a_folder_of_a_range_is_read_from_that_range_and_not_the_checkout() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let (backend, repo) = backend_in(dir.path(), agent_core::testing::FakeHost::default());
        let (msgs, replies) = mpsc::channel();
        let documents = spawn_document_readers(&backend, &msgs);
        let sha = agent_core::testing::sha("a1");
        let key = Key::Folder(crate::document::FolderKey {
            name: "fix".parse().expect("a name"),
            path: "src".into(),
            files: vec![crate::fixtures::modified("src/key.rs")],
            of: DiffOf::Range {
                repo: repo.clone(),
                read: ReadRange::found(DiffRange::Commit(sha.clone())),
                tips: Tips::default(),
            },
        });
        documents.request(key.slot(), (Checkout::Main(repo), key, Vec::new()));
        let Ok(Msg::Document {
            result: Ok(Doc::Folder(docs)),
            ..
        }) = replies.recv_timeout(PATIENCE)
        else {
            panic!("a folder");
        };
        let lines = vec![sha.to_string()];
        assert_eq!(docs.files[0].diff, Ok(FileDiff::Text { lines, more: 0 }));
    }

    #[test]
    fn a_key_being_served_is_passed_over_for_a_younger_one() {
        let (msgs, _replies) = mpsc::channel();
        let (began, serving) = mpsc::channel();
        let (release, gate) = mpsc::channel::<()>();
        let gate = Mutex::new(gate);
        let two = NonZeroUsize::MIN.saturating_add(1);
        let queue = serve(two, &msgs, move |key: &&str, n| {
            began.send((*key, n)).expect("sent");
            if n == 1 {
                let _ = gate.lock().expect("a lock").recv_timeout(PATIENCE);
            }
            Vec::new()
        });
        let next = || serving.recv_timeout(PATIENCE).expect("a request is served");
        queue.request("a", 1);
        assert_eq!(next(), ("a", 1));
        queue.request("a", 2);
        queue.request("b", 3);
        assert_eq!(next(), ("b", 3));
        release.send(()).expect("released");
        assert_eq!(next(), ("a", 2));
    }

    #[test]
    fn at_most_one_name_is_asked_for_at_a_time_and_only_the_latest_waiting_prompt_is() {
        let (msgs, replies) = mpsc::channel();
        let (started, running) = mpsc::channel::<u64>();
        let (release, gate) = mpsc::channel::<()>();
        let gate = Mutex::new(gate);
        let asking = Arc::new(AtomicUsize::new(0));
        let most = Arc::new(AtomicUsize::new(0));
        let namer = {
            let (asking, most) = (Arc::clone(&asking), Arc::clone(&most));
            spawn_namer(
                move |prompt, _| {
                    let now = asking.fetch_add(1, Ordering::SeqCst) + 1;
                    most.fetch_max(now, Ordering::SeqCst);
                    let _ = started.send(prompt.as_str().len() as u64);
                    gate.lock()
                        .expect("gate lock")
                        .recv_timeout(PATIENCE)
                        .expect("released");
                    asking.fetch_sub(1, Ordering::SeqCst);
                    None
                },
                &msgs,
            )
        };
        let harness: HarnessId = "claude".parse().expect("parses");
        let ask = |edit: PromptEdit, text: &str| {
            namer.request((), (text.parse().expect("a prompt"), harness.clone(), edit));
        };

        let (first, second, third) = {
            let first = PromptEdit::default().next();
            (first, first.next(), first.next().next())
        };
        ask(first, "first");
        running.recv_timeout(PATIENCE).expect("the first is asked");
        ask(second, "second one");
        ask(third, "third one here");
        {
            let queue = namer.queue.lock().expect("queue");
            assert!(
                queue.serving.contains(&()),
                "so no thread can take another while one is in flight"
            );
        }

        release.send(()).expect("open");
        assert_eq!(
            running.recv_timeout(PATIENCE).expect("the latest is asked"),
            "third one here".len() as u64,
            "the prompt that was replaced is never asked"
        );
        release.send(()).expect("open");

        let edits: Vec<PromptEdit> = (0..2)
            .map(|_| match replies.recv_timeout(PATIENCE).expect("replies") {
                Msg::NameSuggested { edit, .. } => edit,
                _ => panic!("a name was expected"),
            })
            .collect();
        assert_eq!(edits, [first, third]);
        assert_eq!(most.load(Ordering::SeqCst), 1, "never two at once");
    }
}
