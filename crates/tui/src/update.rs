use agent_core::brand::says;
use std::collections::{BTreeSet, HashMap, HashSet, hash_map};
use std::ffi::OsString;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use agent_core::actions::{Action, CommandLine, Context, EventName, Invocation};
use agent_core::activity::{
    Activity, AgentId, Hold, InConversation, Standing, State, TranscriptRef,
};
use agent_core::branches::{LocalBranch, RepoRefs};
use agent_core::changes::{Edit, FileState, RangeFiles};
use agent_core::config::{KeyField, SavedEntry};
use agent_core::discover::{RepoFolder, Searched, SourceKind};
use agent_core::model::{
    Checkout, Entry, EntryState, Head, Repo, RepoKey, Snapshot, Startable, Unremovable,
};
use agent_core::names::{
    BranchName, CarriageReturn, HarnessId, InvalidPrompt, ModelName, Prompt, PullRequest,
    SessionName, WebLink, clean,
};
use agent_core::ops::{
    Approved, BackgroundFate, BranchChoices, Deletes, Reached, RemovalPlan, StartFailed, SwitchTo,
};
use agent_core::paths::{AgentWorktree, RepoRoot};
use agent_core::ports::Listing;
use agent_core::pulls::{CheckState, Heard, PullChecks, Unlisted};
use agent_core::revision::{Commit, DiffRange};
use agent_core::sessions::{ClientId, Observation};
use agent_core::several::Several;
use agent_core::tenancy::SessionFate;
use agent_core::transcript::{ActivityDetail, Log, Probe, ReadTo, TitleRead, TranscriptStamp};
use agent_term::{CellPos, encode_key, encode_mouse};
use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Position;

use crate::branches::{BranchRow, Unbased, Work};
use crate::cause::Cause;
use crate::document::{DiffKey, Doc, Documents, FolderKey, Hover, Key};
use crate::folders::{FieldPress, FolderRead, NoFolders, choosing, stepped};
use crate::in_flight::Underway;
use crate::keymap::{CursorKey, Situation};
use crate::log::{EntryKey, Nav};
use crate::model::{
    ActivityRow, Answer, Areas, Arrival, Blocked, ChangesAt, ChangesDrill, ChangesList, ChangesTab,
    CheckHealth, Checked, ChecksLoad, CommentDraft, Company, Confirm, Cursor, DirCheck, Direction,
    Drawn, Edge, Enter, Entering, Errand, Field, FirstField, FirstLine, Focus, Fold, Follow,
    FormKind, HarnessPicker, HeadLookup, HelpState, INFO_TTL, Inspected, Inspection, Landing,
    Launchable, Listed, ListedAs, LogKey, Look, Mention, Missing, Mode, Model, Moment, NamingState,
    Need, NewAgent, Overlay, Pane, Panel, Peek, Phase, Planning, PromptEdit, Reach, Recipient,
    RefsLoad, RefsNews, Reply, ReplyTo, RepoInput, RepoRows, Screen, Stacking, StatusKind,
    Submission, SwitchStep, TerminalFocus, Ticket, Tips, Unreachable, View, WARNING_TTL, Watch,
    WatchView, WorkRoom, Written, elsewhere_banner, fuzzy_match, match_rank, repo_matches,
    unlisted,
};
pub(crate) use marks::{Untypeable, untypeable};

use crate::picker::{Adding, At, Is, RepoPicker, count_of};
use crate::switcher::{self, PULLS_REFRESH, PULLS_STALE_ON_OPEN, PullAsk, SwitchRow, Switcher};
use crate::touched::Baseline;
use crate::track::{
    CommitsRead, Compose, Content, Found, ImagePaste, Probed, RangeRead, Seen, Starting,
    TitleReading, Titled,
};
use crate::tree::ChangesView;
use crate::typed::{Choice, Columns, Line, Message, ctrl};
use crate::view::display_path;
use crate::worker::{
    Arrived, Gone, ImageError, Job, Making, Move, Msg, NewSource, Outcome, OutputRead,
    OutputRequest, ScrollbackRead, SendError, Sightings, SourceAdded,
};

mod deleting;
mod marks;
mod moving;
mod no_repo;
mod restart;
mod switching;

/// How long the pane shows a finished agent, terminal focused, before it
/// counts as seen.
const SEEN_AFTER: Duration = Duration::from_secs(3);
/// At most one bell this often.
const BELL_EVERY: Duration = Duration::from_secs(10);
/// An activity this long rings when it finishes. Shorter ones you were probably
/// watching.
const LONG_TURN: Duration = Duration::from_secs(30);
/// An agent's git facts refresh on its activity, at most this often.
const REINSPECT_AFTER: Duration = Duration::from_secs(3);
/// And this often whatever it does.
const SLOW_REFRESH: Duration = Duration::from_secs(30);
/// Rows `J` and `K` scroll the main view by.
const SCROLL: isize = 2;
/// Lines an agent's own scrolling moves per wheel notch.
const WHEEL_LINES: usize = 3;

/// What `$EDITOR` opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Open {
    /// A checkout, as the editor's working directory.
    Checkout(PathBuf),
    /// A file, relative to the checkout the editor runs in.
    File { root: PathBuf, file: PathBuf },
    /// A file at a line.
    At {
        root: PathBuf,
        file: PathBuf,
        line: NonZeroUsize,
    },
    /// A document written to a temporary file, opened at `line`.
    Transcript {
        root: PathBuf,
        name: String,
        text: String,
        line: NonZeroUsize,
        kind: Document,
    },
}

/// What a temporary document is, which the editor reads from its extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Document {
    Markdown,
    Text,
}

impl Document {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Markdown => ".md",
            Self::Text => ".txt",
        }
    }
}

impl Open {
    /// The directory the editor runs in.
    pub fn dir(&self) -> &Path {
        match self {
            Self::Checkout(dir) => dir,
            Self::File { root, .. } | Self::At { root, .. } | Self::Transcript { root, .. } => root,
        }
    }
}

/// What a new connection starts that needs no terminal.
pub enum Background {
    Job(Job),
    Look(Look),
}

pub enum Effect {
    Job(Job),
    /// Hand restarts to the restart thread, which runs them in order.
    Restart(Vec<agent_core::ops::Restart>),
    /// Hand it to the thread that makes agents with no repo.
    Make(Making),
    /// Hand it to the thread that moves agents to a new repo.
    Move(Move),
    /// Read git facts about an agent's checkout.
    Inspect {
        name: SessionName,
        checkout: Checkout,
        /// How many events the agent has reported.
        events: Option<u64>,
        stacking: Stacking,
    },
    /// Read a diff or a branch log in a checkout.
    ReadDocument {
        key: Key,
        checkout: Checkout,
        /// Diffs already read, for a folder's to take.
        reuse: Vec<(PathBuf, agent_core::changes::FileDiff)>,
    },
    /// Read what a subagent of an agent working in `workdir` has done.
    ReadSubagent {
        name: SessionName,
        id: AgentId,
        workdir: PathBuf,
    },
    /// Read the current activity of an agent working in `workdir`.
    ReadActivity {
        name: SessionName,
        workdir: PathBuf,
    },
    /// Read what the background command `id` of an agent working in `workdir`
    /// has printed. The answer carries `ticket`.
    ReadCommandOutput(OutputRequest),
    /// Read the transcript at `at` for what it says of the activity
    /// `standing` proves.
    ProbeTranscript {
        name: SessionName,
        at: TranscriptRef,
        standing: Standing,
        /// The file as the last read found it, so nothing is read while it is
        /// unchanged.
        seen: Option<TranscriptStamp>,
    },
    /// Read the conversation at `at` past `from` for its title.
    ReadTitle {
        name: SessionName,
        at: TranscriptRef,
        from: Option<ReadTo>,
    },
    /// Attach to an existing session (resurrecting it if it exited).
    Attach {
        name: SessionName,
        ticket: Ticket,
    },
    /// Look for the windows showing any session, off the UI thread.
    CheckElsewhere(Look),
    /// Show a session read-only at the size it was found to have.
    Observe {
        observation: Observation,
        ticket: Ticket,
    },
    Connect {
        shown: Arrived,
        ticket: Ticket,
    },
    /// Ask the harness's model to name the form's prompt.
    SuggestName {
        prompt: Prompt,
        harness: agent_core::names::HarnessId,
        edit: PromptEdit,
    },
    /// Ask for the pull requests of a repo's branches.
    ListPullRequests(PullAsk),
    /// Read a repo's branches and which is its trunk.
    ReadRepoRefs(RepoRoot),
    /// Read individual CI checks for a pull request.
    ReadPullChecks {
        repo: RepoRoot,
        pr: PullRequest,
        listed: ListedAs,
    },
    /// Read committed file changes in a ref range or single commit for an agent.
    ReadRangeChanges {
        name: SessionName,
        repo: RepoRoot,
        range: DiffRange,
        tips: Tips,
    },
    /// Open a URL in the user's browser off the UI thread.
    OpenUrl(WebLink),
    ReadFolders(FolderRead),
    /// Say what is at a path typed in the repo picker.
    LookAt(PathBuf),
    /// Save a folder of repos in the config.
    AddSource(NewSource),
    /// Ask GitHub which branch the form's or the switcher's linked pull
    /// request is from.
    LookUpBranch {
        pr: PullRequest,
        ticket: Ticket,
    },
    /// Suspend the TUI and open `$EDITOR`.
    Edit(Open),
    /// Suspend the TUI and edit the new-agent task in `$EDITOR`.
    EditTask(String),
    /// Suspend the TUI and edit the message written for `to` in `$EDITOR`.
    EditMessage {
        to: Recipient,
        text: String,
    },
    Quit,
    /// Type bytes into `to`'s terminal, if it is still the connected one.
    Pty {
        to: SessionName,
        bytes: Vec<u8>,
    },
    /// Ring the terminal's bell.
    Bell,
    /// Put text on the clipboard through the terminal (OSC 52).
    Copy(String),
    /// Ask the terminal the TUI runs in to set a user variable.
    TerminalEvent {
        name: EventName,
        value: OsString,
    },
    /// Suspend the TUI and run an action's command in its terminal.
    Interactive {
        label: String,
        launch: CommandLine,
    },
}

/// The selected agent's checkout.
fn selected_root(m: &Model) -> Option<PathBuf> {
    m.selected_entry()?.path().map(Path::to_path_buf)
}

fn own_client(m: &Model) -> Option<ClientId> {
    m.pane.connection().map(|c| c.id)
}

pub fn update(m: &mut Model, msg: Msg) -> Vec<Effect> {
    let effects = step(m, msg);
    if let Overlay::Picker(picker) = &mut m.overlay {
        picker.follow(&m.start_dir, m.home.as_deref(), m.clock.mono());
    }
    choose_first_match(m);
    forget_unlisted(m);
    settle(m);
    effects
}

/// Chooses for a field that takes a repo and has nothing chosen. What it has stays when a
/// better match is found later, so `⏎` takes what the user saw.
fn choose_first_match(m: &mut Model) {
    m.overlay = match std::mem::replace(&mut m.overlay, Overlay::None) {
        Overlay::Move(mut open) => {
            open.choose_first(m);
            Overlay::Move(open)
        }
        other => other,
    };
    let first = match &m.overlay {
        Overlay::Picker(picker) if picker.field.chosen().is_none() => {
            picks(m, picker).iter().find_map(Pick::repo).cloned()
        }
        Overlay::New(form) if m.derive(form).repo_input == RepoInput::Search(None) => {
            let matches = repo_matches(m.snapshot(), m.catalogue(), form.repo.text().trim());
            matches.into_iter().next()
        }
        _ => None,
    };
    let field = match &mut m.overlay {
        Overlay::Picker(picker) => &mut picker.field,
        Overlay::New(form) => &mut form.repo,
        _ => return,
    };
    if let Some(repo) = first {
        field.choose(repo);
    }
}

fn step(m: &mut Model, msg: Msg) -> Vec<Effect> {
    match msg {
        Msg::Key(key) if key.kind == KeyEventKind::Release => Vec::new(),
        Msg::Key(key) => {
            if m.status
                .as_ref()
                .is_some_and(|s| s.kind == StatusKind::Error)
            {
                m.status = None;
            }
            on_key(m, key)
        }
        Msg::Mouse(mouse) => on_mouse(m, mouse),
        Msg::Paste(text) => on_paste(m, &text),
        Msg::Resize => Vec::new(),
        Msg::Snapshot(Ok((snapshot, warnings))) => {
            on_snapshot(m, snapshot, warnings);
            Vec::new()
        }
        Msg::Snapshot(Err(e)) | Msg::Done(Err(e)) => {
            m.failed(&e);
            Vec::new()
        }
        Msg::RemovalPlanned { ticket, result } => on_removal_planned(m, ticket, result),
        Msg::BranchesListed(listed) => deleting::on_listed(m, listed),
        Msg::RestartPlanned { ticket, result } => restart::on_restart_planned(m, ticket, result),
        Msg::SwitchPlanned { ticket, result } => switching::on_planned(m, ticket, result),
        Msg::FleetPlanned { ticket, result } => restart::on_fleet_planned(m, ticket, result),
        Msg::Restarted { name, finish } => restart::on_restarted(m, &name, finish),
        Msg::Launched { ticket, result } => on_launched(m, ticket, result),
        Msg::MadeNotStarted {
            ticket,
            worktree,
            why,
        } => on_made_not_started(m, ticket, worktree, why),
        Msg::Made { ticket, result } => no_repo::on_made(m, ticket, result),
        Msg::MovePlanned { ticket, result } => moving::on_planned(m, ticket, result),
        Msg::Moved { ticket, result } => moving::on_moved(m, ticket, result),
        Msg::Started { name, ticket, how } => on_started(m, &name, ticket, how),
        Msg::Observed { ticket, result } => on_observed(m, ticket, result),
        Msg::Removed { name, result } => on_removed(m, &name, result),
        Msg::Done(Ok(outcome)) => {
            report(m, outcome);
            Vec::new()
        }
        Msg::ScrollbackRead(read) => on_scrollback_read(m, read),
        Msg::Sent { to, ticket, result } => {
            on_sent(m, &to, ticket, result);
            Vec::new()
        }
        Msg::ImagePasted { to, result } => {
            on_image_pasted(m, &to, result);
            Vec::new()
        }
        Msg::Activities(activities) => on_activities(m, activities),
        Msg::Catalogue { searched, warnings } => on_catalogue(m, searched, warnings),
        Msg::ClosedElsewhere { name, closed } => on_closed_elsewhere(m, &name, closed),
        Msg::DirChecked { path, found } => on_dir_checked(m, path, found),
        Msg::FoldersRead { text, found } => on_folders_read(m, text, found),
        Msg::LookedAt { path, kind } => on_looked_at(m, &path, kind),
        Msg::SourceAdded(added) => on_source_added(m, added),
        Msg::HarnessesDetected { ticket, installed } => on_harnesses_detected(m, ticket, installed),
        Msg::HandoffEstimated { ticket, preview } => {
            on_handoff_estimated(m, ticket, preview);
            Vec::new()
        }
        Msg::DefaultHarnessSet { ticket, result } => on_default_harness_set(m, ticket, result),
        Msg::NameSuggested { edit, name } => in_form(m, |form| form.model_named(edit, name)),
        Msg::PullRequestBranch { ticket, result } => on_pull_request_branch(m, ticket, result),
        Msg::PullRequests { repo, heard } => on_pull_requests(m, &repo, heard),
        Msg::RepoRefs { repo, result } => no_effect(|| on_repo_refs(m, &repo, result)),
        Msg::LinkOpened { link, result } => no_effect(|| on_link_opened(m, &link, result)),
        Msg::PullChecks { pr, listed, result } => {
            no_effect(|| on_pull_checks(m, &pr, listed, result))
        }
        Msg::RangeChanges {
            name,
            range,
            tips,
            result,
        } => no_effect(|| on_range_changes(m, &name, &range, tips, result)),
        Msg::Elsewhere { ticket, found } => on_elsewhere(m, ticket, found),
        Msg::Focus(focus) => on_focus(m, focus),
        Msg::Inspected {
            name,
            stacking,
            read,
            created,
        } => on_inspected(m, &name, &stacking, read, created),
        Msg::Document { key, result } => no_effect(|| on_document(m, key, result)),
        Msg::Activity { name, detail } => no_effect(|| on_activity(m, &name, detail)),
        Msg::CommandOutput(read) => no_effect(|| on_command_output(m, read)),
        Msg::Probed {
            name,
            standing,
            result,
        } => no_effect(|| on_probed(m, &name, &standing, result)),
        Msg::TitleRead { name, at, result } => no_effect(|| on_title_read(m, &name, &at, result)),
        Msg::Subagent { name, id, detail } => no_effect(|| on_subagent(m, &name, &id, detail)),
    }
}

fn no_effect(f: impl FnOnce()) -> Vec<Effect> {
    f();
    Vec::new()
}

fn on_subagent(
    m: &mut Model,
    name: &SessionName,
    id: &AgentId,
    detail: Result<Option<Log>, Cause>,
) {
    let tracked = m.agents.get_mut(name);
    if let Some(watched) = tracked.and_then(|t| t.subagents.get_mut(id)) {
        watched.watch.log = Some(detail);
    }
}

fn on_focus(m: &mut Model, focus: TerminalFocus) -> Vec<Effect> {
    m.terminal = focus;
    Vec::new()
}

/// The commits of a branch are kept for [3] too, whichever asked.
fn on_document(m: &mut Model, key: Key, result: Result<Doc, Cause>) {
    let at = m.clock.mono();
    m.docs.loaded(&key, result.clone(), at);
    let found = match result {
        Ok(Doc::Branch(log)) => Ok(log.commits),
        Ok(Doc::Diff(_) | Doc::Folder(_)) => return,
        Err(why) => Err(why),
    };
    let Some(of) = key.commits_of() else {
        return;
    };
    if let Some(tracked) = m.agents.get_mut(key.name()) {
        CommitsRead::answer(&mut tracked.commits, of, key, at, found);
    }
}

/// Git facts about an agent's checkout were read, unless it is no longer
/// asked about. Those asked for before what it is stacked on changed are
/// dropped, since a newer ask is on its way. The branches it made are kept
/// when they couldn't be read, which is said once, unless [3] says the
/// checkout couldn't be read at all.
fn on_inspected(
    m: &mut Model,
    name: &SessionName,
    stacking: &Stacking,
    read: Result<Inspected, Cause>,
    created: Result<Vec<BranchName>, Cause>,
) -> Vec<Effect> {
    let Some(asked) = m.tracked(name).and_then(|t| t.inspection.as_ref()) else {
        return Vec::new();
    };
    let readable = read.is_ok();
    if *stacking == asked.stacking {
        m.set_facts(name, read);
    }
    match created {
        Ok(created) => {
            let tracked = m.track(name);
            tracked.created_branches = created;
            tracked.created_trouble = None;
        }
        Err(why) if readable && m.track(name).created_trouble.as_ref() != Some(&why) => {
            m.error(format!(
                "reading the branches made by {}: {}",
                m.called(name),
                why.first_line(m)
            ));
            m.track(name).created_trouble = Some(why);
        }
        Err(_) => {}
    }
    Vec::new()
}

/// An agent's activity was read. A new prompt starts the cursor over.
fn on_activity(m: &mut Model, name: &SessionName, detail: Result<Option<ActivityDetail>, Cause>) {
    let Some(tracked) = m.agents.get_mut(name) else {
        return;
    };
    let watch = &mut tracked.activity_view;
    if let (Some(Ok(Some(old))), Ok(Some(new))) = (&watch.watch.log, &detail)
        && old.mark != new.mark
    {
        watch.watch.nav = Nav::default();
    }
    watch.watch.log = Some(detail);
}

/// What a background command printed was read. A failure is told once, until
/// a read succeeds again, and a paused document keeps its place in the text.
fn on_command_output(m: &mut Model, read: OutputRead) {
    let OutputRead {
        name,
        id,
        ticket,
        result,
    } = read;
    let moment = m.clock;
    let Some(heard) = m
        .agents
        .get_mut(&name)
        .and_then(|tracked| tracked.command_outputs.get_mut(&id))
        .and_then(|watch| watch.hear(ticket, result, moment))
    else {
        return;
    };
    let shown = matches!(m.hover(), Some(crate::document::Hover::Command(on, task)) if on == name && task == id);
    if shown && m.docs.paused() {
        m.docs.scroll = heard.moved.scroll(m.docs.scroll);
    }
    if let Some(cause) = heard.new_failure {
        let why = cause.first_line(m);
        m.error(format!("couldn't read a command's output · {why}"));
    }
}

/// A read of `name`'s transcript was answered. What it found is already
/// recorded by the worker, and arrives as the activity changing. The file's
/// stamp is kept for the proof it was read under, and a failure is told once
/// and then read again whole.
fn on_probed(m: &mut Model, name: &SessionName, standing: &Standing, result: Result<Probe, Cause>) {
    let Some(probed) = m
        .agents
        .get_mut(name)
        .and_then(|t| t.probed.as_mut())
        .filter(|p| p.standing == *standing)
    else {
        return;
    };
    let told = probed.found == Found::Failed;
    let found = match result {
        Ok(
            Probe::Going(stamp)
            | Probe::Interrupted(stamp, _)
            | Probe::Calls(stamp, _)
            | Probe::Older(stamp),
        ) => Found::Stamp(stamp),
        Ok(Probe::Unchanged) => return,
        Ok(Probe::NoTranscript) => Found::NoTranscript,
        Err(why) => {
            if !told {
                let called = m.called(name);
                let why = why.says(m);
                m.error(format!("couldn't read {called}'s transcript: {why}"));
            }
            Found::Failed
        }
    };
    if let Some(probed) = m.agents.get_mut(name).and_then(|t| t.probed.as_mut()) {
        probed.found = found;
    }
}

/// Asks for a read of every live agent's transcript that is
/// [`probeable`](Activity::probeable). An agent is read again every
/// [`PROBE_EVERY`], and nothing is read while its file is unchanged.
fn probe_transcripts(m: &mut Model) -> Vec<Effect> {
    let Some(snapshot) = m.snapshot() else {
        return Vec::new();
    };
    let now = m.clock.mono();
    let due: Vec<(SessionName, TranscriptRef, Standing)> = snapshot
        .entries()
        .filter(|(_, e)| matches!(e.state(), EntryState::Live))
        .filter_map(|(_, entry)| {
            let name = entry.name();
            let (transcript, standing) = m.activity(name)?.probeable()?;
            let last = m.tracked(name).and_then(|t| t.probed.as_ref());
            Probed::due(last, &standing, now).then(|| (name.clone(), transcript.clone(), standing))
        })
        .collect();
    due.into_iter()
        .map(|(name, at, standing)| {
            let tracked = m.track(&name);
            let (probed, seen) = Probed::asked(tracked.probed.take(), standing.clone(), now);
            tracked.probed = Some(probed);
            Effect::ProbeTranscript {
                name,
                at,
                standing,
                seen,
            }
        })
        .collect()
}

/// A conversation was read for its title. One found is kept already, and shows
/// with the next snapshot.
fn on_title_read(
    m: &mut Model,
    name: &SessionName,
    at: &TranscriptRef,
    result: Result<Option<TitleRead>, Cause>,
) {
    let when = m.clock.mono();
    let Some(titled) = m.agents.get_mut(name).and_then(|t| t.titled.as_mut()) else {
        return;
    };
    let asked = match titled.reading {
        TitleReading::Asked(presence) if titled.at == *at => presence,
        _ => return,
    };
    match result {
        Ok(read) => {
            let (newest, to) = read.map_or((None, None), |read| (read.newest, Some(read.to)));
            titled.title = newest.or(titled.title.take());
            titled.reading = TitleReading::Read { to, when, asked };
        }
        Err(why) => {
            titled.reading = TitleReading::Failed;
            let called = m.called(name);
            let why = why.says(m);
            m.error(format!("couldn't read {called}'s title: {why}"));
        }
    }
}

/// Asks for a read of the conversation of each agent that shows its title and
/// may have one not read yet.
fn read_titles(m: &mut Model) -> Vec<Effect> {
    let Some(snapshot) = m.snapshot() else {
        return Vec::new();
    };
    let now = m.clock.mono();
    let due: Vec<_> = snapshot
        .entries()
        .map(|(_, entry)| entry)
        .filter(|entry| entry.shows_its_title())
        .filter_map(|entry| {
            let name = entry.name();
            let InConversation { current, title, .. } = m.activity(name)?.current.as_ref()?;
            let at = &current.at;
            let presence = entry.presence();
            let last = m.tracked(name).and_then(|t| t.titled.as_ref());
            let last = last.filter(|last| last.at == *at);
            let from = last.and_then(|last| last.read_to(title.as_ref())).cloned();
            last.is_none_or(|last| last.due(presence, now))
                .then(|| (name.clone(), at.clone(), title.clone(), presence, from))
        })
        .collect();
    due.into_iter()
        .map(|(name, at, title, presence, from)| {
            m.track(&name).titled = Some(Titled {
                at: at.clone(),
                title,
                reading: TitleReading::Asked(presence),
            });
            Effect::ReadTitle { name, at, from }
        })
        .collect()
}

/// A paste as the terminal wants it, with its text already cleaned.
fn paste_bytes(text: &str, modes: agent_term::Modes) -> Vec<u8> {
    if modes.bracketed_paste {
        format!("\x1b[200~{text}\x1b[201~").into_bytes()
    } else {
        text.as_bytes().to_vec()
    }
}

fn on_paste(m: &mut Model, text: &str) -> Vec<Effect> {
    match &mut m.overlay {
        Overlay::New(_) => {
            edit_form(m, |form| match form.focus {
                Field::Task => form.task.push_str(&pasted_text(text)),
                Field::Name => {
                    let named: String = pasted_text(text).chars().map(in_name).collect();
                    form.name.paste(&named);
                }
                Field::Repo => form.repo.paste(text),
                Field::Harness => form.harness.paste(text),
            });
        }
        Overlay::Talk(to) => {
            let to = to.clone();
            write(m, &to, |typed, _| typed.insert_str(&pasted_text(text)));
        }
        Overlay::Comment(CommentDraft { text: typed, .. }) => {
            typed.insert_str(&pasted_text(text));
        }
        Overlay::Broadcast(_) => marks::paste(m, &pasted_text(text)),
        Overlay::None => {
            stop_waiting(m);
            if let Some(forwarded) = forward_paste(m, text) {
                return forwarded;
            }
            paste_in_nav(m, text);
        }
        Overlay::Switcher(switcher) => switcher.query.paste(text),
        Overlay::Move(moving) => moving.paste(text),
        Overlay::Picker(picker) => picker.field.paste(text),
        Overlay::HarnessPicker(
            HarnessPicker::NewNoRepo(field)
            | HarnessPicker::SwitchAgent {
                step: SwitchStep::ChooseHarness(field),
                ..
            },
        ) => field.paste(text),
        Overlay::HarnessPicker(HarnessPicker::SwitchAgent {
            step: SwitchStep::ChooseModel { model, .. },
            ..
        }) => {
            model.paste(text);
        }
        Overlay::Help(help) => {
            if help.filter.paste(text) {
                help.typing = true;
                help.selected = 0;
            }
        }
        Overlay::Confirm(_)
        | Overlay::Actions(_)
        | Overlay::Planning { .. }
        | Overlay::Deleting
        | Overlay::Gathering(_) => {
            m.info("paste not taken: Esc closes this first");
        }
    }
    Vec::new()
}

/// A paste for the agent being typed into, if one is.
fn forward_paste(m: &Model, text: &str) -> Option<Vec<Effect>> {
    let c = m.pane.connection().filter(|c| c.mode == Mode::Agent)?;
    // Control characters other than newlines and tabs could end a bracketed
    // paste early and run the rest as keystrokes.
    let text = clean(text, CarriageReturn::Keep, None);
    Some(vec![Effect::Pty {
        to: c.name.clone(),
        bytes: paste_bytes(&text, c.term.modes()),
    }])
}

/// Pasted text as the message box takes it: terminal escape sequences gone
/// whole, other controls dropped, newlines normalised.
fn pasted_text(text: &str) -> String {
    clean(
        &agent_term::strip_escapes(text),
        CarriageReturn::Newline,
        None,
    )
}

/// Changes what is written for `to`, with the box's columns, and keeps the
/// caret in view. `None` when nothing is there to edit.
fn write(
    m: &mut Model,
    to: &Recipient,
    change: impl FnOnce(&mut Message, Option<Columns>),
) -> Option<()> {
    let room = crate::view::talk_room(m.size);
    let change = |text: &mut Message| {
        let changed = text.changed_by(|text| change(text, room.map(|r| r.columns)));
        if let Some(room) = room {
            text.reveal(room);
        }
        changed
    };
    match to {
        Recipient::Agent(name) => match m.tracked_mut(name)?.compose.as_mut()? {
            Compose::Editing(content) => content.edit(change),
            Compose::Sending { .. } => return None,
        },
        Recipient::NoRepo => match &mut m.errand {
            Errand::Editing { text, failed, .. } => {
                if change(text) {
                    *failed = None;
                }
            }
            Errand::Starting { .. } => return None,
        },
    }
    Some(())
}

/// A paste in NAV opens the box of the agent `s` would, with the paste in
/// it and nothing sent, or says why it can't. A held agent's box opens as it
/// does for `s`, with the reason in its title.
fn paste_in_nav(m: &mut Model, text: &str) {
    let pasted = pasted_text(text);
    if pasted.is_empty() {
        return;
    }
    let Some(name) = talk_target(m) else {
        return m.info(says("select an agent to paste into"));
    };
    match open_talk(m, &name, None) {
        None => {}
        Some(Opened::Editing) => {
            write(m, &Recipient::Agent(name), |typed, _| {
                typed.insert_str(&pasted);
            });
        }
        Some(Opened::Sending) => {
            m.overlay = Overlay::None;
            let called = m.called(&name);
            m.info(format!("paste not taken: still sending to {called}"));
        }
    }
}

/// The agent `s` messages: the peek's, else the selected one.
fn talk_target(m: &Model) -> Option<SessionName> {
    m.peek_name()
        .cloned()
        .or_else(|| m.selected_entry().map(|e| e.name().clone()))
}

/// "first (+n more{hint})": a warning list as one status line.
fn first_warning(warnings: &[String], hint: &str) -> String {
    match warnings {
        [] => String::new(),
        [only] => only.clone(),
        [first, rest @ ..] => format!("{first} (+{} more{hint})", rest.len()),
    }
}

/// Whether the overlay is still waiting on the plan `ticket` asked for, of
/// the kind `wanted` picks.
fn waiting_on(m: &Model, ticket: Ticket, wanted: fn(&Planning) -> bool) -> bool {
    matches!(&m.overlay, Overlay::Planning { ticket: t, planning } if *t == ticket && wanted(planning))
}

fn on_removal_planned(
    m: &mut Model,
    ticket: Ticket,
    result: Result<RemovalPlan, Cause>,
) -> Vec<Effect> {
    if marks::awaits_removal(m, ticket) {
        return marks::on_removal_planned(m, ticket, result);
    }
    if !waiting_on(m, ticket, |p| matches!(p, Planning::Removal(_))) {
        return Vec::new();
    }
    let plan = match result {
        Ok(plan) => plan,
        Err(e) => {
            m.overlay = Overlay::None;
            m.failed(&e);
            return Vec::new();
        }
    };
    if let Some(repo) = deleting::repo_of_main(m, &plan.name()) {
        let removal = Some(Box::new(plan));
        return deleting::list(repo, removal, ticket);
    }
    m.overlay = Overlay::Confirm(Confirm::Remove(plan.into()));
    Vec::new()
}

/// Hands a worker's answer to the new-agent form, if it is still open.
fn in_form(m: &mut Model, answer: impl FnOnce(&mut NewAgent)) -> Vec<Effect> {
    if let Overlay::New(form) = &mut m.overlay {
        answer(form);
    }
    Vec::new()
}

fn on_snapshot(m: &mut Model, snapshot: Snapshot, warnings: Vec<String>) {
    m.load(snapshot);
    m.hold_activity_row();
    forget_gone(m);
    if let Some(snapshot) = m.snapshot() {
        let roots: HashSet<RepoRoot> = snapshot
            .repos()
            .iter()
            .filter_map(|r| r.key().root().cloned())
            .collect();
        m.pulls.retain(&roots);
        m.repo_refs.retain(|r, _| roots.contains(r));
        m.pull_checks.retain(|pr, _| {
            m.pulls
                .find(pr)
                .is_some_and(|(_, found)| found.state.is_open())
        });
    }
    if !warnings.is_empty() && warnings != m.last_warnings {
        let line = first_warning(
            &warnings,
            &format!(" in `{} ls`", agent_core::command::name()),
        );
        m.error(format!("discovery: {line}"));
    }
    m.last_warnings = warnings;
}

fn on_catalogue(m: &mut Model, searched: Vec<Searched>, warnings: Vec<String>) -> Vec<Effect> {
    m.catalogued = Some(searched);
    if !warnings.is_empty() && warnings != m.catalogue_warnings {
        m.error(first_warning(&warnings, ""));
    }
    m.catalogue_warnings = warnings;
    Vec::new()
}

fn on_looked_at(m: &mut Model, path: &Path, kind: Result<SourceKind, Cause>) -> Vec<Effect> {
    if let Overlay::Picker(picker) = &mut m.overlay {
        picker.seen(path, kind);
    }
    Vec::new()
}

/// Said in the box that waits for it, if it is still open.
fn on_source_added(m: &mut Model, added: SourceAdded) -> Vec<Effect> {
    let SourceAdded {
        folder,
        ticket,
        result,
    } = added;
    let adding = match &mut m.overlay {
        Overlay::Picker(picker) => picker.adding(),
        _ => None,
    };
    let awaited = adding.filter(|adding| matches!(adding, Adding::Asked(at) if *at == ticket));
    let entry = match (result, awaited) {
        (Ok(entry), awaited) => {
            if awaited.is_some() {
                let mut picker = RepoPicker::default();
                if let Some(first) = folder.repos().next() {
                    picker.field.choose(first.clone());
                }
                m.overlay = Overlay::Picker(picker);
            }
            entry
        }
        (Err(why), Some(adding)) => {
            *adding = Adding::Failed(why);
            return Vec::new();
        }
        (Err(why), None) => {
            m.failed(&why);
            return Vec::new();
        }
    };
    let shown = |path: &Path| display_path(path, m.home.as_deref());
    let path = shown(folder.path());
    m.info(match entry {
        SavedEntry::Added => format!("added {path}, {}", count_of(&folder)),
        SavedEntry::Covered(entry) if entry == folder.path() => {
            format!("{path} is already listed")
        }
        SavedEntry::Covered(entry) => format!("{} already includes {path}", shown(&entry)),
    });
    Vec::new()
}

/// What closing the other windows came to. A close that worked leaves the
/// session alone, and a close that failed leaves what was known. Either way
/// a new look follows at once, which drops any answer from before the close,
/// and a pane waiting on an older look takes this one's answer instead.
fn on_closed_elsewhere(
    m: &mut Model,
    name: &SessionName,
    closed: Result<usize, Cause>,
) -> Vec<Effect> {
    match closed {
        Ok(n) => {
            m.record_company(name, Company::Alone);
            if n > 0 {
                let called = m.called(name);
                m.info(format!(
                    "closed {} on {called}",
                    agent_core::contents::plural(n, "other window", "other windows")
                ));
            }
        }
        Err(e) => m.failed(&e),
    }
    vec![Effect::CheckElsewhere(looking(m, Need::Decision))]
}

/// Asks the harness to name the form's prompt once typing has paused.
fn ask_for_name(m: &mut Model) -> Option<Effect> {
    let Overlay::New(form) = &mut m.overlay else {
        return None;
    };
    let NamingState::Due(at) = form.naming.state else {
        return None;
    };
    if m.clock.mono() < at {
        return None;
    }
    form.naming.state = NamingState::Idle;
    let (text, _) = form.named_after();
    let prompt = text.parse::<agent_core::names::Prompt>().ok()?;
    form.naming.state = NamingState::Asking;
    let edit = form.naming.edit;
    let chosen = form.harness.chosen().cloned();
    Some(Effect::SuggestName {
        prompt,
        harness: chosen
            .or_else(|| m.active_default_harness().cloned())
            .unwrap_or_else(|| m.harness.clone()),
        edit,
    })
}

/// Asks GitHub once for the branch of the pull request the form links,
/// which names the agent, and forgets the lookup once nothing is linked.
fn look_up_branch(m: &mut Model) -> Option<Effect> {
    if !m.pulls.is_enabled() {
        if let Overlay::New(form) = &mut m.overlay {
            form.head = HeadLookup::Unasked;
        }
        return None;
    }
    let Overlay::New(form) = &m.overlay else {
        return None;
    };
    let linked = form.linked_pull_request(m.name_limit);
    if linked.as_ref() == form.head.pull_request() {
        return None;
    }
    let ticket = linked.as_ref().map(|_| m.ticket());
    let Overlay::New(form) = &mut m.overlay else {
        return None;
    };
    let (Some(pr), Some(ticket)) = (linked, ticket) else {
        form.head = HeadLookup::Unasked;
        return None;
    };
    form.head = HeadLookup::Asking {
        pr: pr.clone(),
        ticket,
    };
    Some(Effect::LookUpBranch { pr, ticket })
}

/// Asks the worker whether the repo field's typed path is a directory, once
/// per path, since the form can't look at the filesystem itself.
fn check_dir(m: &mut Model) -> Option<Effect> {
    let Overlay::New(form) = &m.overlay else {
        return None;
    };
    let RepoInput::Checking(path) = m.derive(form).repo_input else {
        return None;
    };
    if form.dir.awaits(&path) {
        return None;
    }
    let Overlay::New(form) = &mut m.overlay else {
        return None;
    };
    form.dir = DirCheck::Asked(path.clone());
    Some(Effect::Job(Job::CheckDir(path)))
}

/// Brings everything a draw would otherwise have to decide up to date: the
/// sidebar's room, what [0] points at and [3]'s tree. Runs after each
/// message and tick, so a draw only reads. It can also change the pane: a
/// connection another window shares, with the keys back in NAV and no peek
/// open, drops its client so that window gets the full size.
fn settle(m: &mut Model) {
    pause_if_elsewhere(m);
    let geometry = crate::view::geometry(m.size, m.screen);
    let mut sidebar = geometry.sidebar;
    sidebar.height = crate::view::sidebar_list_room(m, m.size);
    m.areas.terminal = geometry.terminal;
    m.fit_sidebar(sidebar);
    m.settle();
    fit_command_output(m);
}

/// Wraps what the command [0] shows has printed to [0]'s width.
fn fit_command_output(m: &mut Model) {
    let Some(crate::document::Hover::Command(name, id)) = m.hover() else {
        return;
    };
    let width = usize::from(m.areas.terminal.width);
    let Some(heading) = crate::view::command_heading_row(m, &id, width) else {
        return;
    };
    if let Some(watch) = m
        .agents
        .get_mut(&name)
        .and_then(|tracked| tracked.command_outputs.get_mut(&id))
    {
        watch.fit(width, heading, crate::view::wrap);
    }
}

/// The terminal is `size` big now.
pub fn resized(m: &mut Model, size: ratatui::layout::Rect) {
    m.size = size;
    if let Some(c) = m.pane.connection_mut() {
        c.drag = None;
    }
    settle(m);
}

/// Takes in what a draw laid out, the only thing drawing leaves behind.
/// Scroll and following are placed here, from the room the draw measured,
/// so the keys that move over a document can rely on them.
pub fn drawn(m: &mut Model, drawn: Drawn) {
    let Drawn {
        areas,
        work_room,
        scroll,
        overlay_offset,
        rows,
        icons: _,
    } = drawn;
    m.areas = areas;
    if let Some(room) = work_room {
        m.work_room = room;
    }
    if let Some(scroll) = scroll {
        m.scroll = scroll;
        clamp_panel(m);
    }
    match (&mut m.overlay, overlay_offset) {
        (Overlay::Switcher(switcher), Some(offset)) => switcher.query.offset = offset,
        (Overlay::Picker(picker), Some(offset)) => picker.offset = offset,
        (Overlay::Help(help), Some(offset)) => help.offset = offset,
        _ => {}
    }
    if let Some(rows) = rows {
        m.docs.keep(rows);
    }
    if let Some(main) = &m.areas.main {
        if let Some(slot) = &main.diff {
            m.diff_view = m.diff_view.settled(slot, m.docs.lines());
        }
        m.docs.place(main.total, main.height, main.tails);
    }
    m.refresh_reply();
}

/// Hands the focus back to [1] when the panel it was in wasn't laid out,
/// and keeps what the layout scrolled and clamped in the panel that was.
fn clamp_panel(m: &mut Model) {
    let list = match m.panel.list() {
        Listed::Agents => return,
        Listed::Agent { row, .. } => match m.areas.agent_first {
            Some(FirstLine(first)) => Panel::Agent {
                offset: first,
                row: row.clone(),
            },
            None => Panel::Agents,
        },
        Listed::Changes if !m.areas.changes_panel.is_empty() => return,
        Listed::Changes => Panel::Agents,
    };
    m.panel = std::mem::replace(&mut m.panel, Panel::Agents).with_list(list);
}

/// Periodic work: debounced preview attach, naming, and status expiry. The
/// clock is read by the caller, so everything one tick decides agrees on it.
pub fn tick_at(m: &mut Model, now: Moment) -> Vec<Effect> {
    m.clock = now;
    // What the cursor is on must be judged at this moment before deciding
    // what to read. What the tick then asks for changes nothing settling
    // reads, so once is enough.
    settle(m);
    tick_effects(m)
}

fn tick_effects(m: &mut Model) -> Vec<Effect> {
    if m.status.as_ref().is_some_and(|s| {
        let lives = match s.kind {
            StatusKind::Info => INFO_TTL,
            StatusKind::Warning => WARNING_TTL,
            StatusKind::Error => return false,
        };
        m.clock.mono().saturating_duration_since(s.at) > lives
    }) {
        m.status = None;
    }
    let mut effects = check_timed_out(m);
    effects.extend(ask_for_name(m));
    effects.extend(look_up_branch(m));
    effects.extend(look_up_linked_branch(m));
    effects.extend(read_repo_refs(m));
    effects.extend(list_pull_requests(m, PULLS_REFRESH));
    effects.extend(request_pull_checks(m));
    effects.extend(request_range_changes(m));
    effects.extend(request_branch_log(m));
    effects.extend(bell(m));
    effects.extend(recheck_elsewhere_when_due(m));
    effects.extend(look(m, SEEN_AFTER).map(Effect::Job));
    effects.extend(preview(m));
    effects.extend(inspect(m));
    effects.extend(read_subagent(m));
    effects.extend(read_activity(m));
    effects.extend(read_command_output(m));
    effects.extend(probe_transcripts(m));
    effects.extend(read_titles(m));
    effects.extend(read_document(m));
    effects.extend(check_dir(m));
    if let Overlay::Picker(picker) = &mut m.overlay {
        effects.extend(picker.due(m.clock.mono()).map(Effect::LookAt));
    }
    effects
}

/// How long after an action the TUI looks for the window it may have opened,
/// which gives the terminal time to start the client.
const ELSEWHERE_RECHECK_AFTER: Duration = Duration::from_secs(1);

/// How long a check may take before the pane attaches without it.
const CHECK_TIMEOUT: Duration = Duration::from_secs(2);

/// Asks whether another window shows `name` before attaching to it.
fn check_first(m: &mut Model, name: &SessionName, then: Checked) -> Effect {
    m.set_pane(Pane::Checking {
        name: name.clone(),
        then,
        until: m.clock.mono() + CHECK_TIMEOUT,
    });
    Effect::CheckElsewhere(looking(m, Need::Decision))
}

fn connecting(m: &mut Model, name: &SessionName, landing: Landing) -> Ticket {
    let ticket = m.ticket();
    await_client(m, name, ticket, landing);
    ticket
}

/// The one place the pane starts waiting on a client.
fn await_client(m: &mut Model, name: &SessionName, ticket: Ticket, landing: Landing) {
    if matches!(&m.peek, Some(Peek::Watch(w)) if &w.name == name) {
        m.peek = Some(Peek::Pane);
    }
    m.set_pane(Pane::Connecting {
        name: name.clone(),
        ticket,
        landing,
    });
}

fn start_reached(m: &mut Model, name: &SessionName, how_far: Starting) {
    let now = m.clock.wall();
    let tracked = m.track(name);
    tracked.launched(now);
    tracked.starting = Some(how_far);
}

/// Starts `name` under `ticket`, whether or not the pane waits on it. `doing`
/// is the word for it.
fn start_at(
    m: &mut Model,
    name: &SessionName,
    at: Startable,
    ticket: Ticket,
    doing: &str,
) -> Vec<Effect> {
    start_reached(m, name, Starting::Asked(ticket));
    m.info(format!("{doing} {}", m.called(name).ongoing()));
    vec![Effect::Job(Job::Start {
        at,
        harness: m.harness.clone(),
        ticket,
    })]
}

/// Reads what the selected agent's terminal shows and has scrolled off. The
/// editor opens when the read comes back, and only the newest read counts.
fn read_scrollback(m: &mut Model, selected: Option<&Entry>) -> Vec<Effect> {
    let Some(entry) = selected else {
        m.info(says("select an agent to read its scrollback"));
        return Vec::new();
    };
    let name = entry.name().clone();
    let called = m.called(&name);
    let Some(root) = entry.path().map(Path::to_path_buf) else {
        m.info(format!(
            "{called} has no checkout to open its scrollback in"
        ));
        return Vec::new();
    };
    let ticket = m.start_scrollback();
    m.info(format!("reading the scrollback of {called}"));
    vec![Effect::Job(Job::ReadScrollback { name, root, ticket })]
}

/// Opens the scrollback at its last line, unless a newer read replaced it.
fn on_scrollback_read(m: &mut Model, read: ScrollbackRead) -> Vec<Effect> {
    let ScrollbackRead {
        ticket,
        name,
        root,
        result,
    } = read;
    if !m.is_latest_scrollback(ticket) {
        return Vec::new();
    }
    match result {
        Ok(screen) => {
            let text = format!("{}\n", screen.trim_end());
            let line = NonZeroUsize::new(text.lines().count()).unwrap_or(NonZeroUsize::MIN);
            vec![Effect::Edit(Open::Transcript {
                root,
                name: format!("{name}-scrollback"),
                text,
                line,
                kind: Document::Text,
            })]
        }
        Err(why) => {
            let called = m.called(&name);
            let why = why.says(m);
            m.error(format!("couldn't read the scrollback of {called}: {why}"));
            Vec::new()
        }
    }
}

/// Turns a float over the pane's paused session into a watch of it, since
/// another window shows it and a client of ours would squish that window.
fn start_watching(m: &mut Model) -> Vec<Effect> {
    let (Some(Peek::Pane), Some(name)) = (&m.peek, m.pane.held_elsewhere().cloned()) else {
        return Vec::new();
    };
    let ticket = m.ticket();
    m.peek = Some(Peek::Watch(Watch::new(name.clone(), ticket)));
    vec![Effect::Job(Job::Observe { name, ticket })]
}

/// What the look for other windows means to a float watching a session:
/// ask for its size again while the other window is there, and go back to
/// the pane with a client once it has gone.
fn watch_looked(m: &mut Model) -> Vec<Effect> {
    let ticket = m.ticket();
    let Some(Peek::Watch(watch)) = &mut m.peek else {
        return Vec::new();
    };
    let name = watch.name.clone();
    if !m.company(&name).is_elsewhere() {
        return reattach_preview(m, name);
    }
    match m.watch_mut().and_then(|watch| watch.measure(ticket)) {
        Some(name) => vec![Effect::Job(Job::Observe {
            name: name.clone(),
            ticket,
        })],
        None => Vec::new(),
    }
}

/// What the size found for a watch means: start or restart the watcher,
/// close the float when it can't start, or nothing when the float moved on.
pub fn on_observed(
    m: &mut Model,
    ticket: Ticket,
    result: Result<Observation, Cause>,
) -> Vec<Effect> {
    let Some(watch) = m.watch_mut() else {
        return Vec::new();
    };
    match watch.reply(ticket, result) {
        Reply::Spawn(observation) => vec![Effect::Observe {
            observation,
            ticket,
        }],
        Reply::Failed(why) => {
            if let Some(name) = m.peek_name().cloned() {
                let called = m.called(&name);
                let why = why.says(m);
                m.error(format!("couldn't peek at {called}: {why}"));
            }
            m.peek = None;
            Vec::new()
        }
        Reply::Ignore => Vec::new(),
    }
}

/// The watcher couldn't be started: answers the size request with a failure.
pub fn observe_failed(m: &mut Model, ticket: Ticket, why: Cause) {
    on_observed(m, ticket, Err(why));
}

/// The float's watcher ended on its own, so the float closes with it.
pub fn watcher_ended(m: &mut Model) {
    let Some((name, mut watcher)) = m.take_watcher() else {
        return;
    };
    m.info(match watcher.term.exit_reason() {
        Some(reason) => format!("peek at {} ended: {reason}", m.called(&name)),
        None => format!("peek at {} ended", m.called(&name)),
    });
}

/// The pane's connection ended on its own, so a float showing it closes
/// with it.
pub fn connection_ended(m: &mut Model) {
    let Some(name) = m.pane.connection().map(|c| c.name.clone()) else {
        return;
    };
    let peeked = matches!(m.peek, Some(Peek::Pane));
    m.set_pane(Pane::Empty);
    m.info(if peeked {
        format!("peek at {} ended", m.called(&name))
    } else {
        format!("detached from {}", m.called(&name))
    });
}

fn attach(m: &mut Model, name: SessionName, landing: Landing) -> Vec<Effect> {
    let ticket = connecting(m, &name, landing);
    vec![Effect::Attach { name, ticket }]
}

/// Whether `name` exited meanwhile, so the pane has nothing to show.
fn empty_if_exited(m: &mut Model, name: &SessionName) -> bool {
    let exited = !m.attachable(name);
    if exited {
        m.set_pane(Pane::Empty);
        if m.peek_over(name) {
            m.peek = None;
        }
    }
    exited
}

fn reattach_preview(m: &mut Model, name: SessionName) -> Vec<Effect> {
    if empty_if_exited(m, &name) {
        Vec::new()
    } else {
        attach(m, name, Landing::Preview)
    }
}

/// Notes what the newest look found of every agent, then lets the pane
/// act on what that says of the session it is on.
fn on_elsewhere(m: &mut Model, ticket: Ticket, found: Sightings) -> Vec<Effect> {
    if !m.is_latest_look(ticket) {
        return Vec::new();
    }
    let sightings = match found {
        Ok(sightings) => {
            m.check_health = CheckHealth::Working;
            sightings
        }
        Err(why) => return check_failed(m, &why),
    };
    let listed: Vec<SessionName> = m
        .snapshot()
        .into_iter()
        .flat_map(|s| s.entries().map(|(_, e)| e.name().clone()))
        .chain(m.pane.session().cloned())
        .collect();
    let mut failures = Vec::new();
    for name in listed {
        match sightings.get(&name) {
            None => m.record_company(&name, Company::Alone),
            Some(Ok(company)) => m.record_company(&name, company.clone()),
            Some(Err(why)) => {
                if m.look_failed(&name) == CheckHealth::Working {
                    let called = m.called(&name);
                    let why = why.says(m);
                    failures.push(format!(
                        "couldn't tell if {called} is open elsewhere: {why}"
                    ));
                }
            }
        }
    }
    if !failures.is_empty() {
        m.error(first_warning(&failures, ""));
    }
    let mut effects = watch_looked(m);
    effects.extend(pane_looked(m));
    effects
}

fn pane_looked(m: &mut Model) -> Vec<Effect> {
    match &m.pane {
        Pane::Checking { name, then, .. } => {
            let (name, then) = (name.clone(), then.clone());
            checked(m, name, then)
        }
        Pane::Elsewhere { name } if !m.company(name).is_elsewhere() => {
            let name = name.clone();
            reattach_preview(m, name)
        }
        Pane::Connected(c) if m.peek_client_squishes() => {
            let name = c.name.clone();
            m.set_pane(Pane::Elsewhere { name });
            start_watching(m)
        }
        Pane::Empty | Pane::Connecting { .. } | Pane::Connected(_) | Pane::Elsewhere { .. } => {
            Vec::new()
        }
    }
}

/// Keeps the pane as it is, says so once, and lets a pane still waiting on
/// the answer attach without it.
fn check_failed(m: &mut Model, why: &Cause) -> Vec<Effect> {
    if m.check_health == CheckHealth::Working {
        let why = why.says(m);
        m.error(format!("couldn't look for other windows: {why}"));
    }
    m.check_health = CheckHealth::Failing;
    match &m.pane {
        Pane::Checking { name, then, .. } => {
            let (name, then) = (name.clone(), then.clone());
            checked(m, name, then)
        }
        Pane::Elsewhere { name } if !m.company(name).is_elsewhere() => {
            let name = name.clone();
            reattach_preview(m, name)
        }
        Pane::Empty | Pane::Connecting { .. } | Pane::Connected(_) | Pane::Elsewhere { .. } => {
            Vec::new()
        }
    }
}

/// A check that has had its time attaches without it, quietly: slow isn't
/// broken.
fn check_timed_out(m: &mut Model) -> Vec<Effect> {
    let late = match &m.pane {
        Pane::Checking {
            name, then, until, ..
        } if m.clock.mono() >= *until => Some((name.clone(), then.clone())),
        _ => None,
    };
    late.map_or_else(Vec::new, |(name, then)| checked(m, name, then))
}

/// Acts on what the newest look, or the lack of one, left known of `name`.
fn checked(m: &mut Model, name: SessionName, then: Checked) -> Vec<Effect> {
    if empty_if_exited(m, &name) {
        return Vec::new();
    }
    let then = m.settled(&name, then);
    match (m.company(&name), then) {
        (Company::Alone, then) => attach(m, name, Landing::from(then)),
        (Company::Elsewhere(_), Checked::Preview) => {
            m.set_pane(Pane::Elsewhere { name });
            start_watching(m)
        }
        (Company::Elsewhere(_), Checked::Enter { .. }) => stay_elsewhere(m, &name),
    }
}

/// Drops the client of a connection another window shares, once the keys are
/// back in NAV and no peek needs it, so that window gets the full size.
fn pause_if_elsewhere(m: &mut Model) {
    if let Some(name) = m.client_to_release() {
        m.set_pane(Pane::Elsewhere { name });
    }
}

/// Leaves `name`, selected, to its other window and says how to take it.
fn stay_elsewhere(m: &mut Model, name: &SessionName) -> Vec<Effect> {
    m.set_pane(Pane::Elsewhere { name: name.clone() });
    if m.subject().and_then(Cursor::entry_name) != Some(name) {
        m.set_cursor(Cursor::Entry(name.clone()));
    }
    m.preview_at = None;
    m.peek = None;
    if let Some(windows) = m.company(name).windows() {
        let said = format!("{}: {}", m.called(name), elsewhere_banner(windows));
        m.info(said);
    }
    Vec::new()
}

/// The look the periodic refresh repeats, for every agent's card, for a
/// newcomer beside a connection, and for the other window going while the
/// pane is left alone. A pane waiting on its own look or a client doesn't
/// ask again, which would drop that look's answer.
pub fn recheck_elsewhere(m: &mut Model) -> Option<Look> {
    match &m.pane {
        Pane::Checking { .. } | Pane::Connecting { .. } => None,
        Pane::Empty | Pane::Connected(_) | Pane::Elsewhere { .. } => {
            Some(looking(m, Need::Refresh))
        }
    }
}

/// Looks for other windows once an action has had time to open one. A pane
/// waiting on its own look or client keeps the ask for the tick after.
fn recheck_elsewhere_when_due(m: &mut Model) -> Option<Effect> {
    m.elsewhere_due.filter(|due| m.clock.mono() >= *due)?;
    let look = recheck_elsewhere(m)?;
    m.elsewhere_due = None;
    Some(Effect::CheckElsewhere(look))
}

/// A new look, which makes every look before it stale.
fn looking(m: &mut Model, need: Need) -> Look {
    Look {
        ticket: m.start_look(),
        own: own_client(m),
        need,
    }
}

/// What `⏎` and `i` do on `name`: move here only from the row whose
/// banner says so.
fn enter_intent(m: &Model, name: &SessionName) -> Entering {
    if m.moves_here().is_some_and(|(held, _)| held == name) {
        Entering::MoveHere
    } else {
        Entering::Enter
    }
}

/// Attaches the selected live agent once the cursor has rested on it.
fn preview(m: &mut Model) -> Option<Effect> {
    let due = m.preview_at.is_some_and(|t| m.clock.mono() >= t);
    if !due || matches!(m.focus(), Focus::Agent(_)) {
        return None;
    }
    m.preview_at = None;
    show_selected(m)
}

/// Shows the selected agent in the pane, or empties it when there is no live
/// session to show. Keys stay in NAV.
fn show_selected(m: &mut Model) -> Option<Effect> {
    let selected = m
        .selected_entry()
        .and_then(|e| Some((e.name().clone(), m.reach(e).enter()?.clone())));
    match selected {
        Some((name, Enter::Attach | Enter::Await(_))) if m.pane.session() == Some(&name) => None,
        Some((name, Enter::Attach)) => Some(check_first(m, &name, Checked::Preview)),
        Some((name, Enter::Await(ticket))) => {
            await_client(m, &name, ticket, Landing::Preview);
            None
        }
        Some((_, Enter::Restart(_) | Enter::Resurrect | Enter::Start(_) | Enter::Refused(_)))
        | None => {
            m.set_pane(Pane::Empty);
            None
        }
    }
}

/// A start or create finished: connect, or say why it failed where the
/// user is looking (the form that asked, or the status bar).
fn on_launched(m: &mut Model, ticket: Ticket, result: Result<Arrived, Cause>) -> Vec<Effect> {
    m.launching.retain(|(t, _)| *t != ticket);
    match result {
        Ok(shown) => {
            start_reached(m, &shown.session, Starting::Created(ticket));
            if matches!(&m.overlay, Overlay::New(form) if matches!(form.phase, Phase::Submitting { ticket: t, .. } if t == ticket))
            {
                m.overlay = Overlay::None;
            }
            // A checkout reaches the worktree already on its branch, whatever
            // name the form had.
            if let Some(Follow::Started { name, ticket: t }) = &mut m.follow
                && *t == ticket
            {
                *name = Some(shown.session.clone());
            }
            // A backgrounded launch no longer has the pane waiting on it, so
            // this connects nothing. Its follow previews it instead, and the
            // selection does when a key ended the follow.
            if matches!(m.pane, Pane::Empty)
                && m.selected_entry()
                    .is_some_and(|e| e.name() == &shown.session)
            {
                m.schedule_preview();
            }
            vec![Effect::Connect { shown, ticket }]
        }
        Err(e) => {
            if m.pane.awaiting(ticket).is_some() {
                m.abandon(ticket);
                m.schedule_preview();
            }
            for tracked in m.agents.values_mut() {
                tracked
                    .starting
                    .take_if(|asked| *asked == Starting::Asked(ticket));
            }
            m.follow
                .take_if(|f| matches!(f, Follow::Started { ticket: t, .. } if *t == ticket));
            if let Overlay::New(form) = &mut m.overlay
                && matches!(form.phase, Phase::Submitting { ticket: t, .. } if t == ticket)
            {
                form.phase = Phase::Editing;
                form.error = Some(e);
                return Vec::new();
            }
            m.failed(&e);
            Vec::new()
        }
    }
}

fn on_dir_checked(m: &mut Model, path: PathBuf, found: crate::model::Found) -> Vec<Effect> {
    if let Overlay::New(form) = &mut m.overlay
        && form.dir.awaits(&path)
    {
        form.dir = DirCheck::Answered { path, found };
    }
    Vec::new()
}

fn on_folders_read(
    m: &mut Model,
    asked: String,
    found: Result<Vec<String>, NoFolders>,
) -> Vec<Effect> {
    match &mut m.overlay {
        Overlay::Move(open) => {
            if let Some(text) = open.folders.read(asked, found) {
                open.replace(&text);
            }
        }
        Overlay::Picker(picker) => picker.field.read(asked, found),
        Overlay::New(form) => form.repo.read(asked, found),
        _ => {}
    }
    Vec::new()
}

/// A form that continues an agent keeps the one it made, to start that one
/// when submitted again.
fn on_made_not_started(
    m: &mut Model,
    ticket: Ticket,
    worktree: AgentWorktree,
    why: Cause,
) -> Vec<Effect> {
    if let Overlay::New(form) = &mut m.overlay
        && let Phase::Submitting {
            ticket: asked,
            launch: Launchable::Continue { .. },
        } = &form.phase
        && *asked == ticket
        && let FormKind::Continue { made, .. } = &mut form.kind
    {
        *made = Some(worktree);
    }
    on_launched(m, ticket, Err(why))
}

/// Says how the start shown for `ticket` got on, unless the agent was stopped,
/// removed or started again since.
fn on_started(
    m: &mut Model,
    name: &SessionName,
    ticket: Ticket,
    how: Result<Reached, StartFailed>,
) -> Vec<Effect> {
    let Some(tracked) = m.tracked_mut(name).filter(|tracked| {
        matches!(
            &tracked.starting,
            Some(Starting::Created(asked) | Starting::Moved { ticket: asked, .. })
                if *asked == ticket
        )
    }) else {
        return Vec::new();
    };
    let moved = match tracked.starting.take() {
        Some(Starting::Moved { said, .. }) => Some(said),
        Some(Starting::Asked(_) | Starting::Created(_) | Starting::Ran) | None => None,
    };
    tracked.starting = how.is_ok().then_some(Starting::Ran);
    let previewed = match &m.pane {
        Pane::Connected(c) => &c.name == name && c.mode == Mode::Nav,
        Pane::Connecting {
            ticket: waiting,
            landing: Landing::Preview,
            ..
        } => *waiting == ticket,
        Pane::Empty | Pane::Checking { .. } | Pane::Connecting { .. } | Pane::Elsewhere { .. } => {
            false
        }
    };
    let called = m.called(name);
    match how {
        Ok(Reached::Running) if previewed && moved.is_none() => {
            m.info(format!("{called} is ready · ⏎ enters"));
        }
        Ok(Reached::Running) => {}
        Ok(Reached::Late) => m.warn(format!("{called} hasn't started yet")),
        Err(why) => {
            m.abandon(ticket);
            if m.pane.connection().is_some_and(|c| &c.name == name) {
                m.set_pane(Pane::Empty);
            }
            let why = Cause::of(&why).says(m);
            m.error(match moved {
                Some(moved) => format!("{moved}, but {why}"),
                None => why,
            });
        }
    }
    Vec::new()
}

/// ` · any background session stays for …`, when one may.
fn and_staying(m: &Model, background: &BackgroundFate) -> String {
    background
        .staying()
        .map(|why| format!(" · any {}", m.sentence(&why)))
        .unwrap_or_default()
}

/// One that wasn't removed gets its mark back if it is still listed, and is
/// previewed if it is selected. Once every removal has answered, one status
/// says how they went.
fn on_removed(m: &mut Model, name: &SessionName, result: Result<Gone, Cause>) -> Vec<Effect> {
    let stays = result.is_err();
    let (mark, done) = m.in_flight.removed(name, result);
    if mark == crate::marks::Mark::Marked && m.snapshot().is_some_and(|s| s.entry(name).is_some()) {
        m.track(name).mark = crate::marks::Mark::Marked;
    }
    if let Some(done) = done {
        let (text, kind) = done.summary(m);
        m.status = Some(crate::model::Status {
            text,
            kind,
            at: m.clock.mono(),
        });
    }
    if stays && m.selected_entry().is_some_and(|e| e.name() == name) {
        m.schedule_preview();
    }
    Vec::new()
}

/// Says how a finished job went.
fn report(m: &mut Model, outcome: Outcome) {
    match outcome {
        Outcome::Killed { name, background } => m.info(format!(
            "killed {}{} · ⏎ resurrects",
            m.called(&name),
            and_staying(m, &background)
        )),
        Outcome::BranchesDeleted(deleted) => deleting::report(m, &deleted),
        Outcome::Pinned(name) => m.info(format!("pinned {}", m.called(&name))),
        Outcome::Listed(listed) => {
            let name = listed.repo.name().into_owned();
            match listed.listing {
                Listing::Added => m.info(format!("listed {name}")),
                Listing::AlreadyListed => m.info(format!("{name} is already listed")),
            }
            // A launch in flight keeps its follow: the repo is still listed.
            if !matches!(
                m.follow,
                Some(Follow::Started { .. } | Follow::Moved { .. })
            ) {
                m.follow = Some(Follow::Repo {
                    root: listed.repo,
                    until: m.snapshots + 2,
                });
            }
        }
        Outcome::Unpinned(name) => m.info(format!("unpinned {}", m.called(&name))),
        Outcome::Started(label) => m.info(format!("started {label}")),
        Outcome::Finished(label) => m.info(format!("{label} finished")),
    }
}

/// New reports from the agents: queue a bell if one newly needs the user,
/// and move the cursor off an agent that's gone.
fn on_activities(m: &mut Model, activities: HashMap<SessionName, Activity>) -> Vec<Effect> {
    if newly_waiting(m, &activities) {
        let allowed = m.last_bell.map_or(m.clock.mono(), |at| at + BELL_EVERY);
        m.bell_due = Some(m.bell_due.map_or(allowed, |due| due.min(allowed)));
    }
    note_baselines(m, &activities);
    m.activities = Some(activities);
    m.hold_activity_row();
    m.revalidate();
    Vec::new()
}

/// Notes the changed files of every agent whose prompt began an activity, to
/// tell later what the activity touched. An agent first seen working counts.
/// The facts are only a snapshot when they were asked for after the agent's
/// last report before the prompt (or they lack what it did then) and no later
/// than the event that carried the prompt (or they include what this
/// activity did, which can be reported in the same poll).
/// Otherwise nothing is noted.
fn note_baselines(m: &mut Model, next: &HashMap<SessionName, Activity>) {
    let Some(previous) = &m.activities else {
        return;
    };
    let began: Vec<(SessionName, Baseline)> = next
        .iter()
        .filter_map(|(name, now)| {
            let before = previous.get(name);
            let began = match before {
                Some(before) => now.has_new_prompt_since(before),
                None => now.has_taken_a_prompt(),
            };
            began.then(|| (name.clone(), baseline_since(m, name, before, now)))
        })
        .collect();
    for (name, baseline) in began {
        m.track(&name).baseline = baseline;
    }
}

fn baseline_since(
    m: &Model,
    name: &SessionName,
    before: Option<&Activity>,
    now: &Activity,
) -> Baseline {
    let read = m.last_facts(name).map(|facts| &facts.inspected);
    let current = read.is_some_and(|r| {
        r.asked_events.is_some_and(|asked| {
            before.is_none_or(|before| asked >= before.events) && asked <= now.prompt_event
        })
    });
    Baseline::of(read.filter(|_| current).map(|r| &r.facts))
}

/// Drops what's known about the subagents and commands their agents no longer
/// list, unless the cursor is still on one.
fn forget_unlisted(m: &mut Model) {
    let Some(activities) = &m.activities else {
        return;
    };
    let (subagent, command) = match m.panel.activity_row() {
        Some(ActivityRow::Subagent { by, id }) => (Some((by, id)), None),
        Some(ActivityRow::Command { by, id }) => (None, Some((by, id))),
        _ => (None, None),
    };
    for (name, tracked) in &mut m.agents {
        tracked.subagents.retain(|id, _| {
            subagent == Some((name, id))
                || activities
                    .get(name)
                    .is_some_and(|a| a.subagents.contains_key(id))
        });
        tracked.command_outputs.retain(|id, _| {
            command == Some((name, id))
                || activities
                    .get(name)
                    .and_then(Activity::commands)
                    .is_some_and(|commands| commands.get(id).is_some())
        });
    }
}

/// Asks for what [3]'s cursor is on once it has rested there.
fn read_document(m: &mut Model) -> Option<Effect> {
    let (key, checkout) = m.hovered_document()?;
    let due = m.docs.due(m.clock.mono())?;
    debug_assert_eq!(due, key);
    let reuse = match &due {
        Key::Folder(folder) => m.docs.cached_diffs(folder),
        Key::Diff(_) | Key::Branch(_) | Key::Commit(_) | Key::RangeBranch(_) => Vec::new(),
    };
    Some(Effect::ReadDocument {
        key: due,
        checkout,
        reuse,
    })
}

/// Asks for what the subagent under [2]'s cursor has done: when it's first
/// shown, soon after its agent reports something, and every few seconds
/// while it runs.
fn read_subagent(m: &mut Model) -> Option<Effect> {
    let (name, id) = m.subagent_selected()?;
    let workdir = selected_root(m)?;
    let events = m.activity(&name)?.events;
    let now = m.clock.mono();
    let watched = m.watched(&(name.clone(), id.clone()));
    if matches!(watched.and_then(|w| w.watch.log.as_ref()), Some(Ok(Some(detail))) if matches!(detail.outcome, agent_core::transcript::Outcome::Finished { .. }))
    {
        return None;
    }
    if !watched.is_none_or(|w| w.watch.due(events, true, now)) {
        return None;
    }
    m.track(&name)
        .subagents
        .entry(id.clone())
        .or_default()
        .watch
        .asked(events, now);
    Some(Effect::ReadSubagent { name, id, workdir })
}

/// Asks for what the background command [0] shows has printed: when it is
/// first shown, and every few seconds while it stays shown.
fn read_command_output(m: &mut Model) -> Option<Effect> {
    let Some(crate::document::Hover::Command(name, id)) = m.hover() else {
        return None;
    };
    let workdir = selected_root(m)?;
    let presence = m.activity_list().command(&id)?.presence;
    let now = m.clock.mono();
    if !m
        .tracked(&name)
        .and_then(|t| t.command_outputs.get(&id))
        .is_none_or(|watch| watch.due(presence, now))
    {
        return None;
    }
    let ticket = m.ticket();
    m.track(&name)
        .command_outputs
        .entry(id.clone())
        .or_default()
        .ask(ticket, presence, now);
    Some(Effect::ReadCommandOutput(OutputRequest {
        name,
        id,
        ticket,
        workdir,
    }))
}

/// Asks for the current activity of the agent whose activity [0] shows: when it is
/// first shown, soon after the agent reports something, and every few
/// seconds while it works.
fn read_activity(m: &mut Model) -> Option<Effect> {
    let Some(crate::document::Hover::Activity(name)) = m.hover() else {
        return None;
    };
    let workdir = selected_root(m)?;
    let activity = m.activity(&name)?;
    let events = activity.events;
    let now = m.clock.mono();
    let growing = m.activity_running(&name);
    if !m
        .tracked(&name)
        .is_none_or(|t| t.activity_view.watch.due(events, growing, now))
    {
        return None;
    }
    m.track(&name).activity_view.watch.asked(events, now);
    Some(Effect::ReadActivity { name, workdir })
}

/// Notes the agent in front of the user as seen once it has been there for
/// `after`, with the terminal focused: its activity in [0], or its terminal in
/// the pane. Only the peek float shows a terminal over an activity, and what it
/// covers isn't in front of them, so the pane wins. What the agent did since
/// is new to them, and a finished activity they haven't looked at is
/// acknowledged, so the `✓` and the `since you looked` marker clear together.
fn look(m: &mut Model, after: Duration) -> Option<Job> {
    let now = m.clock.mono();
    let focused = m.terminal != TerminalFocus::Unfocused;
    let viewing = match m.hover() {
        Some(crate::document::Hover::Activity(name)) if focused => Some(name),
        _ => None,
    };
    for (name, tracked) in &mut m.agents {
        let looked = &mut tracked.activity_view.looked;
        if viewing.as_ref() == Some(name) {
            looked.since.get_or_insert(now);
        } else {
            looked.since = None;
        }
    }
    let steady = viewing.filter(|name| {
        m.tracked(name)
            .and_then(|t| t.activity_view.looked.since)
            .is_some_and(|since| now.saturating_duration_since(since) >= after)
    });
    let shown = match &m.peek {
        Some(Peek::Watch(Watch {
            name,
            view: WatchView::Watched(w),
        })) => Some((name, w.opened)),
        Some(
            Peek::Pane
            | Peek::Watch(Watch {
                view: WatchView::Watching(_),
                ..
            }),
        )
        | None => m.pane.connection().map(|c| (&c.name, c.opened)),
    };
    let watching = shown
        .filter(|(_, opened)| now.saturating_duration_since(*opened) >= after)
        .filter(|_| m.terminal_visible())
        .map(|(name, _)| name.clone());
    let front = watching.or(steady).filter(|_| focused);
    if let Some(name) = &front {
        let wall = m.clock.wall();
        m.track(name).activity_view.looked.seen = Some(wall);
    }
    let name = front?;
    let activity = m.activity(&name)?;
    let State::Done { .. } = activity.state else {
        return None;
    };
    let mark = (name.clone(), activity.events);
    if m.acknowledged.as_ref() == Some(&mark) {
        return None;
    }
    m.acknowledged = Some(mark);
    Some(Job::Acknowledge(name))
}

/// Drops what's known about entries that are no longer in the snapshot.
fn forget_gone(m: &mut Model) {
    let Some(snapshot) = m.snapshot() else {
        return;
    };
    let listed = snapshot.entries().map(|(_, e)| e.name());
    let known: HashSet<SessionName> = listed.chain(m.in_flight.moves().names()).cloned().collect();
    let now = m.clock.wall();
    for (name, tracked) in &mut m.agents {
        tracked
            .starting
            .take_if(|starting| *starting == Starting::Ran);
        if known.contains(name) {
            tracked.listed();
        } else {
            tracked.mark = crate::marks::Mark::Unmarked;
        }
    }
    let gone: Vec<SessionName> = m
        .agents
        .iter()
        .filter(|(name, t)| !known.contains(*name) && !t.seen.pending(now))
        .map(|(name, _)| name.clone())
        .collect();
    for name in gone {
        let Some(tracked) = m.agents.remove(&name) else {
            continue;
        };
        let drafted = tracked.draft.len();
        if matches!(tracked.seen, Seen::Pending { .. }) && drafted > 0 {
            m.error(format!(
                "{name} never started · dropped {drafted} drafted for it"
            ));
        }
        if matches!(&m.overlay, Overlay::Talk(Recipient::Agent(open)) if *open == name) {
            m.overlay = Overlay::None;
        }
        if tracked.compose.as_ref().is_some_and(Compose::holds_work) {
            m.error(format!("{name} is gone · dropped the message for it"));
        }
    }
    if m.peek_name().is_some_and(|name| !known.contains(name)) {
        m.peek = None;
    }
    // A watcher exiting with its session was only verified on one session host
    // version, so the snapshot closes the float too.
    let ended = match &m.peek {
        Some(Peek::Watch(watch)) if !m.attachable(&watch.name) => Some(watch.name.clone()),
        _ => None,
    };
    if let Some(name) = ended {
        m.peek = None;
        m.info(format!("peek at {} ended", m.called(&name)));
    }
    if m.pane
        .held_elsewhere()
        .is_some_and(|name| !known.contains(name))
    {
        m.set_pane(Pane::Empty);
    }
    m.docs.forget(|name| known.contains(name));
}

/// Asks for git facts about every agent with a checkout: at once when what
/// it has checked out or is stacked on changed, soon after it reports
/// something or a change no hook reports is suspected, and every
/// [`SLOW_REFRESH`] regardless, since the user's own edits fire no hook. A
/// checkout git can't read is only retried at the slow pace.
fn inspect(m: &mut Model) -> Vec<Effect> {
    let Some(snapshot) = m.snapshot() else {
        return Vec::new();
    };
    let now = m.clock.mono();
    let due: Vec<_> = snapshot
        .entries()
        .filter_map(|(_, entry)| {
            let events = m.activity(entry.name()).map(|a| a.events);
            let failing = m.facts_trouble(entry.name()).is_some();
            let tracked = m.tracked(entry.name());
            let unreported = tracked.map_or_default(|t| t.unreported);
            let stacking = m.stacking(entry);
            let due = tracked
                .and_then(|t| t.inspection.as_ref())
                .is_none_or(|last| {
                    let moved_on = last.events != events || last.unreported != unreported;
                    last.stacking != stacking
                        || now >= last.at + SLOW_REFRESH
                        || (!failing && moved_on && now >= last.at + REINSPECT_AFTER)
                });
            if !due {
                return None;
            }
            let checkout = entry.checkout()?;
            Some((entry.name().clone(), checkout, events, unreported, stacking))
        })
        .collect();
    due.into_iter()
        .map(|(name, checkout, events, unreported, stacking)| {
            m.track(&name).inspection = Some(Inspection {
                events,
                unreported,
                at: now,
                stacking: stacking.clone(),
            });
            Effect::Inspect {
                name,
                checkout,
                events,
                stacking,
            }
        })
        .collect()
}

/// The terminal came back from a program it was handed to, such as an
/// interactive action or `$EDITOR`, which may have changed any checkout.
pub fn terminal_returned(m: &mut Model) {
    m.suspect_unreported_changes();
    m.schedule_preview();
}

/// Rings the queued bell once the rate limit allows.
fn bell(m: &mut Model) -> Option<Effect> {
    m.bell_due.filter(|due| m.clock.mono() >= *due)?;
    m.bell_due = None;
    m.last_bell = Some(m.clock.mono());
    Some(Effect::Bell)
}

/// Whether an agent newly needs the user: asking, failed, or finished a
/// activity that took a while. Not the agent being typed into or the TUI's own
/// session, and nothing on the first report, when all of it is old news.
fn newly_waiting(m: &Model, next: &HashMap<SessionName, Activity>) -> bool {
    let Some(previous) = m.activities.as_ref() else {
        return false;
    };
    let typing_into = match m.focus() {
        Focus::Agent(c) => Some(&c.name),
        Focus::Overlay(_) | Focus::Nav(_) => None,
    };
    next.iter()
        .filter(|(name, _)| Some(*name) != typing_into && Some(*name) != m.own_session.as_ref())
        .any(|(name, activity)| {
            let before = previous.get(name);
            let asks_anew = activity
                .asks()
                .iter()
                .any(|ask| before.is_none_or(|b| !b.asks().contains(ask)));
            asks_anew
                || match &activity.state {
                    State::Failed { .. } => {
                        !matches!(before.map(|b| &b.state), Some(State::Failed { .. }))
                    }
                    State::Done { .. } => match before.map(|b| (&b.state, b.since)) {
                        Some((State::Working { .. } | State::Delegating, started)) => {
                            activity.since.duration_since(started).unwrap_or_default() >= LONG_TURN
                        }
                        _ => false,
                    },
                    State::Idle
                    | State::Working { .. }
                    | State::Delegating
                    | State::Interrupted
                    | State::Exited => false,
                }
        })
}

/// What arriving in AGENT does to the session's other windows.
#[derive(Clone, Copy)]
enum Others {
    Keep,
    Close,
}

/// Keys now go to the connected agent.
fn enter_agent(m: &mut Model) -> Vec<Effect> {
    enter(m, Others::Keep)
        .into_iter()
        .map(Effect::Job)
        .collect()
}

/// Closing the other windows moves the session here, so it takes this
/// pane's size.
fn enter(m: &mut Model, others: Others) -> Vec<Job> {
    let own = own_client(m);
    let Some(c) = m.pane.connection_mut() else {
        return Vec::new();
    };
    c.mode = Mode::Agent;
    let name = c.name.clone();
    m.peek = None;
    m.touch_mru(&name);
    m.preview_at = None;
    let mut jobs = Vec::new();
    if let Others::Close = others {
        jobs.push(Job::CloseElsewhere { name, own });
    }
    jobs.extend(look(m, Duration::ZERO));
    jobs
}

/// What a new connection starts: the AGENT mode the user asked for, the
/// closing of other windows once it exists, and the look for newcomers.
pub fn connected(m: &mut Model, arrival: Arrival) -> Vec<Background> {
    let (jobs, looks) = match arrival.into_landing() {
        Landing::Preview => (Vec::new(), true),
        Landing::Enter { .. } => (enter(m, Others::Keep), true),
        Landing::MoveHere { .. } => {
            let jobs = enter(m, Others::Close);
            moved_here(m);
            (jobs, false)
        }
    };
    let look = looks.then(|| recheck_elsewhere(m)).flatten();
    jobs.into_iter()
        .map(Background::Job)
        .chain(look.map(Background::Look))
        .collect()
}

/// The other windows are being closed, so the session is alone now. Looks
/// asked before this may still see them, and are dropped.
fn moved_here(m: &mut Model) {
    if let Some(name) = m.pane.connection().map(|c| c.name.clone()) {
        m.record_company(&name, Company::Alone);
        m.start_look();
    }
}

/// Why `⏎`, `i` or a selection can't act on a session now.
enum Refusal {
    Gone,
    Starting,
    Own,
    Busy(Underway),
}

impl Refusal {
    fn say(&self, m: &mut Model, name: &SessionName) {
        let called = m.called(name);
        match self {
            Self::Gone => {}
            Self::Starting => m.info(format!("{called} is still starting")),
            Self::Own => m.error(format!("this TUI is running inside {called}")),
            Self::Busy(underway) => m.say_busy(name, *underway),
        }
    }
}

/// What a session's reach and any launch in flight say of acting on it.
fn admit(m: &Model, name: &SessionName, reach: Reach) -> Result<Enter, Refusal> {
    // Its worktree can show up before its launch has finished, and a
    // second start from here would race it and skip the first prompt.
    if m.launching.iter().any(|(_, n)| n == name) {
        return Err(Refusal::Starting);
    }
    match reach {
        Reach::Own => Err(Refusal::Own),
        Reach::Busy(underway) => Err(Refusal::Busy(underway)),
        Reach::Other { enter, .. } => Ok(enter),
    }
}

fn reach_of(m: &Model, name: &SessionName) -> Result<Reach, Refusal> {
    m.snapshot()
        .and_then(|s| s.entry(name))
        .map(|(_, e)| m.reach(e))
        .ok_or(Refusal::Gone)
}

/// What every way of reaching `name` does first: closes whatever is open
/// over the list, puts the cursor on it, and says what `⏎` would do there,
/// or why nothing can.
fn target(m: &mut Model, name: &SessionName) -> Result<Enter, Refusal> {
    let reach = reach_of(m, name)?;
    focus_on(m, name);
    admit(m, name, reach)
}

fn focus_on(m: &mut Model, name: &SessionName) {
    m.overlay = Overlay::None;
    m.peek = None;
    m.set_cursor(Cursor::Entry(name.clone()));
    m.preview_at = None;
}

/// Selects `name` and shows it in the pane. Keys stay in NAV.
fn select(m: &mut Model, name: &SessionName) -> Vec<Effect> {
    match target(m, name) {
        Ok(_) => show(m, name),
        Err(refusal) => {
            refusal.say(m, name);
            Vec::new()
        }
    }
}

/// What `select` does, starting `name` first when it isn't running.
fn switch_to(m: &mut Model, name: &SessionName) -> Vec<Effect> {
    match target(m, name) {
        Ok(Enter::Attach) => show(m, name),
        Ok(
            enter @ (Enter::Await(_)
            | Enter::Restart(_)
            | Enter::Resurrect
            | Enter::Start(_)
            | Enter::Refused(_)),
        ) => open(m, name, enter, Checked::Preview),
        Err(refusal) => {
            refusal.say(m, name);
            Vec::new()
        }
    }
}

fn show(m: &mut Model, name: &SessionName) -> Vec<Effect> {
    let connecting = matches!(&m.pane, Pane::Connecting { name: waiting, .. } if waiting == name);
    m.downgrade_pending(name);
    if connecting {
        return Vec::new();
    }
    if m.attachable(name) && m.elsewhere(name) {
        return stay_elsewhere(m, name);
    }
    show_selected(m).into_iter().collect()
}

/// Types into `name`, or moves here when asked to.
fn activate(m: &mut Model, name: &SessionName, entering: Entering) -> Vec<Effect> {
    let enter = match target(m, name) {
        Ok(enter) => enter,
        Err(refusal) => {
            refusal.say(m, name);
            return Vec::new();
        }
    };
    if m.elsewhere(name) {
        if matches!(enter, Enter::Attach) {
            return match entering {
                Entering::MoveHere => {
                    let landing = entering.from(m.panel.seat());
                    attach(m, name.clone(), landing)
                }
                Entering::Enter => stay_elsewhere(m, name),
            };
        }
        m.set_pane(Pane::Empty);
    }
    if m.pane.connection().is_some_and(|c| &c.name == name) {
        return enter_agent(m);
    }
    let from = m.panel.seat();
    open(m, name, enter, Checked::Enter { from })
}

/// Attaches to `name`, starting it first when it isn't running.
fn open(m: &mut Model, name: &SessionName, enter: Enter, then: Checked) -> Vec<Effect> {
    match enter {
        Enter::Attach => vec![check_first(m, name, then)],
        Enter::Await(ticket) => {
            await_client(m, name, ticket, then.into());
            Refusal::Starting.say(m, name);
            Vec::new()
        }
        Enter::Resurrect => {
            let ticket = connecting(m, name, then.into());
            start_reached(m, name, Starting::Asked(ticket));
            vec![Effect::Job(Job::Resurrect {
                name: name.clone(),
                ticket,
            })]
        }
        Enter::Start(at) => {
            let ticket = connecting(m, name, then.into());
            start_at(m, name, at, ticket, "starting")
        }
        Enter::Refused(why) => {
            m.set_pane(Pane::Empty);
            m.error(why);
            Vec::new()
        }
        Enter::Restart(at) => {
            let ticket = connecting(m, name, then.into());
            start_at(m, name, at, ticket, "resurrecting")
        }
    }
}

/// The user went on to something else, so what a closed box started doesn't
/// take the selection when it shows.
fn stop_waiting(m: &mut Model) {
    m.follow
        .take_if(|follow| matches!(follow, Follow::Started { .. } | Follow::Moved { .. }));
}

fn on_key(m: &mut Model, key: KeyEvent) -> Vec<Effect> {
    if !matches!(m.overlay, Overlay::None) {
        return on_overlay_key(m, key);
    }
    stop_waiting(m);
    if m.peek.is_none()
        && let Some(chord) = chord_pressed(m, &key)
    {
        return chord;
    }
    if let Some(c) = m.pane.connection_mut() {
        c.drag = None;
    }
    if let Some(c) = m.pane.connection_mut().filter(|c| c.mode == Mode::Agent) {
        if m.keys.leaves_agent(&key) {
            let name = c.name.clone();
            back_to_nav(m, name);
        } else {
            c.term.reset_scrollback();
            return vec![Effect::Pty {
                to: c.name.clone(),
                bytes: encode_key(key, c.term.modes()),
            }];
        }
        return Vec::new();
    }
    if m.peek.is_none() && m.keys.pressed(KeyField::Nav, &key) {
        return enter_selected(m);
    }
    nav_or_peek_command(m, &key).unwrap_or_default()
}

const SEND_MOVED: &str = "send is s now";

/// The peek float reads the terminal and passes nothing to it.
/// What `code` does in the peek, or `None` when nothing is bound to it.
fn peek_command(m: &mut Model, code: KeyCode) -> Option<Vec<Effect>> {
    let name = m.peek_name()?.clone();
    match code {
        KeyCode::Esc | KeyCode::Char('v') => m.peek = None,
        KeyCode::Char('s') => {
            open_talk(m, &name, None);
        }
        KeyCode::Char('t') => m.info(SEND_MOVED),
        KeyCode::Char('i') | KeyCode::Enter => return Some(activate(m, &name, Entering::Enter)),
        _ => return None,
    }
    Some(Vec::new())
}

/// `e` on a subagent row: its whole transcript, in the agent's checkout.
fn edit_transcript(m: &mut Model) -> Option<Vec<Effect>> {
    let key = m.subagent_selected()?;
    let root = selected_root(m)?;
    match m.watched(&key).and_then(|w| w.watch.log.as_ref()) {
        Some(Ok(Some(detail))) if !detail.transcript.as_str().is_empty() => {
            Some(vec![Effect::Edit(Open::File {
                root,
                file: detail.transcript.path().to_path_buf(),
            })])
        }
        _ => {
            m.info("no transcript for this subagent yet");
            Some(Vec::new())
        }
    }
}

/// Copies `text` to the clipboard and says so.
fn copy(m: &mut Model, text: String) -> Vec<Effect> {
    if text.is_empty() {
        m.info("nothing to copy");
        return Vec::new();
    }
    let shown: String = text
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(40)
        .collect();
    m.info(format!("copied {shown}"));
    vec![Effect::Copy(text)]
}

/// The commit or non-HEAD branch the diff in [0] is of, when it is one.
pub fn commit_rev(m: &Model) -> Option<crate::review::Rev> {
    match m.hover() {
        Some(crate::document::Hover::Commit(key)) => {
            Some(crate::review::Rev::Commit(key.commit.sha))
        }
        Some(
            crate::document::Hover::Diff(DiffKey { of, .. })
            | crate::document::Hover::Folder(FolderKey { of, .. }),
        ) => of.range().cloned().map(Into::into),
        _ => None,
    }
}

/// Puts a comment on `lines` into `to`'s draft, replacing the one that is
/// already on the first of them. Empty text deletes that one instead.
fn add_comment(
    m: &mut Model,
    to: &SessionName,
    lines: &[crate::review::LineInfo],
    text: &str,
    rev: Option<crate::review::Rev>,
) {
    let refs: Vec<&crate::review::LineInfo> = lines.iter().collect();
    let Some(comment) = crate::review::Comment::on(&refs, rev.as_ref(), text.trim()) else {
        return;
    };
    if let Some(c) = agent_core::names::first_control(text) {
        m.info(format!(
            "the comment has a control character ({c:?}) · Esc closes"
        ));
        m.overlay = Overlay::Comment(CommentDraft {
            to: to.clone(),
            lines: lines.to_vec(),
            text: Message::from(text),
            rev,
        });
        return;
    }
    let at = m.draft(to).iter().position(|c| c.same_place(&comment));
    match (at, text.trim().is_empty()) {
        (None, true) => {
            m.info("type a comment first · Esc closes");
            m.overlay = Overlay::Comment(CommentDraft {
                to: to.clone(),
                lines: lines.to_vec(),
                text: Message::default(),
                rev,
            });
            return;
        }
        (Some(i), true) => {
            m.track(to).draft.remove(i);
        }
        (Some(i), false) => m.track(to).draft[i] = comment,
        (None, false) => m.track(to).draft.push(comment),
    }
    m.diff_view.anchor = None;
    let n = m.draft(to).len();
    m.info(format!(
        "{} drafted for {} · s sends them",
        agent_core::contents::plural(n, "comment", "comments"),
        m.called(to)
    ));
}

/// Opens the comment box on the cursor's lines, filled with the comment
/// already on them.
fn open_comment(m: &mut Model) {
    let Some(name) = m.selected_entry().map(|e| e.name().clone()) else {
        return;
    };
    let (from, to) = m.diff_view.span();
    let lines: Vec<crate::review::LineInfo> = m
        .docs
        .lines()
        .get(from..=to)
        .unwrap_or_default()
        .iter()
        .filter(|l| l.selectable())
        .cloned()
        .collect();
    let Some(first) = lines.first() else {
        return;
    };
    let rev = commit_rev(m);
    let existing = m
        .draft(&name)
        .iter()
        .find(|c| c.covers(first, rev.as_ref()));
    m.overlay = Overlay::Comment(CommentDraft {
        to: name,
        text: existing.map_or_else(Message::default, |c| Message::from(c.text.as_str())),
        lines,
        rev,
    });
}

fn scroll_page(m: &mut Model, code: KeyCode) {
    let page = m.doc_half_page() * 2;
    m.docs.scroll_by(if code == KeyCode::PageDown {
        page
    } else {
        -page
    });
    m.follow_page();
}

fn put_line_cursor(m: &mut Model, to: Option<usize>) {
    if let Some(to) = to {
        m.diff_view.cursor = to;
        m.reveal_line();
    }
}

/// Keys for [0] while it reads the branch: a cursor over its commits and
/// uncommitted files, `⏎` into one's diff and `e` on a file.
fn branch_key(m: &mut Model, code: KeyCode) -> Option<Vec<Effect>> {
    if let (Some(crate::document::Hover::WholeStack(_)), KeyCode::Char('o')) = (m.hover(), code) {
        return Some(open_branch_pr(m));
    }
    if !m.hover()?.is_branch_page() {
        return None;
    }
    if code == KeyCode::Char('o') {
        return Some(open_branch_url(m));
    }
    if code == KeyCode::Char('e') && !m.branch_is_head() {
        m.info("e opens the checked-out branch");
        return Some(Vec::new());
    }
    let lines = m.docs.lines();
    if lines.is_empty() {
        return None;
    }
    let at = m.diff_view.cursor;
    if let Some(key) = CursorKey::of(code) {
        let to = crate::review::moved(lines, at, key);
        put_line_cursor(m, to);
        return Some(Vec::new());
    }
    match code {
        KeyCode::Enter => {
            let line = lines.get(at)?;
            m.opened = Some(match &line.kind {
                crate::review::LineKind::Commit(sha) => crate::model::Opened::Commit(Commit {
                    sha: sha.clone(),
                    subject: line.text.clone(),
                }),
                crate::review::LineKind::Entry(state) => crate::model::Opened::File {
                    path: line.path.clone(),
                    state: *state,
                },
                crate::review::LineKind::Link(_)
                | crate::review::LineKind::Check { .. }
                | crate::review::LineKind::Thread { .. }
                | crate::review::LineKind::Header
                | crate::review::LineKind::Added
                | crate::review::LineKind::Removed
                | crate::review::LineKind::Context => return Some(Vec::new()),
            });
            m.diff_view.owner = None;
            Some(Vec::new())
        }
        KeyCode::Char('y') => {
            let line = lines.get(at)?;
            let text = match &line.kind {
                crate::review::LineKind::Link(url) => url.to_string(),
                crate::review::LineKind::Check { quote, url }
                | crate::review::LineKind::Thread { quote, url } => url
                    .as_ref()
                    .map_or_else(|| quote.clone(), WebLink::to_string),
                crate::review::LineKind::Commit(sha) => sha.to_string(),
                crate::review::LineKind::Header
                | crate::review::LineKind::Entry(_)
                | crate::review::LineKind::Added
                | crate::review::LineKind::Removed
                | crate::review::LineKind::Context => line.path.to_string_lossy().into_owned(),
            };
            Some(copy(m, text))
        }
        KeyCode::Char('e') => {
            let line = lines.get(at)?;
            if !matches!(line.kind, crate::review::LineKind::Entry(_)) {
                return None;
            }
            let root = selected_root(m)?;
            Some(vec![Effect::Edit(Open::File {
                root,
                file: line.path.clone(),
            })])
        }
        KeyCode::PageDown | KeyCode::PageUp => {
            scroll_page(m, code);
            Some(Vec::new())
        }
        _ => None,
    }
}

/// `e` on a diff line: the checkout's file at that line. A commit's lines
/// aren't the checkout's, so there it says so instead.
fn edit_line(m: &mut Model) -> Option<Vec<Effect>> {
    if commit_rev(m).is_some() {
        m.info("e opens the checkout, not a commit");
        return Some(Vec::new());
    }
    let root = selected_root(m)?;
    let line = m.docs.lines().get(m.diff_view.cursor)?;
    Some(vec![Effect::Edit(Open::At {
        root,
        file: line.path.clone(),
        line: line.edit,
    })])
}

/// `J` and `K` in a diff: the next or previous file, in [3] when [0] shows
/// one file and in the diff itself when it shows several.
fn jump_file(m: &mut Model, direction: Direction) -> Vec<Effect> {
    let none = match direction {
        Direction::Forward => "last file",
        Direction::Back => "first file",
    };
    if matches!(m.hover(), Some(crate::document::Hover::Diff(_))) {
        if !m.step_file(direction) {
            m.info(none);
        }
        return Vec::new();
    }
    let at = m.diff_view.cursor;
    match crate::review::file(m.docs.lines(), at, direction) {
        Some(to) => {
            m.diff_view.cursor = to;
            m.diff_view.anchor = None;
            m.reveal_line();
        }
        None => m.info(none),
    }
    Vec::new()
}

/// Keys for [0] while it reads a diff: the line cursor, hunk jumps and
/// editing at the line. `None` leaves the key to the plain document keys.
fn diff_key(m: &mut Model, code: KeyCode) -> Option<Vec<Effect>> {
    if !m.hover()?.is_diff() {
        return None;
    }
    let lines = m.docs.lines();
    if lines.is_empty() {
        return None;
    }
    let at = m.diff_view.cursor;
    if let Some(key) = CursorKey::of(code) {
        let to = crate::review::moved(lines, at, key);
        put_line_cursor(m, to);
        return Some(Vec::new());
    }
    let to = match code {
        KeyCode::Char(']') => crate::review::hunk(lines, at, Direction::Forward),
        KeyCode::Char('[') => crate::review::hunk(lines, at, Direction::Back),
        KeyCode::PageDown | KeyCode::PageUp => {
            scroll_page(m, code);
            return Some(Vec::new());
        }
        KeyCode::Char('c') => {
            open_comment(m);
            return Some(Vec::new());
        }
        KeyCode::Char('y') => {
            let (from, to) = m.diff_view.span();
            let selected: Vec<&crate::review::LineInfo> = lines
                .get(from..=to)
                .unwrap_or_default()
                .iter()
                .filter(|l| l.selectable())
                .collect();
            let text = if m.diff_view.anchor.is_some() {
                selected
                    .iter()
                    .map(|l| l.text.chars().skip(1).collect::<String>())
                    .collect::<Vec<_>>()
                    .join("\n")
            } else {
                let line = lines.get(at)?;
                crate::review::label(&line.path, commit_rev(m).as_ref(), &[line])
            };
            m.diff_view.anchor = None;
            return Some(copy(m, text));
        }
        KeyCode::Char('V') => {
            m.diff_view.anchor = match m.diff_view.anchor {
                Some(_) => None,
                None => Some(at),
            };
            return Some(Vec::new());
        }
        KeyCode::Char('J') => return Some(jump_file(m, Direction::Forward)),
        KeyCode::Char('K') => return Some(jump_file(m, Direction::Back)),
        KeyCode::Char('e') => return edit_line(m),
        _ => return None,
    };
    put_line_cursor(m, to);
    Some(Vec::new())
}

/// Scrolls [0] so the log entry `entry` of `key` shows, as the last draw
/// laid it out.
fn reveal_entry(areas: &Areas, docs: &mut Documents, key: &LogKey, entry: &EntryKey) {
    if let Some(main) = areas.main.as_ref().filter(|a| a.nav.as_ref() == Some(key)) {
        main.reveal_entry(docs, entry);
    }
}

/// The checkout, title and file name for writing the log `key` names out
/// for `$EDITOR`.
fn transcript_target(m: &Model, key: &LogKey) -> Option<(PathBuf, String, String)> {
    let root = selected_root(m)?;
    Some(match key {
        LogKey::Subagent((name, id)) => {
            let title = m.subagent_label(id).unwrap_or("subagent").to_string();
            (root, title, format!("{}-{}", name.as_str(), id.as_str()))
        }
        LogKey::Activity(name) => (
            root,
            format!("Activity · {}", m.called(name)),
            format!("{}-activity", name.as_str()),
        ),
    })
}

/// Takes [0] where the entry `⏎` was pressed on points, and says why when
/// it can't.
fn follow(m: &mut Model, jump: crate::log::Jump) -> Vec<Effect> {
    let Some(spot) = m.activity_spot() else {
        return Vec::new();
    };
    let result = match jump {
        crate::log::Jump::Subagent(id) => m.open_subagent(spot, &id),
        crate::log::Jump::File(path) => m.open_diff(spot, &path),
    };
    if let Err(missing) = result {
        m.info(missing.to_string());
    }
    Vec::new()
}

/// How a key that moves the cursor over a log moves the document with it.
enum Motion {
    Down { follow: bool },
    Up,
    Start,
    End,
}

/// What a key does to an open log, worked out while the log is borrowed.
enum Step {
    Moved { to: EntryKey, motion: Motion },
    Stayed,
    Page,
    Follow(crate::log::Jump),
    Folded,
    Copy(String),
    Edit(Vec<Effect>),
}

/// Keys for [0] while it reads a log, a subagent's or the current activity: the
/// entry cursor, folds, the transcript in the editor and, in an activity, `⏎`
/// on a call or file that leads somewhere. `None` leaves the key to the
/// plain document keys.
fn read_log(m: &mut Model, code: KeyCode) -> Option<Vec<Effect>> {
    let key = m.open_log()?;
    let editing = if code == KeyCode::Char('e') {
        transcript_target(m, &key)
    } else {
        None
    };
    let mut nav = m.nav(&key)?.clone();
    let step = {
        let contents = m.contents(&key)?;
        let at = contents.at(&nav)?;
        key_step(code, &contents, at, &mut nav, editing)?
    };
    *m.nav_mut(&key)? = nav;
    Some(match step {
        Step::Moved { to, motion } => {
            match motion {
                Motion::Down { follow } => {
                    if follow {
                        m.docs.scroll_to_end();
                    }
                    reveal_entry(&m.areas, &mut m.docs, &key, &to);
                }
                Motion::Up => {
                    reveal_entry(&m.areas, &mut m.docs, &key, &to);
                    m.docs.pause();
                }
                Motion::Start => m.docs.scroll_to_start(),
                Motion::End => m.docs.scroll_to_end(),
            }
            Vec::new()
        }
        Step::Stayed | Step::Folded => Vec::new(),
        Step::Page => {
            scroll_page(m, code);
            Vec::new()
        }
        Step::Follow(jump) => follow(m, jump),
        Step::Copy(text) => copy(m, text),
        Step::Edit(effects) => effects,
    })
}

fn key_step(
    code: KeyCode,
    contents: &crate::log::Contents<'_>,
    at: usize,
    nav: &mut Nav,
    editing: Option<(PathBuf, String, String)>,
) -> Option<Step> {
    let last = contents.last()?;
    let entries = &contents.entries;
    let down = |to: usize| Motion::Down {
        follow: contents.running && to >= last,
    };
    let moved = CursorKey::of(code).map(|key| match key {
        CursorKey::Down => {
            let to = (at + 1).min(last);
            (to, down(to))
        }
        CursorKey::Up => (at.saturating_sub(1), Motion::Up),
        CursorKey::First => (0, Motion::Start),
        CursorKey::Last => (last, Motion::End),
    });
    let (to, motion) = match moved {
        Some(moved) => moved,
        None => match code {
            KeyCode::Char(']') => match Direction::Forward.next_start(&contents.phases(), at) {
                Some(to) => (to, down(to)),
                None => return Some(Step::Stayed),
            },
            KeyCode::Char('[') => match Direction::Back.next_start(&contents.phases(), at) {
                Some(to) => (to, Motion::Up),
                None => return Some(Step::Stayed),
            },
            KeyCode::PageDown | KeyCode::PageUp => return Some(Step::Page),
            KeyCode::Enter => {
                let entry_key = entries[at].1.clone();
                nav.cursor = Some(entry_key.clone());
                if let Some(jump) = contents.jump() {
                    return Some(Step::Follow(jump.clone()));
                }
                nav.toggle(entry_key);
                return Some(Step::Folded);
            }
            KeyCode::Char('=') => {
                nav.all = true;
                return Some(Step::Folded);
            }
            KeyCode::Char('-') => {
                nav.all = false;
                nav.open.clear();
                return Some(Step::Folded);
            }
            KeyCode::Char('y') => {
                nav.cursor = Some(entries[at].1.clone());
                return Some(Step::Copy(crate::log::entry_text(&entries[at].0)));
            }
            KeyCode::Char('e') => {
                return Some(Step::Edit(edit_log(&contents.source, editing?, at)));
            }
            _ => return None,
        },
    };
    let to_key = entries[to].1.clone();
    nav.cursor = Some(to_key.clone());
    Some(Step::Moved { to: to_key, motion })
}

/// Opens the log as Markdown at its entry number `at`.
fn edit_log(
    source: &crate::log::Source<'_>,
    (root, title, name): (PathBuf, String, String),
    at: usize,
) -> Vec<Effect> {
    let (text, starts) = source.markdown(&title);
    let line = starts.get(at).copied().unwrap_or(NonZeroUsize::MIN);
    vec![Effect::Edit(Open::Transcript {
        root,
        name,
        text,
        line,
        kind: Document::Markdown,
    })]
}

/// Keys that choose the panel `j`/`k` act on, and those a panel gives its
/// own meaning. `None` leaves the key to NAV.
fn on_panel_key(m: &mut Model, code: KeyCode) -> Option<Vec<Effect>> {
    if m.main_focused() {
        return on_document_key(m, code);
    }
    if let Some(effects) = focus_key(m, code) {
        return Some(effects);
    }
    match m.panel.list() {
        Listed::Agents => agents_key(m, code),
        Listed::Agent { .. } => activity_key(m, code),
        Listed::Changes => changes_key(m, code),
    }
}

/// [0]'s keys. The panel numbers hand the keys to a list panel, so they
/// leave [0] first.
fn on_document_key(m: &mut Model, code: KeyCode) -> Option<Vec<Effect>> {
    if code == KeyCode::Char('y')
        && let Some(crate::document::Hover::Activity(name)) = m.hover()
        && !m.activity_has_log(&name)
    {
        let message = m
            .selected_entry()
            .and_then(|e| crate::view::activity_message(m, e));
        let Some(text) = message else {
            let called = m.called(&name);
            m.info(format!("{called} has no message to copy"));
            return Some(Vec::new());
        };
        return Some(copy(m, text));
    }
    if matches!(code, KeyCode::Esc | KeyCode::Backspace)
        && m.diff_view.anchor.is_some()
        && m.hover().is_some_and(|hover| hover.is_diff())
    {
        m.diff_view.anchor = None;
        return Some(Vec::new());
    }
    if matches!(code, KeyCode::Esc | KeyCode::Backspace) && m.opened.take().is_some() {
        m.diff_view.owner = None;
        return Some(Vec::new());
    }
    if matches!(code, KeyCode::Esc | KeyCode::Backspace) && m.return_to_activity() {
        return Some(Vec::new());
    }
    if let Some(effects) = read_log(m, code)
        .or_else(|| diff_key(m, code))
        .or_else(|| branch_key(m, code))
    {
        return Some(effects);
    }
    if let Some(key) = CursorKey::of(code) {
        match key {
            CursorKey::Down => m.docs.scroll_by(1),
            CursorKey::Up => m.docs.scroll_by(-1),
            CursorKey::First => m.docs.scroll_to_start(),
            CursorKey::Last => m.docs.scroll_to_end(),
        }
        return Some(Vec::new());
    }
    match code {
        KeyCode::Esc | KeyCode::Backspace => m.panel.leave_document(),
        KeyCode::Char('1' | '2' | '3') => {
            m.panel.leave_document();
            return focus_key(m, code);
        }
        KeyCode::PageDown => m.docs.scroll_by(m.doc_half_page() * 2),
        KeyCode::PageUp => m.docs.scroll_by(-m.doc_half_page() * 2),
        KeyCode::Enter => {}
        _ => return None,
    }
    Some(Vec::new())
}

/// The keys that move the keys between the panels.
fn focus_key(m: &mut Model, code: KeyCode) -> Option<Vec<Effect>> {
    if matches!(code, KeyCode::Esc | KeyCode::Backspace)
        && matches!(m.panel.list(), Listed::Changes)
        && m.pop_drill()
    {
        return Some(Vec::new());
    }
    match (code, m.panel.list()) {
        (
            KeyCode::Esc | KeyCode::Backspace | KeyCode::Char('1'),
            Listed::Agent { .. } | Listed::Changes,
        ) => {
            m.panel = Panel::Agents;
        }
        (KeyCode::Char('1'), Listed::Agents) => {}
        (KeyCode::Char('2'), _) if m.selected_entry().is_none() => {
            m.info(says("select an agent to see it"));
        }
        (KeyCode::Char('2'), _)
            if m.selected_entry()
                .is_some_and(|e| m.activity(e.name()).is_none()) =>
        {
            m.info(format!(
                "no activity recorded · r restarts it through {}",
                agent_core::command::name()
            ));
        }
        (KeyCode::Char('2'), _) => m.panel = Panel::activity(),
        (KeyCode::Char('3'), _) if m.selected_entry().is_none() => {
            m.info(says("select an agent to see its changes"));
        }
        (KeyCode::Char('3'), _) if m.require_room().is_err() => {
            m.info(Missing::Room.to_string());
        }
        (KeyCode::Char('3'), _) => {
            m.enter_changes();
            return Some(request_branch_log(m).into_iter().collect());
        }
        _ => return None,
    }
    Some(Vec::new())
}

/// Opens the document under the list panel's cursor.
fn open_document(m: &mut Model) -> Vec<Effect> {
    m.focus_document();
    m.opened = None;
    Vec::new()
}

fn agents_key(m: &mut Model, code: KeyCode) -> Option<Vec<Effect>> {
    match code {
        KeyCode::Char('0') => m
            .selected_entry()
            .map(|e| e.name().clone())
            .map(|name| select(m, &name)),
        KeyCode::Char('V') => {
            marks::toggle(m);
            Some(Vec::new())
        }
        KeyCode::Char('-') => Some(set_group(m, Fold::Closed)),
        KeyCode::Char('=') => Some(set_group(m, Fold::Open)),
        KeyCode::Esc => {
            marks::clear(m);
            Some(Vec::new())
        }
        _ => None,
    }
}

fn set_group(m: &mut Model, to: Fold) -> Vec<Effect> {
    let Some((group, fold)) = m.selected_group() else {
        match m.view {
            View::Overview if m.cursor().is_some() => m.info("one row has nothing to collapse"),
            View::Overview => {}
            View::NeedsYou(_) | View::Focus | View::Pinned => {
                m.info("only the agents tab collapses");
            }
        }
        return Vec::new();
    };
    let job = match (fold, to) {
        (Fold::Open, Fold::Closed) => {
            m.closed.insert(group.clone());
            Job::CloseGroup(group)
        }
        (Fold::Closed, Fold::Open) => {
            m.closed.remove(&group);
            Job::OpenGroup(group)
        }
        (Fold::Open, Fold::Open) | (Fold::Closed, Fold::Closed) => return Vec::new(),
    };
    vec![Effect::Job(job)]
}

fn activity_key(m: &mut Model, code: KeyCode) -> Option<Vec<Effect>> {
    match code {
        KeyCode::Enter | KeyCode::Char('0') if m.hover().is_some() => Some(open_document(m)),
        KeyCode::Enter => {
            say_why_nothing_opens(m);
            Some(Vec::new())
        }
        KeyCode::Char('e') => edit_transcript(m),
        _ => None,
    }
}

/// `⏎` in [2] or [3] never goes on to the agent.
fn say_why_nothing_opens(m: &mut Model) {
    let hovered = || match m.hover()? {
        Hover::Unbased(_, branch, Unbased::NoBase) => {
            Some(format!("{branch} has no base to compare with"))
        }
        Hover::Unbased(_, _, why @ Unbased::Unfetched(_)) => Some(why.to_string()),
        Hover::Missing(_, missing) => Some(missing.to_string()),
        _ => None,
    };
    let why = crate::view::vacancy(m).or_else(hovered);
    if let Some(why) = why {
        m.info(why);
    }
}

fn copy_selected_commit(m: &mut Model) -> Option<Vec<Effect>> {
    let crate::document::Hover::Commit(key) = m.hover()? else {
        return None;
    };
    Some(copy(m, key.commit.sha.to_string()))
}

fn open_branch_url(m: &mut Model) -> Vec<Effect> {
    use crate::review::LineKind;

    let line = m.docs.lines().get(m.diff_view.cursor);
    let link = line.and_then(|line| match &line.kind {
        LineKind::Link(url) => Some(("opening PR", url.clone())),
        LineKind::Check { url, .. } => Some(("opening check", url.clone()?)),
        LineKind::Thread { url, .. } => Some(("opening thread", url.clone()?)),
        LineKind::Header
        | LineKind::Commit(_)
        | LineKind::Entry(_)
        | LineKind::Added
        | LineKind::Removed
        | LineKind::Context => None,
    });
    let Some((says, url)) = link else {
        return open_branch_pr(m);
    };
    m.info(says);
    vec![Effect::OpenUrl(url)]
}

/// The stack's page while [0] shows the whole stack and the forge has one.
fn open_branch_pr(m: &mut Model) -> Vec<Effect> {
    if let Some(stack) = m.stack_link().cloned() {
        m.info("opening the stack");
        return vec![Effect::OpenUrl(stack)];
    }
    let Some(pr) = m.selected_branch_pr() else {
        m.info("no pull request for this branch");
        return Vec::new();
    };
    let number = pr.pr.number;
    let url = pr.url.clone();
    m.info(format!("opening #{number}"));
    vec![Effect::OpenUrl(url)]
}

fn is_deleted_in_worktree(state: FileState) -> bool {
    matches!(
        state,
        FileState::Staged(Edit::Deleted)
            | FileState::Unstaged(Edit::Deleted)
            | FileState::Both {
                unstaged: Edit::Deleted,
                ..
            }
    )
}

fn edit_needs_checkout(branch: &BranchName) -> String {
    format!("check out {branch} to edit its files")
}

/// Why git can't read the checkout whose files [3] lists.
fn checkout_trouble(m: &Model) -> Option<String> {
    match m.place() {
        ChangesAt::Tab(ChangesTab::Files) | ChangesAt::Drilled(ChangesDrill::Head { .. }) => {
            let why = m.facts_trouble(m.selected_entry()?.name())?;
            Some(why.first_line(m))
        }
        ChangesAt::Tab(ChangesTab::Branches | ChangesTab::Commits)
        | ChangesAt::Drilled(ChangesDrill::Range { .. } | ChangesDrill::Commit { .. }) => None,
    }
}

fn edit_listed(m: &mut Model) -> Option<Vec<Effect>> {
    if let Some(why) = checkout_trouble(m) {
        m.error(why);
        return Some(Vec::new());
    }
    if let Some(ChangesDrill::Range { range, .. }) = m.place().drill() {
        let why = edit_needs_checkout(&range.head);
        m.info(why);
        return Some(Vec::new());
    }
    if let Some(folder) = m.folder_under_cursor() {
        let root = m.selected_entry()?.path()?.to_path_buf();
        return Some(vec![Effect::Edit(Open::Checkout(root.join(&folder.path)))]);
    }
    if m.place().drill().is_none() {
        let (root, file) = m.file_under_cursor()?;
        return Some(vec![Effect::Edit(Open::File { root, file })]);
    }
    let (root, change) = m.change_under_cursor()?;
    let deleted_in_pending = m
        .selected_entry()
        .and_then(|e| m.facts(e.name()))
        .is_some_and(|facts| {
            facts
                .pending
                .iter()
                .any(|c| c.path == change.path && is_deleted_in_worktree(c.state()))
        });
    if is_deleted_in_worktree(change.state()) || deleted_in_pending {
        m.info(format!(
            "{} is not in the working tree",
            change.path.display()
        ));
        return Some(Vec::new());
    }
    Some(vec![Effect::Edit(Open::File {
        root,
        file: change.path,
    })])
}

fn switch_shows(m: &mut Model) {
    let Some(entry) = m.selected_entry() else {
        return;
    };
    let name = entry.name().clone();
    match m.other_shows() {
        Ok(shows) => m.track(&name).branch_shows = shows,
        Err(why) => m.info(why.to_string()),
    }
}

fn changes_key(m: &mut Model, code: KeyCode) -> Option<Vec<Effect>> {
    if !m.place().lists_files() {
        return match code {
            KeyCode::Char(c @ ('-' | '=')) if m.place().is(ChangesTab::Branches) => {
                let (to, nothing) = match c {
                    '-' => (Fold::Closed, "nothing to collapse here"),
                    _ => (Fold::Open, "nothing to expand here"),
                };
                match m.branch_fold() {
                    Some((what, fold)) if fold != to => m.fold_branches(what, to),
                    Some(_) => {}
                    None => m.info(nothing),
                }
                Some(Vec::new())
            }
            KeyCode::Char('S') if m.place().is(ChangesTab::Branches) => {
                switch_shows(m);
                Some(Vec::new())
            }
            KeyCode::Enter => {
                if m.place().is(ChangesTab::Branches)
                    && !matches!(m.hover(), Some(Hover::WholeStack(_)))
                    && let Some(BranchRow::Stack { .. } | BranchRow::Finished { .. }) =
                        m.selected_branch_row()
                    && let Some((what, fold)) = m.branch_fold()
                {
                    m.fold_branches(what, fold.toggled());
                    return Some(Vec::new());
                }
                if let Some((repo, range)) = m.drill_into_selected() {
                    return Some(
                        request_range_changes_for(m, repo, range)
                            .into_iter()
                            .collect(),
                    );
                }
                if m.place().drill().is_none() {
                    say_why_nothing_opens(m);
                }
                Some(Vec::new())
            }
            KeyCode::Char('0') if m.hover().is_some() => Some(open_document(m)),
            KeyCode::Char('o') if m.place().is(ChangesTab::Branches) => Some(open_branch_pr(m)),
            KeyCode::Char('X') if m.place().is(ChangesTab::Branches) => deleting::request(m),
            KeyCode::Char('y') if m.place().is(ChangesTab::Commits) => copy_selected_commit(m),
            KeyCode::Char('e')
                if m.selected_entry().is_some_and(|e| e.checkout().is_some())
                    && !(m.place().is(ChangesTab::Branches) && m.branch_is_head()) =>
            {
                let why = match m.selected_branch_row() {
                    _ if m.place().is(ChangesTab::Commits) => crate::view::vacancy(m)
                        .unwrap_or_else(|| {
                            "a commit has no file to edit · ⏎ lists its files".to_string()
                        }),
                    Some(BranchRow::Missing(missing, _)) => missing.to_string(),
                    Some(row) => match row.name() {
                        Some(branch) => edit_needs_checkout(branch),
                        None => "no branch here to edit".to_string(),
                    },
                    None => "no branch to edit".to_string(),
                };
                m.info(why);
                Some(Vec::new())
            }
            _ => None,
        };
    }
    match code {
        KeyCode::Enter if m.folder_under_cursor().is_some() => m.toggle_folder(),
        KeyCode::Char('`') => m.toggle_changes_view(),
        KeyCode::Char('-' | '=')
            if m.changes_view == ChangesView::Flat && m.changes_list() == ChangesList::Files =>
        {
            m.info("the flat list has no folders · ` shows the tree");
        }
        KeyCode::Char(c @ ('-' | '=')) => m.fold_all(c == '-'),
        KeyCode::Enter | KeyCode::Char('0') if m.hover().is_some() => {
            return Some(open_document(m));
        }
        KeyCode::Char('e') => return edit_listed(m),
        KeyCode::Enter => say_why_nothing_opens(m),
        _ => return None,
    }
    Some(Vec::new())
}

fn has_tabs(m: &Model) -> bool {
    matches!(m.panel, Panel::Agents | Panel::Agent { .. })
        || (matches!(m.panel, Panel::Changes)
            && m.place().drill().is_none()
            && m.changes_list() == ChangesList::Files)
}

fn cycle_tab(m: &mut Model, direction: Direction) -> Vec<Effect> {
    match m.panel {
        Panel::Agents => {
            m.cycle_view(direction);
            Vec::new()
        }
        Panel::Agent { .. } => {
            m.toggle_activity_tab();
            Vec::new()
        }
        Panel::Changes => {
            m.cycle_changes_tab(direction);
            request_branch_log(m).into_iter().collect()
        }
        Panel::Main(..) => Vec::new(),
    }
}

/// The left panels in the order `h` and `l` cycle them.
#[derive(Clone, Copy)]
enum Slot {
    Agents,
    Activity,
    Changes,
}

impl Slot {
    const ALL: [Self; 3] = [Self::Agents, Self::Activity, Self::Changes];

    fn digit(self) -> char {
        match self {
            Self::Agents => '1',
            Self::Activity => '2',
            Self::Changes => '3',
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Agents => 0,
            Self::Activity => 1,
            Self::Changes => 2,
        }
    }
}

fn panel_focusable(m: &Model, slot: Slot) -> bool {
    match slot {
        Slot::Agents => true,
        Slot::Activity => m
            .selected_entry()
            .is_some_and(|e| m.activity(e.name()).is_some()),
        Slot::Changes => m.change_rows() > 0 && m.work_room != WorkRoom::TooShort,
    }
}

fn cycle_panel(m: &mut Model, direction: Direction) -> Vec<Effect> {
    let current = match m.panel.list() {
        Listed::Agent { .. } => Slot::Activity,
        Listed::Changes => Slot::Changes,
        Listed::Agents => Slot::Agents,
    };
    let step = match direction {
        Direction::Forward => 1,
        Direction::Back => Slot::ALL.len() - 1,
    };
    let target = (1..=Slot::ALL.len())
        .map(|k| Slot::ALL[(current.index() + k * step) % Slot::ALL.len()])
        .find(|slot| panel_focusable(m, *slot))
        .unwrap_or(Slot::Agents);
    on_panel_key(m, KeyCode::Char(target.digit())).unwrap_or_default()
}

/// What `key` does in the peek while one is open, else in NAV, or `None`
/// when nothing is bound to it there.
pub(crate) fn nav_or_peek_command(m: &mut Model, key: &KeyEvent) -> Option<Vec<Effect>> {
    if m.peek.is_some() {
        peek_command(m, key.code)
    } else {
        nav_command(m, key)
    }
}

/// What `key` does in NAV, or `None` when nothing is bound to it here.
fn nav_command(m: &mut Model, key: &KeyEvent) -> Option<Vec<Effect>> {
    let selected = m.selected_entry().cloned();
    marks::bulk_key(m, key)
        .or_else(|| on_panel_key(m, key.code))
        .or_else(|| scroll_key(m, key))
        .or_else(|| view_key(m, key))
        .or_else(|| overlay_key(m, key, selected.as_ref()))
        .or_else(|| action_key(m, key, selected))
}

/// The nav key in NAV enters the selected agent: the request `⏎` makes, so
/// every check and refusal is `⏎`'s. A repo row or no selection does nothing.
fn enter_selected(m: &mut Model) -> Vec<Effect> {
    let Some(name) = m.selected_entry().map(|entry| entry.name().clone()) else {
        return Vec::new();
    };
    let intent = enter_intent(m, &name);
    activate(m, &name, intent)
}

/// Scrolls the previewed agent by half its screen: via SGR wheel notches when
/// the program asked for mouse reports, or via the terminal's main-screen
/// scrollback buffer otherwise. Returns `Some(effects)` when handled.
fn scroll_preview(m: &mut Model, direction: Direction) -> Option<Vec<Effect>> {
    let area = m.areas.terminal;
    let at = CellPos::within(
        area,
        Position::new(area.x + area.width / 2, area.y + area.height / 2),
    )?;
    let kind = match direction {
        Direction::Forward => MouseEventKind::ScrollDown,
        Direction::Back => MouseEventKind::ScrollUp,
    };
    let (name, modes) = match m.focus() {
        Focus::Nav(Some(c)) => (c.name.clone(), c.term.modes()),
        Focus::Nav(None) | Focus::Agent(_) | Focus::Overlay(_) => return None,
    };
    if let Some(notch) = encode_mouse(kind, at, modes) {
        let notches = (usize::from(area.height) / 2 / WHEEL_LINES).max(1);
        return Some(vec![Effect::Pty {
            to: name,
            bytes: notch.repeat(notches),
        }]);
    }
    if modes.screen == agent_term::Screen::Main
        && let Some(connection) = m.pane.connection_mut()
    {
        let half = isize::try_from(area.height / 2)
            .unwrap_or(isize::MAX)
            .max(1);
        let delta = match direction {
            Direction::Back => half,
            Direction::Forward => -half,
        };
        let before = connection.term.scroll(0);
        let after = connection.term.scroll(delta);
        if after != before {
            return Some(Vec::new());
        }
    }
    None
}

fn scroll_key(m: &mut Model, key: &KeyEvent) -> Option<Vec<Effect>> {
    if m.panel == Panel::Agents && !m.shows_document() {
        let direction = match key.code {
            KeyCode::Char('d') if ctrl(key, 'd') => Some(Direction::Forward),
            KeyCode::Char('u') if ctrl(key, 'u') => Some(Direction::Back),
            _ => None,
        };
        if let Some(effects) = direction.and_then(|direction| scroll_preview(m, direction)) {
            return Some(effects);
        }
    }
    if let Some(key) = CursorKey::of(key.code) {
        match key {
            CursorKey::Down => m.move_in_panel(1),
            CursorKey::Up => m.move_in_panel(-1),
            CursorKey::First => m.panel_to_edge(Edge::First),
            CursorKey::Last => m.panel_to_edge(Edge::Last),
        }
        return Some(Vec::new());
    }
    match key.code {
        KeyCode::Char('d') if ctrl(key, 'd') => half_page(m, Direction::Forward),
        KeyCode::Char('u') if ctrl(key, 'u') => half_page(m, Direction::Back),
        KeyCode::Char('J') if m.hover().is_some() => m.docs.scroll_by(SCROLL),
        KeyCode::Char('K') if m.hover().is_some() => m.docs.scroll_by(-SCROLL),
        KeyCode::PageDown => m.page_in_panel(m.half_page() * 2),
        KeyCode::PageUp => m.page_in_panel(-m.half_page() * 2),
        _ => return None,
    }
    Some(Vec::new())
}

fn half_page(m: &mut Model, direction: Direction) {
    let sign = match direction {
        Direction::Forward => 1,
        Direction::Back => -1,
    };
    match m.panel {
        Panel::Changes | Panel::Agent { .. } | Panel::Main(..) => {
            m.docs.scroll_by(sign * m.doc_half_page());
            if m.main_focused() {
                m.follow_page();
            }
        }
        Panel::Agents => m.page_in_panel(sign * m.half_page()),
    }
}

/// Keys that change what the lists show or which panel has the keys.
fn view_key(m: &mut Model, key: &KeyEvent) -> Option<Vec<Effect>> {
    match key.code {
        KeyCode::Char('}') => m.jump_repo(1),
        KeyCode::Char('{') => m.jump_repo(-1),
        KeyCode::Char(']') if has_tabs(m) => return Some(cycle_tab(m, Direction::Forward)),
        KeyCode::Char('[') if has_tabs(m) => return Some(cycle_tab(m, Direction::Back)),
        KeyCode::Tab | KeyCode::Char('l') => return Some(cycle_panel(m, Direction::Forward)),
        KeyCode::BackTab | KeyCode::Char('h') => return Some(cycle_panel(m, Direction::Back)),
        KeyCode::Char('+') => m.screen = Screen::Full,
        KeyCode::Char('_') => m.screen = Screen::Split,
        KeyCode::Char('.') => match m.unfiltered() {
            Some(why) => m.info(says(why)),
            None => m.visibility = m.visibility.toggled(),
        },
        _ => return None,
    }
    Some(Vec::new())
}

/// Keys that open an overlay or a form.
fn overlay_key(m: &mut Model, key: &KeyEvent, selected: Option<&Entry>) -> Option<Vec<Effect>> {
    match key.code {
        KeyCode::Char('p') => m.overlay = Overlay::Picker(RepoPicker::default()),
        KeyCode::Char(' ' | '/') => return Some(open_switcher(m)),
        KeyCode::Char('?') => m.overlay = Overlay::Help(HelpState::default()),
        KeyCode::Char('n') => open_form(m, FormKind::New),
        KeyCode::Char('N') => m.overlay = Overlay::Talk(Recipient::NoRepo),
        KeyCode::Char('c') if !m.main_focused() => open_form(m, FormKind::Checkout),
        KeyCode::Char('s') => {
            if let Some(ReplyTo { to, content }) = m.reply.clone() {
                open_talk(m, &to, Some(content));
            } else if let Some(entry) = selected {
                open_talk(m, entry.name(), None);
            }
        }
        KeyCode::Char('t') => m.info(SEND_MOVED),
        KeyCode::Char('v') => return Some(open_peek(m)),
        KeyCode::Char('x') => open_actions(m, selected),
        _ => return None,
    }
    Some(Vec::new())
}

/// Opens the actions menu for `target`, or says why it can't.
fn open_actions(m: &mut Model, target: Option<&Entry>) {
    if let Some(entry) = target
        && let Reach::Busy(underway) = m.reach(entry)
    {
        return m.say_busy(entry.name(), underway);
    }
    match target {
        _ if m.actions.is_empty() => m.info(format!(
            "no actions · add [[action]] to {}",
            crate::config_hint()
        )),
        Some(entry) => m.overlay = Overlay::Actions(entry.name().clone()),
        None => m.info(says("select an agent to run an action on")),
    }
}

/// What an always-on chord does, or `None` when `key` isn't one that is on.
fn chord_pressed(m: &mut Model, key: &KeyEvent) -> Option<Vec<Effect>> {
    let field = KeyField::CHORDS
        .into_iter()
        .find(|field| m.keys.pressed(*field, key))?;
    Some(match field {
        KeyField::FocusLeft => focus_left(m),
        KeyField::FocusRight => focus_right(m),
        KeyField::Actions => actions_chord(m),
        KeyField::Nav => return None,
    })
}

/// Keys back in NAV with the agent's row selected, in the panel they were
/// entered from.
fn back_to_nav(m: &mut Model, name: SessionName) {
    m.pane.set_nav();
    if m.selected_entry().is_none_or(|e| e.name() != &name) {
        m.set_cursor(Cursor::Entry(name));
        m.preview_at = None;
    }
}

/// From an agent's terminal, back to NAV in the panel it was entered from.
/// From a document in [0], back to the list panel it came from. Nothing
/// from a list panel.
fn focus_left(m: &mut Model) -> Vec<Effect> {
    if let Some(name) = m
        .pane
        .connection()
        .filter(|c| c.mode == Mode::Agent)
        .map(|c| c.name.clone())
    {
        back_to_nav(m, name);
        return Vec::new();
    }
    m.panel.leave_document();
    Vec::new()
}

/// From a list panel to [0]. On an agent in [1] that is entering it, the
/// same request `⏎` makes, so every check and refusal is `⏎`'s. On [2] and
/// [3] it opens their document. Nothing in AGENT or in [0].
fn focus_right(m: &mut Model) -> Vec<Effect> {
    if m.pane
        .connection()
        .is_some_and(|connection| connection.mode == Mode::Agent)
    {
        return Vec::new();
    }
    match &m.panel {
        Panel::Agents => enter_selected(m),
        Panel::Agent { .. } | Panel::Changes if m.hover().is_some() => open_document(m),
        Panel::Agent { .. } | Panel::Changes | Panel::Main(..) => Vec::new(),
    }
}

/// The actions chord: the menu opens over the pane for the agent being
/// typed into, or the selected one in NAV. It enters nothing and sends
/// nothing, so closing the menu leaves the mode and the connection as they
/// were.
fn actions_chord(m: &mut Model) -> Vec<Effect> {
    let typing_into = m
        .pane
        .connection()
        .filter(|c| c.mode == Mode::Agent)
        .map(|c| c.name.clone());
    let target = match typing_into {
        Some(name) => m
            .snapshot()
            .and_then(|s| s.entry(&name))
            .map(|(_, e)| e.clone()),
        None => m.selected_entry().cloned(),
    };
    open_actions(m, target.as_ref());
    Vec::new()
}

/// Keys that act on the selected agent's session, or quit.
fn action_key(m: &mut Model, key: &KeyEvent, selected: Option<Entry>) -> Option<Vec<Effect>> {
    match key.code {
        KeyCode::Char('q') => {
            let unsent = m.unsent();
            if unsent.comments + unsent.messages + unsent.restarts == 0 {
                return Some(vec![Effect::Quit]);
            }
            m.overlay = Overlay::Confirm(Confirm::Quit(unsent));
        }
        KeyCode::Char('i') => return Some(enter_selected(m)),
        KeyCode::Enter => match (m.subject().cloned(), selected) {
            (Some(Cursor::Repo(key)), _) => {
                m.view = View::Focus;
                m.select_repo(&key);
            }
            (_, Some(entry)) => {
                let intent = enter_intent(m, entry.name());
                return Some(activate(m, entry.name(), intent));
            }
            (None | Some(Cursor::Entry(_)), None) => {}
        },
        KeyCode::Char('m') => {
            if let Some(entry) = selected {
                let name = entry.name().clone();
                if let Some(underway) = m.pin_held(&name) {
                    m.say_busy(&name, underway);
                    return Some(Vec::new());
                }
                return Some(vec![Effect::Job(match entry.pin() {
                    Some(_) => Job::Unpin(name),
                    None => Job::Pin(name),
                })]);
            }
        }
        KeyCode::Char('e') => {
            let path = m.selected().and_then(|(repo, e)| {
                e.and_then(|e| e.path())
                    .or_else(|| repo.key().root().map(agent_core::paths::RepoRoot::path))
                    .map(PathBuf::from)
            });
            if let Some(path) = path {
                return Some(vec![Effect::Edit(Open::Checkout(path))]);
            }
        }
        KeyCode::Char('E') => return Some(read_scrollback(m, selected.as_ref())),
        KeyCode::Char('d') => kill_selected(m, selected),
        KeyCode::Char('D') => return Some(request_removal(m)),
        KeyCode::Char('M') => moving::open(m),
        KeyCode::Char('r') => return Some(restart::request_restart(m)),
        KeyCode::Char('R') => return Some(restart::request_restarts(m)),
        KeyCode::Char('H') => return Some(open_switch_harness(m)),
        KeyCode::Char('a') => {
            let here = m.visible_session().cloned();
            let next = m
                .needs_you()
                .into_iter()
                .find(|name| Some(name) != here.as_ref());
            match next {
                Some(name) => {
                    m.show_needs_you();
                    let called = m.called(&name);
                    m.info(format!("{called} needs you · ⏎ enters"));
                    return Some(select(m, &name));
                }
                None => m.info("Nothing needs you"),
            }
        }
        _ => return None,
    }
    Some(Vec::new())
}

fn kill_selected(m: &mut Model, selected: Option<Entry>) {
    match selected.map(|e| (m.reach(&e), e)) {
        Some((
            Reach::Other {
                kill: Some(running),
                ..
            },
            _,
        )) => m.overlay = Overlay::Confirm(Confirm::Kill(running)),
        Some((Reach::Own, entry)) => {
            m.error(format!(
                "can't kill {}: this TUI runs in it",
                m.called(entry.name())
            ));
        }
        Some((Reach::Busy(underway), entry)) => m.say_busy(entry.name(), underway),
        Some((
            Reach::Other {
                enter: Enter::Resurrect | Enter::Restart(_),
                ..
            },
            entry,
        )) => {
            let called = m.called(entry.name());
            m.info(format!("{called} isn't running. D removes it"));
        }
        Some((Reach::Other { .. }, _)) | None => m.info("no session to kill"),
    }
}

/// Runs the action bound to `key` on `target`, refusing if a placeholder
/// it uses has nothing to fill it.
fn run_action(m: &mut Model, target: &SessionName, action: &Action) -> Vec<Effect> {
    let Some((repo, entry)) = m.snapshot().and_then(|s| s.entry(target)) else {
        m.error(format!("{target} is gone"));
        return Vec::new();
    };
    let called = m.called(target);
    // A checkout git can't read is as good as gone, which only the worker
    // may check for.
    let readable = m.facts_trouble(entry.name()).is_none();
    let ctx = Context {
        name: entry.name(),
        path: entry.path().filter(|_| readable),
        repo: repo.key().root().map(agent_core::paths::RepoRoot::path),
    };
    match action.invoke(ctx) {
        Ok(Invocation::Run(launch)) => {
            m.elsewhere_due = Some(m.clock.mono() + ELSEWHERE_RECHECK_AFTER);
            vec![Effect::Job(Job::Run {
                label: format!("{} on {called}", action.label),
                launch,
            })]
        }
        Ok(Invocation::Interactive(launch)) => vec![Effect::Interactive {
            label: action.label.to_string(),
            launch,
        }],
        Ok(Invocation::TerminalEvent { name, value }) => {
            m.info(format!("sent {} for {called}", action.label));
            m.elsewhere_due = Some(m.clock.mono() + ELSEWHERE_RECHECK_AFTER);
            vec![Effect::TerminalEvent { name, value }]
        }
        Err(missing) => {
            m.error(format!("{}: {called} has no {}", action.label, missing.0));
            Vec::new()
        }
    }
}

fn open_form(m: &mut Model, kind: FormKind) {
    let default_repo = m
        .selected()
        .and_then(|(repo, _)| repo.key().root().cloned())
        .or_else(|| {
            m.snapshot()
                .and_then(|s| s.containing(&m.start_dir))
                .and_then(|(r, _)| r.key().root().cloned())
        });
    m.overlay = Overlay::New(Box::new(NewAgent::new(kind, default_repo)));
}

/// Plans removing the selected agent. The confirmation opens when the plan
/// arrives.
fn request_removal(m: &mut Model) -> Vec<Effect> {
    let Some(entry) = m.selected_entry().cloned() else {
        return Vec::new();
    };
    match m.reach(&entry) {
        Reach::Own => m.error(format!(
            "can't remove {}: this TUI runs in it",
            m.called(entry.name())
        )),
        Reach::Other {
            remove: Ok(target), ..
        } => {
            let ticket = m.ticket();
            m.overlay = Overlay::Planning {
                ticket,
                planning: Planning::Removal(entry.name().clone()),
            };
            return vec![Effect::Job(Job::PlanRemoval {
                target: *target,
                ticket,
            })];
        }
        Reach::Other {
            remove: Err(why), ..
        } => m.info(match why {
            Unremovable::NothingThere => {
                format!("{} has nothing to remove", m.called(entry.name()))
            }
        }),
        Reach::Busy(underway) => m.say_busy(entry.name(), underway),
    }
    Vec::new()
}

/// What the box `open_talk` opened holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Opened {
    Editing,
    /// A message with the worker, which can't be edited.
    Sending,
}

/// Opens the message box for `name`, showing what was left in it, or says
/// why it can't be messaged and returns `None`.
fn open_talk(m: &mut Model, name: &SessionName, with: Option<Content>) -> Option<Opened> {
    let entry = m.snapshot().and_then(|s| s.entry(name)).map(|(_, e)| e)?;
    let to = match m.reachable(entry) {
        Ok(to) => to.name().clone(),
        Err(why) => {
            m.info(unreachable_says(&m.called(name), why));
            return None;
        }
    };
    let opened = match &mut m.track(&to).compose {
        Some(Compose::Sending { .. }) => Opened::Sending,
        Some(Compose::Editing(kept)) => {
            if let Some(new) = with {
                kept.reopen(new);
            }
            Opened::Editing
        }
        none @ None => {
            *none = Some(Compose::Editing(with.unwrap_or_default()));
            Opened::Editing
        }
    };
    m.overlay = Overlay::Talk(Recipient::Agent(to));
    Some(opened)
}

/// Opens the peek float on the selected live agent, which the pane moves to
/// first. A paused one is watched read-only for as long as the float is open.
fn open_peek(m: &mut Model) -> Vec<Effect> {
    let Some(entry) = m.selected_entry() else {
        m.info(says("select an agent to peek at"));
        return Vec::new();
    };
    let name = entry.name().clone();
    let called = m.called(&name);
    match m.reach(entry) {
        reach if reach.is_attach() => {
            let mut effects = Vec::new();
            if m.pane.session() != Some(&name) {
                m.preview_at = None;
                effects.push(check_first(m, &name, Checked::Preview));
            }
            m.peek = Some(Peek::Pane);
            effects.extend(start_watching(m));
            effects
        }
        Reach::Own => {
            m.info(format!("{called} is where this TUI runs"));
            Vec::new()
        }
        Reach::Busy(underway) => {
            m.say_busy(&name, underway);
            Vec::new()
        }
        Reach::Other {
            enter: Enter::Await(_),
            ..
        } => {
            m.info(format!("{called} is still starting"));
            Vec::new()
        }
        Reach::Other { .. } => {
            m.info(format!("{called} isn't running · ⏎ starts it"));
            Vec::new()
        }
    }
}

fn unsendable(why: InvalidPrompt) -> String {
    match why {
        InvalidPrompt::Empty => "type something first · Esc closes".to_string(),
        InvalidPrompt::Control(c) => {
            format!("the text has a control character ({c:?}) · Esc closes")
        }
    }
}

/// Types the message now, or refuses and keeps the box open with its text.
fn talk(m: &mut Model, to: SessionName) -> Vec<Effect> {
    let draft = m.draft(&to).to_vec();
    let Some(Compose::Editing(content)) = m.tracked(&to).and_then(|t| t.compose.as_ref()) else {
        return Vec::new();
    };
    let text = content.text();
    // A quote alone would send a message that says nothing, so it goes only with typed text.
    let typed = match content.quote() {
        Some(quote) if !text.is_blank() => quote.before(text.as_str()),
        _ => text.as_str().to_string(),
    };
    let message = if draft.is_empty() {
        typed
    } else {
        crate::review::review_message(&typed, &draft)
    };
    let refused = match message.parse::<Prompt>() {
        Ok(prompt) => typeable(m, &to).map(|()| prompt),
        Err(why) => Err(unsendable(why)),
    };
    let prompt = match refused {
        Ok(prompt) => prompt,
        Err(why) => {
            m.info(why);
            m.overlay = Overlay::Talk(Recipient::Agent(to));
            return Vec::new();
        }
    };
    let ticket = m.ticket();
    let tracked = m.track(&to);
    tracked.draft.clear();
    if let Some(Compose::Editing(content)) = tracked.compose.take() {
        tracked.compose = Some(Compose::Sending {
            content,
            comments: draft,
            ticket,
        });
    }
    vec![Effect::Job(Job::Reply { to, prompt, ticket })]
}

/// What stops text being typed into `name` now, as a status line.
fn typeable(m: &Model, name: &SessionName) -> Result<(), String> {
    let called = m.called(name);
    let entry = m
        .snapshot()
        .and_then(|s| s.entry(name))
        .map(|(_, e)| e)
        .ok_or_else(|| format!("{called} is gone"))?;
    let to = m
        .reachable(entry)
        .map_err(|e| unreachable_says(&called, e))?;
    m.hold(to.name())
        .map_or(Ok(()), |hold| Err(refusal(&called, hold)))
}

fn unreachable_says(called: &Mention, why: Unreachable) -> String {
    let state = unreachable_state(called, why);
    match why {
        Unreachable::NotRunning => format!("{state} · ⏎ starts it"),
        Unreachable::Own | Unreachable::Busy(_) => state,
        Unreachable::Unreported => {
            format!("{state}, so a menu open in it can't be known · ⏎ enters")
        }
    }
}

fn unreachable_state(called: &Mention, why: Unreachable) -> String {
    match why {
        Unreachable::NotRunning => format!("{called} isn't running"),
        Unreachable::Own => format!("{called} is where this TUI runs"),
        Unreachable::Busy(underway) => format!("{called} is {}", underway.refuses()),
        Unreachable::Unreported => format!("{called} hasn't reported through hooks"),
    }
}

fn refusal(called: &Mention, hold: Hold) -> String {
    format!("{} · {}", hold.says(called), hold.hint())
}

/// The worker typed the message sent under `ticket`, or didn't. What was
/// written stays with the agent to be edited, and nothing opens on its own.
fn on_sent(m: &mut Model, to: &SessionName, ticket: Ticket, result: Result<(), SendError>) {
    if m.broadcast.awaits(to, ticket) {
        return marks::on_sent(m, to, ticket, result);
    }
    let called = m.called(to);
    let Some(tracked) = m.agents.get_mut(to) else {
        return;
    };
    let unpasted = match std::mem::take(&mut tracked.image) {
        ImagePaste::Failed(reason) => Some(reason),
        ImagePaste::Idle | ImagePaste::Pending => None,
    };
    let answered =
        |c: &mut Compose| matches!(c, Compose::Sending { ticket: t, .. } if *t == ticket);
    let Some(Compose::Sending {
        content, comments, ..
    }) = tracked.compose.take_if(answered)
    else {
        return;
    };
    match result {
        Ok(()) => {
            if matches!(&m.overlay, Overlay::Talk(Recipient::Agent(open)) if open == to) {
                m.overlay = Overlay::None;
            }
            match unpasted {
                Some(reason) => m.warn(format!("sent to {called} · image not pasted: {reason}")),
                None => m.info(format!("sent to {called}")),
            }
        }
        Err(e) => {
            tracked.draft.splice(0..0, comments);
            tracked.compose = Some(Compose::Editing(content));
            match e {
                SendError::Held(hold) => {
                    m.info(format!("{} · not sent, s to edit", hold.says(&called)));
                }
                SendError::Failed(e) => {
                    let e = e.says(m);
                    m.error(format!("couldn't send to {called}, s to edit: {e}"));
                }
            }
        }
    }
}

/// A row of the repo picker.
#[derive(Debug, Clone)]
pub enum Pick {
    /// A repo the sidebar shows: ⏎ focuses it.
    Listed(RepoRoot),
    /// A catalogue repo the sidebar doesn't show: ⏎ lists it.
    Known(RepoRoot),
    /// A repo at the typed path that is in neither: ⏎ lists it.
    New(RepoRoot),
    /// A folder of repos at the typed path: ⏎ saves it in the config.
    Folder(Arc<RepoFolder>),
}

impl Pick {
    /// What ⏎ does with it, for the hint.
    pub fn verb(&self) -> &'static str {
        match self {
            Self::Listed(_) | Self::Known(_) => "focus",
            Self::New(_) | Self::Folder(_) => "add",
        }
    }

    pub fn repo(&self) -> Option<&RepoRoot> {
        match self {
            Self::Listed(root) | Self::Known(root) | Self::New(root) => Some(root),
            Self::Folder(_) => None,
        }
    }

    fn of(m: &Model, root: &RepoRoot) -> Self {
        let key = RepoKey::Root(root.clone());
        let listed = m.snapshot().is_some_and(|s| s.repo(&key).is_some());
        let known = || m.catalogue().iter().any(|from| from.repos().contains(root));
        let pick = match listed {
            true => Self::Listed,
            false if known() => Self::Known,
            false => Self::New,
        };
        pick(root.clone())
    }
}

/// Rows of the repo picker, and where they come from when that is said.
#[derive(Debug)]
pub struct PickGroup {
    pub from: Option<PickedFrom>,
    pub picks: Several<Pick>,
}

#[derive(Debug)]
pub enum PickedFrom {
    /// This folder of the config.
    Folder {
        /// As the config has it.
        dir: PathBuf,
        /// `dir` with its links followed.
        real: PathBuf,
    },
    Elsewhere,
}

/// The rows `⏎` in the picker acts on.
pub fn picks(m: &Model, picker: &RepoPicker) -> Vec<Pick> {
    let groups = pick_groups(m, picker).into_iter();
    groups.flat_map(|group| group.picks.into_vec()).collect()
}

/// The one of `picks` `⏎` acts on, and its place. What a typed path leads to is
/// the only one there is.
pub fn picked<'a>(
    picker: &RepoPicker,
    picks: impl IntoIterator<Item = &'a Pick>,
) -> Option<(usize, &'a Pick)> {
    let mut picks = picks.into_iter().enumerate();
    picks.find(|(_, pick)| match pick {
        Pick::Listed(repo) | Pick::Known(repo) | Pick::New(repo) => {
            picker.field.chosen() == Some(repo)
        }
        Pick::Folder(_) => true,
    })
}

/// With nothing typed, every repo under where it comes from. What a typed path
/// leads to is the one row. Otherwise the listed repos matching the text, then
/// the catalogue's, each with exact matches first, then prefixes.
pub fn pick_groups(m: &Model, picker: &RepoPicker) -> Vec<PickGroup> {
    if picker.field.folders().open().is_some() {
        return Vec::new();
    }
    let picks = match picker.at() {
        At::Name if picker.field.text().is_empty() => return picks_by_folder(m),
        At::Name => picks_named(m, picker.field.text()),
        At::Path {
            is: Is::Repo(root), ..
        } => vec![Pick::of(m, root)],
        At::Path {
            is:
                Is::Folder {
                    folder,
                    adding: Adding::Unasked | Adding::Failed(_),
                },
            ..
        } => vec![Pick::Folder(Arc::clone(folder))],
        At::Unusable(_) | At::Path { .. } => Vec::new(),
    };
    let picks = Several::of(picks);
    let group = picks.map(|picks| PickGroup { from: None, picks });
    group.into_iter().collect()
}

/// A repo that several folders hold is under the first.
fn picks_by_folder(m: &Model) -> Vec<PickGroup> {
    let mut seen = HashSet::new();
    let mut group = |from, repos: &[RepoRoot]| {
        let new = repos.iter().filter(|repo| seen.insert((*repo).clone()));
        let picks = Several::of(new.map(|repo| Pick::of(m, repo)))?;
        Some(PickGroup { from, picks })
    };
    let folders = m.catalogue().iter().filter_map(|searched| match searched {
        Searched::Folder(folder) => {
            let from = PickedFrom::Folder {
                dir: folder.dir().into(),
                real: folder.real().into(),
            };
            group(Some(from), folder.repos())
        }
        Searched::Repo(_) => None,
    });
    let mut groups: Vec<_> = folders.collect();
    let rest = (!groups.is_empty()).then_some(PickedFrom::Elsewhere);
    groups.extend(group(rest, &m.known_repos()));
    groups
}

fn picks_named(m: &Model, query: &str) -> Vec<Pick> {
    let query_lower = query.to_lowercase();
    let mut listed: Vec<(u8, Pick)> = m
        .snapshot()
        .map(|s| {
            s.repos()
                .iter()
                .filter_map(|r| r.key().root())
                .filter(|root| fuzzy_match(query, &root.name()).is_some())
                .map(|root| {
                    (
                        match_rank(&root.name(), &query_lower),
                        Pick::Listed(root.clone()),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    listed.sort_by_key(|(rank, _)| *rank);
    let mut found: Vec<(u8, Pick)> = unlisted(m.snapshot(), m.catalogue())
        .filter(|root| fuzzy_match(query, &root.name()).is_some())
        .map(|root| {
            (
                match_rank(&root.name(), &query_lower),
                Pick::Known(root.clone()),
            )
        })
        .collect();
    found.sort_by_key(|(rank, _)| *rank);
    let rows = listed.into_iter().chain(found);
    rows.map(|(_, pick)| pick).collect()
}

/// Whether the list stays open.
fn on_help_key(m: &Model, help: &mut HelpState, key: &KeyEvent) -> bool {
    let rows = crate::keymap::help(
        &Situation::of(m),
        &crate::keymap::Spelling::of(&m.keys),
        help.filter.as_str(),
    )
    .len();
    let last = rows.saturating_sub(1);
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    let step = |help: &mut HelpState, by: isize| {
        help.selected = help.selected.saturating_add_signed(by).min(last);
    };
    match key.code {
        KeyCode::Esc | KeyCode::Char('?' | 'q') if !help.typing => return false,
        KeyCode::Enter => help.typing = false,
        KeyCode::Esc => {
            help.filter.clear();
            help.typing = false;
            help.selected = 0;
        }
        KeyCode::Down | KeyCode::Tab => step(help, 1),
        KeyCode::Up | KeyCode::BackTab => step(help, -1),
        KeyCode::Char('n') if control => step(help, 1),
        KeyCode::Char('p') if control => step(help, -1),
        KeyCode::PageDown => step(help, 8),
        KeyCode::PageUp => step(help, -8),
        KeyCode::Home => help.selected = 0,
        KeyCode::End => help.selected = last,
        KeyCode::Char('j') if !help.typing => step(help, 1),
        KeyCode::Char('k') if !help.typing => step(help, -1),
        KeyCode::Char('/') if !help.typing => help.typing = true,
        code => {
            help.typing |= matches!(code, KeyCode::Char(_)) && !control;
            if help.filter.press(key) {
                help.selected = 0;
            }
        }
    }
    true
}

fn on_overlay_key(m: &mut Model, key: KeyEvent) -> Vec<Effect> {
    match std::mem::replace(&mut m.overlay, Overlay::None) {
        Overlay::None => Vec::new(),
        Overlay::Help(mut help) => {
            if on_help_key(m, &mut help, &key) {
                m.overlay = Overlay::Help(help);
            }
            Vec::new()
        }
        Overlay::New(form) => {
            m.overlay = Overlay::New(form);
            on_new_key(m, &key)
        }
        Overlay::Talk(to) => on_talk_key(m, to, &key),
        Overlay::Broadcast(to) => marks::on_broadcast_key(m, to, &key),
        Overlay::Gathering(gathering) => {
            if !matches!(key.code, KeyCode::Esc | KeyCode::Char('n' | 'q')) {
                m.overlay = Overlay::Gathering(gathering);
            }
            Vec::new()
        }
        Overlay::Comment(draft) => on_comment_key(m, draft, &key),
        Overlay::Switcher(switcher) => on_switcher_key(m, switcher, &key),
        Overlay::Picker(picker) => on_picker_key(m, picker, &key),
        Overlay::Confirm(confirm) => on_confirm_key(m, confirm, &key),
        Overlay::Move(open) => moving::on_key(m, open, &key),
        Overlay::Planning { ticket, planning } => {
            if !matches!(key.code, KeyCode::Esc | KeyCode::Char('n' | 'q')) {
                m.overlay = Overlay::Planning { ticket, planning };
            }
            Vec::new()
        }
        Overlay::Deleting => {
            if !matches!(key.code, KeyCode::Esc | KeyCode::Char('n' | 'q')) {
                m.overlay = Overlay::Deleting;
            }
            Vec::new()
        }
        Overlay::Actions(target) => on_actions_key(m, target, &key),
        Overlay::HarnessPicker(picker) => on_harness_picker_key(m, picker, &key),
    }
}

fn on_harnesses_detected(
    m: &mut Model,
    ticket: Ticket,
    installed: Vec<agent_core::names::HarnessId>,
) -> Vec<Effect> {
    if m.harnesses_ticket != Some(ticket) {
        return Vec::new();
    }
    m.harnesses_ticket = None;
    m.detected_harnesses = crate::model::DetectedHarnesses::from_installed(installed);
    if !m.has_harness_picker() {
        match &mut m.overlay {
            Overlay::New(form) if form.focus == Field::Harness => form.focus = Field::Task,
            Overlay::HarnessPicker(picker) => m.overlay = behind(picker),
            _ => {}
        }
    }
    Vec::new()
}

fn on_default_harness_set(
    m: &mut Model,
    ticket: Ticket,
    result: Result<
        (
            agent_core::names::HarnessId,
            agent_core::config::SavedHarness,
        ),
        Cause,
    >,
) -> Vec<Effect> {
    if m.default_harness_ticket != Some(ticket) {
        return Vec::new();
    }
    m.default_harness_ticket = None;
    match result {
        Ok((id, saved)) => {
            let label = m.harness_label_of(&id).to_owned();
            let where_ = crate::view::display_path(&m.config_path, m.home.as_deref());
            m.set_harness(id);
            match saved {
                agent_core::config::SavedHarness::Changed => {
                    m.info(format!("default harness set to {label} in {where_}"));
                }
                agent_core::config::SavedHarness::AlreadyDefault => {
                    m.info(format!("default harness is already {label}"));
                }
            }
        }
        Err(why) => m.error(why.says(m)),
    }
    Vec::new()
}

fn on_handoff_estimated(
    m: &mut Model,
    ticket: Ticket,
    preview: Option<agent_core::handoff::HandoffPreview>,
) {
    let Overlay::HarnessPicker(HarnessPicker::SwitchAgent { estimate, mode, .. }) = &mut m.overlay
    else {
        return;
    };
    if *estimate != crate::model::HandoffEstimate::Checking(ticket) {
        return;
    }
    if let Some(preview) = preview {
        *estimate = crate::model::HandoffEstimate::Available(preview);
    } else {
        *estimate = crate::model::HandoffEstimate::None;
        *mode = agent_core::handoff::SwitchMode::ResumeLatest;
    }
}

fn toggle_switch_mode(picker: &mut HarnessPicker) {
    if let HarnessPicker::SwitchAgent { estimate, mode, .. } = picker
        && matches!(estimate, crate::model::HandoffEstimate::Available(_))
    {
        *mode = match *mode {
            agent_core::handoff::SwitchMode::Transfer => {
                agent_core::handoff::SwitchMode::ResumeLatest
            }
            agent_core::handoff::SwitchMode::ResumeLatest => {
                agent_core::handoff::SwitchMode::Transfer
            }
        };
    }
}

fn open_switch_harness(m: &mut Model) -> Vec<Effect> {
    if m.marks().is_some() || !m.has_harness_picker() {
        return Vec::new();
    }
    let Some((_, Some(entry))) = m.selected() else {
        return Vec::new();
    };
    let name = entry.name().clone();
    match m.reach(entry) {
        Reach::Own => return Vec::new(),
        Reach::Busy(underway) => {
            m.say_busy(&name, underway);
            return Vec::new();
        }
        Reach::Other { .. } => {}
    }
    let Ok(at) = entry.startable() else {
        return Vec::new();
    };
    if m.moves_here().is_some_and(|(n, _)| n == &name) {
        return Vec::new();
    }
    if m.elsewhere(&name) {
        m.info(format!("{} is open in another window", m.called(&name)));
        return Vec::new();
    }
    let current = entry.harness().cloned();
    let shown = entry.session().cloned().map(Box::new);
    let field = current.clone().map_or_else(Choice::default, Choice::of);
    let estimate_ticket = m.ticket();
    m.overlay = Overlay::HarnessPicker(HarnessPicker::SwitchAgent {
        at: Box::new(at.clone()),
        shown,
        current,
        estimate: crate::model::HandoffEstimate::Checking(estimate_ticket),
        mode: agent_core::handoff::SwitchMode::Transfer,
        step: SwitchStep::ChooseHarness(field),
    });
    vec![Effect::Job(Job::EstimateHandoff {
        at,
        ticket: estimate_ticket,
    })]
}

/// What is shown once `picker` is left with nothing chosen.
fn behind(picker: &HarnessPicker) -> Overlay {
    match picker {
        HarnessPicker::NewNoRepo(_) => Overlay::Talk(Recipient::NoRepo),
        HarnessPicker::SwitchAgent { .. } => Overlay::None,
    }
}

fn on_choose_model_key(m: &mut Model, mut picker: HarnessPicker, key: &KeyEvent) -> Vec<Effect> {
    if let HarnessPicker::SwitchAgent {
        at,
        shown,
        mode,
        step,
        ..
    } = &mut picker
        && let SwitchStep::ChooseModel { target, model } = step
    {
        match key.code {
            KeyCode::Enter => match ModelName::parse_optional(model.as_str()) {
                Ok(chosen) => {
                    let to = SwitchTo {
                        harness: target.clone(),
                        model: chosen,
                        mode: *mode,
                    };
                    return switching::request(m, (**at).clone(), shown.as_deref().cloned(), to);
                }
                Err(why) => m.error(why.to_string()),
            },
            KeyCode::Tab => toggle_switch_mode(&mut picker),
            KeyCode::Esc if model.is_empty() => {
                *step = SwitchStep::ChooseHarness(Choice::of(target.clone()));
            }
            KeyCode::Esc => model.clear(),
            _ => {
                model.press(key);
            }
        }
    }
    m.overlay = Overlay::HarnessPicker(picker);
    Vec::new()
}

fn confirm_harness(m: &mut Model, mut picker: HarnessPicker, id: HarnessId) {
    match &mut picker {
        HarnessPicker::NewNoRepo(_) => {
            m.errand.set_harness(id);
            m.overlay = Overlay::Talk(Recipient::NoRepo);
        }
        HarnessPicker::SwitchAgent { at, current, .. } if current.as_ref() == Some(&id) => {
            let label = m.harness_label_of(&id);
            m.info(format!("{} already uses {label}", m.called(&at.name())));
        }
        HarnessPicker::SwitchAgent { step, .. } => {
            *step = SwitchStep::ChooseModel {
                target: id,
                model: Line::default(),
            };
            m.overlay = Overlay::HarnessPicker(picker);
        }
    }
}

/// Nothing when `id` is the default already.
fn set_default_harness(m: &mut Model, id: Option<HarnessId>) -> Vec<Effect> {
    let Some(id) = id.filter(|id| *id != m.harness) else {
        return Vec::new();
    };
    let ticket = m.ticket();
    m.default_harness_ticket = Some(ticket);
    vec![Effect::Job(Job::SetDefaultHarness {
        id,
        home: m.home.clone(),
        ticket,
    })]
}

fn on_harness_picker_key(m: &mut Model, mut picker: HarnessPicker, key: &KeyEvent) -> Vec<Effect> {
    let (HarnessPicker::NewNoRepo(field)
    | HarnessPicker::SwitchAgent {
        step: SwitchStep::ChooseHarness(field),
        ..
    }) = &mut picker
    else {
        return on_choose_model_key(m, picker, key);
    };
    let mut effects = Vec::new();
    match key.code {
        KeyCode::Esc if field.text().is_empty() => {
            m.overlay = behind(&picker);
            return effects;
        }
        KeyCode::Esc => *field = Choice::default(),
        KeyCode::Tab => toggle_switch_mode(&mut picker),
        KeyCode::Enter => match m.highlighted_harness(field) {
            Some(id) => {
                confirm_harness(m, picker, id);
                return effects;
            }
            None => m.info("no harness matches"),
        },
        _ if ctrl(key, 'd') => {
            let id = m.highlighted_harness(field);
            effects = set_default_harness(m, id);
        }
        _ => match choosing(key) {
            Some(by) => {
                let rows = m.harness_rows(field);
                if let Some(to) = stepped(rows.at, by, rows.rows.len()) {
                    *field = Choice::of(rows.rows[to].0.clone());
                }
            }
            None => {
                field.press(key);
            }
        },
    }
    m.overlay = Overlay::HarnessPicker(picker);
    effects
}

/// The editing keys the send box and the comment box share. Up and down
/// move between wrapped rows, so they need the columns of the box, which
/// the one-row comment box has none of.
fn edit(text: &mut Message, key: &KeyEvent, columns: Option<Columns>) {
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Backspace
            if key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            text.delete_word();
        }
        KeyCode::Backspace => text.backspace(),
        KeyCode::Delete => text.delete(),
        KeyCode::Left => text.left(),
        KeyCode::Right => text.right(),
        KeyCode::Home => text.home(),
        KeyCode::End => text.end(),
        KeyCode::Up => columns.into_iter().for_each(|c| text.up(c)),
        KeyCode::Down => columns.into_iter().for_each(|c| text.down(c)),
        KeyCode::Char('u') if control => text.clear(),
        KeyCode::Char('w') if control => text.delete_word(),
        KeyCode::Char('a') if control => text.home(),
        KeyCode::Char('e') if control => text.end(),
        KeyCode::Char(c) if !control => text.insert(c),
        _ => {}
    }
}

/// Whether `key` is a newline in a box where `⏎` alone sends.
fn adds_line(key: &KeyEvent) -> bool {
    ctrl(key, 'j')
        || key.code == KeyCode::Enter
            && key
                .modifiers
                .intersects(KeyModifiers::ALT | KeyModifiers::SHIFT)
}

fn on_talk_key(m: &mut Model, to: Recipient, key: &KeyEvent) -> Vec<Effect> {
    let text = match m.written(&to) {
        None => return Vec::new(),
        Some(Written::Sending) if key.code == KeyCode::Esc => {
            if let (Recipient::NoRepo, Errand::Starting { ticket, .. }) = (&to, &m.errand) {
                m.follow = Some(Follow::Started {
                    name: None,
                    ticket: *ticket,
                });
            }
            return Vec::new();
        }
        Some(Written::Sending) => {
            if ctrl(key, 'u') {
                m.info(match to {
                    Recipient::Agent(_) => "sending · can't cancel",
                    Recipient::NoRepo => "starting · can't cancel",
                });
            }
            m.overlay = Overlay::Talk(to);
            return Vec::new();
        }
        Some(Written::Editing(text)) => text,
    };
    match (key.code, &to) {
        (KeyCode::Esc, _) => {
            match to {
                Recipient::Agent(name) => {
                    let compose = &mut m.track(&name).compose;
                    compose.take_if(|c| !c.holds_work());
                }
                Recipient::NoRepo if text.is_blank() => m.errand = Errand::default(),
                Recipient::NoRepo => {}
            }
            return Vec::new();
        }
        (KeyCode::Enter, _) if !adds_line(key) => {
            return match to {
                Recipient::Agent(name) => talk(m, name),
                Recipient::NoRepo => no_repo::start(m),
            };
        }
        (KeyCode::Tab, Recipient::NoRepo) if m.has_harness_picker() => {
            let set = m.errand.harness().cloned();
            let field = set.map_or_else(Choice::default, Choice::of);
            m.overlay = Overlay::HarnessPicker(HarnessPicker::NewNoRepo(field));
            return Vec::new();
        }
        (_, Recipient::Agent(name)) if ctrl(key, 'v') => {
            let name = name.clone();
            m.overlay = Overlay::Talk(to);
            return paste_image(m, name);
        }
        _ if ctrl(key, 'e') => {
            let text = text.as_str().to_string();
            m.overlay = Overlay::Talk(to.clone());
            return vec![Effect::EditMessage { to, text }];
        }
        (KeyCode::Backspace, Recipient::Agent(name)) if text.is_empty() => {
            if let Some(Compose::Editing(Content::Written { quote, .. })) =
                &mut m.track(name).compose
            {
                *quote = None;
            }
        }
        _ => {
            write(m, &to, |text, columns| {
                if adds_line(key) {
                    text.insert('\n');
                } else {
                    edit(text, key, columns);
                }
            });
        }
    }
    m.overlay = Overlay::Talk(to);
    Vec::new()
}

/// Has the agent attach the clipboard's image now, ahead of the message,
/// which stays in the box. Held like a message, and one at a time.
fn paste_image(m: &mut Model, to: SessionName) -> Vec<Effect> {
    if m.track(&to).image == ImagePaste::Pending {
        m.info("image paste already pending");
        return Vec::new();
    }
    if let Err(why) = typeable(m, &to) {
        m.info(format!("image not pasted: {why}"));
        return Vec::new();
    }
    m.track(&to).image = ImagePaste::Pending;
    vec![Effect::Job(Job::PasteImage { to })]
}

/// The worker had `to` attach the clipboard's image, or couldn't. A failure
/// is an error and is kept for the status of the message that follows it.
fn on_image_pasted(m: &mut Model, to: &SessionName, result: Result<(), ImageError>) {
    let called = m.called(to);
    let failed = match result {
        Ok(()) => None,
        Err(ImageError::Held(hold)) => Some(hold.says(&called)),
        Err(ImageError::NoKey) => Some("this harness can't".to_string()),
        Err(ImageError::Failed(e)) => Some(format!("couldn't paste into {called}: {}", e.says(m))),
    };
    let Some(tracked) = m.agents.get_mut(to) else {
        return;
    };
    let Some(reason) = failed else {
        tracked.image = ImagePaste::Idle;
        return m.info(format!("image paste sent to {called}"));
    };
    tracked.image = ImagePaste::Failed(reason.clone());
    m.error(format!("image not pasted: {reason}"));
}

/// What editing the message for `to` in the editor came to: the text it
/// ended with goes back to the box, with the caret at its end and nothing
/// sent. A cancelled editor and a failed one leave the text as it was. The
/// quote and the drafted review comments are not part of it. When the box is
/// gone by the time the editor returns, the status says so and the text is
/// given back for the caller to keep.
#[must_use]
pub fn message_edited(
    m: &mut Model,
    to: &Recipient,
    result: Result<Option<String>, String>,
) -> Option<String> {
    let edited = match result {
        Ok(Some(edited)) => edited,
        Ok(None) => return None,
        Err(why) => {
            m.error(why);
            return None;
        }
    };
    let replaced = write(m, to, |text, _| *text = Message::from(edited.as_str()));
    if replaced.is_some() || edited.trim().is_empty() {
        return None;
    }
    m.error(dropped(m, to));
    Some(edited)
}

/// Why the message an editor gave back for `to` has no box to go in.
pub fn dropped(m: &Model, to: &Recipient) -> String {
    let why = match to {
        Recipient::Agent(name) => format!("{} is gone", m.called(name)),
        Recipient::NoRepo => says("its agent is starting").into_owned(),
    };
    format!("the edited message was dropped: {why}")
}

fn on_comment_key(m: &mut Model, mut draft: CommentDraft, key: &KeyEvent) -> Vec<Effect> {
    match key.code {
        KeyCode::Esc => return Vec::new(),
        KeyCode::Enter => {
            add_comment(m, &draft.to, &draft.lines, draft.text.as_str(), draft.rev);
            return Vec::new();
        }
        _ => edit(&mut draft.text, key, None),
    }
    m.overlay = Overlay::Comment(draft);
    Vec::new()
}

fn on_switcher_key(m: &mut Model, mut switcher: Switcher, key: &KeyEvent) -> Vec<Effect> {
    let rows = switcher::rows(m, &switcher);
    match key.code {
        KeyCode::Esc | KeyCode::Tab => return Vec::new(),
        KeyCode::Enter => match switcher.query.pick(&rows) {
            Some(SwitchRow::Agent { name, .. }) => {
                let name = name.clone();
                stop_waiting(m);
                return switch_to(m, &name);
            }
            Some(SwitchRow::Checkout(pr)) => {
                let link = pr.link();
                open_form(m, FormKind::Checkout);
                edit_form(m, move |form| form.task = link);
                return Vec::new();
            }
            Some(SwitchRow::Finding(_)) | None => {}
        },
        _ => {
            let nav = m.keys.pressed(KeyField::Nav, key).then_some(1);
            match choosing(key).or(nav) {
                Some(by) => switcher.query.step(by, rows.len()),
                None => switcher.query.press(key),
            }
        }
    }
    m.overlay = Overlay::Switcher(switcher);
    Vec::new()
}

/// Opens the switcher, asking again for pull requests listed longer ago
/// than [`PULLS_STALE_ON_OPEN`].
fn open_switcher(m: &mut Model) -> Vec<Effect> {
    m.overlay = Overlay::Switcher(Switcher::default());
    list_pull_requests(m, PULLS_STALE_ON_OPEN)
}

/// Asks for the refs of each repo that needs them once per snapshot, since
/// anything may have made a branch or fetched one since.
fn read_repo_refs(m: &mut Model) -> Vec<Effect> {
    let Some(snapshot) = m.snapshot() else {
        return Vec::new();
    };
    let roots: Vec<RepoRoot> = snapshot
        .repos()
        .iter()
        .filter(|repo| needs_refs(m, repo))
        .filter_map(|r| r.key().root().cloned())
        .collect();
    let mut asks = Vec::new();
    for root in roots {
        let ask = match m.repo_refs.entry(root.clone()) {
            hash_map::Entry::Occupied(mut load) => load.get_mut().ask_again(m.snapshots),
            hash_map::Entry::Vacant(unread) => {
                unread.insert(RefsLoad::asked(m.snapshots));
                true
            }
        };
        if ask {
            asks.push(Effect::ReadRepoRefs(root));
        }
    }
    asks
}

/// Whether an entry of `repo` has a session or is selected.
fn in_use(m: &Model, repo: &Repo) -> bool {
    let selected = m.selected_entry().map(Entry::name);
    let mut entries = repo.entries().iter();
    entries.any(|e| e.session().is_some() || Some(e.name()) == selected)
}

/// A repo with only its trunk checked out has no stack to draw.
fn needs_refs(m: &Model, repo: &Repo) -> bool {
    let known = repo.key().root().and_then(|root| m.repo_refs(root));
    in_use(m, repo)
        || known.is_none_or(|refs| {
            repo.entries().iter().any(|entry| {
                let head = entry.head().and_then(Head::branch);
                matches!(entry.checkout(), Some(Checkout::Agent(_)))
                    || head.is_some_and(|head| !refs.trunk().is(head))
            })
        })
}

/// Why a repo's refs can't be read is said once, however often they are
/// asked for again.
fn on_repo_refs(m: &mut Model, repo: &RepoRoot, result: Result<RepoRefs, Cause>) {
    let news = m.repo_refs.get_mut(repo).and_then(|r| r.answered(result));
    match news {
        Some(RefsNews::Changed) => m.docs.invalidate_layout(),
        Some(RefsNews::Failed(why)) => m.error(format!(
            "reading the branches of {}: {}",
            repo.name(),
            why.first_line(m)
        )),
        None => {}
    }
}

fn on_link_opened(m: &mut Model, link: &WebLink, result: Result<(), Cause>) {
    if let Err(why) = result {
        m.error(format!("opening {link}: {}", why.first_line(m)));
    }
}

/// A thread is resolved or a check run again without the listing changing.
const PULL_CHECKS_TTL: Duration = Duration::from_mins(2);
const PULL_CHECKS_PENDING_TTL: Duration = Duration::from_secs(30);
const PULL_CHECKS_ERROR_TTL: Duration = Duration::from_secs(15);
/// Pull requests whose checks are asked for at a time. The rest aren't until
/// one is answered, so what the cursor left never waits before what it is on.
pub const CHECKS_AT_ONCE: NonZeroUsize = NonZeroUsize::MIN.saturating_add(1);

fn on_pull_checks(
    m: &mut Model,
    pr: &PullRequest,
    listed: ListedAs,
    result: Result<PullChecks, Cause>,
) {
    let at = m.clock.mono();
    let result = result.map_err(|why| why.first_line(m));
    let asked = m.pull_checks.get(pr);
    if matches!(asked, Some(ChecksLoad::Asking { ask, .. }) if *ask == listed) {
        m.docs.invalidate_layout();
        ChecksLoad::answer(&mut m.pull_checks, pr.clone(), listed, at, result);
    }
}

fn on_range_changes(
    m: &mut Model,
    name: &SessionName,
    range: &DiffRange,
    tips: Tips,
    result: Result<RangeFiles, Cause>,
) {
    let at = m.clock.mono();
    if let Some(tracked) = m.agents.get_mut(name)
        && tracked.range_changes.contains_key(range)
    {
        RangeRead::answer(&mut tracked.range_changes, range.clone(), tips, at, result);
        tracked.tree = None;
    }
}

fn request_range_changes_for(m: &mut Model, repo: RepoRoot, range: DiffRange) -> Option<Effect> {
    let name = m.selected_entry()?.name().clone();
    let tips = m.tips(&repo, &range);
    let now = m.clock.mono();
    let reads = &mut m.track(&name).range_changes;
    RangeRead::due(reads, range.clone(), tips.clone(), now).then_some(Effect::ReadRangeChanges {
        name,
        repo,
        range,
        tips,
    })
}

fn request_range_changes(m: &mut Model) -> Option<Effect> {
    let (repo, range) = match (m.place().drill(), m.hover()) {
        (Some(drill), _) => {
            let (repo, range) = drill.diff_range()?;
            (repo.clone(), range)
        }
        (None, Some(Hover::WholeStack(key))) => (key.repo, DiffRange::Branch(key.stack.range)),
        (None, _) => return None,
    };
    request_range_changes_for(m, repo, range)
}

fn request_branch_log(m: &mut Model) -> Option<Effect> {
    if !m.place().is(ChangesTab::Commits) {
        return None;
    }
    let entry = m.selected_entry()?;
    let name = entry.name().clone();
    let (key, checkout) = m.branch_log_key(entry)?;
    let (of, now) = (key.commits_of()?, m.clock.mono());
    if !CommitsRead::due(&mut m.track(&name).commits, of, key.clone(), now) {
        return None;
    }
    m.docs.request(&key);
    Some(Effect::ReadDocument {
        key,
        checkout,
        reuse: Vec::new(),
    })
}

/// The open pull requests of the hovered branch, or of those in the hovered
/// stack, as they are listed.
fn hovered_pulls(m: &Model) -> Option<(RepoRoot, Vec<(PullRequest, ListedAs)>)> {
    use crate::document::Hover;

    let (name, branches) = match m.hover()? {
        Hover::WholeStack(key) => {
            let branches = key.stack.branches().map(|b| b.name.clone()).collect();
            (key.agent, branches)
        }
        Hover::RangeBranch(key) => (key.agent, vec![key.range.head]),
        Hover::Branch(key) => (key.name, vec![key.compared.branch()?.clone()]),
        Hover::Unbased(name, branch, _) => (name, vec![branch]),
        Hover::Diff(_)
        | Hover::Folder(_)
        | Hover::Commit(_)
        | Hover::Missing(..)
        | Hover::Finished(_)
        | Hover::Activity(_)
        | Hover::Subagent(..)
        | Hover::Command(..)
        | Hover::Repo(_) => return None,
    };
    let (repo, _) = m.snapshot()?.entry(&name)?;
    let repo = repo.key().root()?.clone();
    let pulls = branches.iter().filter_map(|b| m.pulls.for_branch(&repo, b));
    let open = pulls.filter(|pull| pull.state.is_open());
    let open = open.map(|pull| (pull.pr.clone(), ListedAs::of(pull)));
    let open = open.collect();
    m.pulls.unlisted(&repo).is_none().then_some((repo, open))
}

fn has_pending(pc: &PullChecks) -> bool {
    let mut checks = pc.checks.read().iter();
    checks.any(|c| c.state == CheckState::Pending)
}

/// Asks for the checks and threads of the pull requests on screen that are
/// due, once the cursor has rested there.
fn request_pull_checks(m: &mut Model) -> Vec<Effect> {
    let now = m.clock.mono();
    if !m.hover().is_some_and(|hover| m.docs.rested_on(&hover, now)) {
        return Vec::new();
    }
    let Some((repo, mut pulls)) = hovered_pulls(m) else {
        return Vec::new();
    };
    pulls.retain(|(pr, listed)| needs_checks(m, pr, listed));
    pulls.sort_by_key(|(pr, _)| m.pull_checks.get(pr).and_then(ChecksLoad::at));
    let asking = |load: &&ChecksLoad| matches!(load, ChecksLoad::Asking { .. });
    let asking = m.pull_checks.values().filter(asking).count();
    let asks = pulls.into_iter();
    asks.take(CHECKS_AT_ONCE.get().saturating_sub(asking))
        .map(|(pr, listed)| ask_pull_checks(m, repo.clone(), pr, listed))
        .collect()
}

fn needs_checks(m: &Model, pr: &PullRequest, listed: &ListedAs) -> bool {
    let Some(load) = m.pull_checks.get(pr) else {
        return true;
    };
    let (at, lasts) = match load {
        ChecksLoad::Asking { .. } => return false,
        ChecksLoad::Failed { at, .. } => (at, PULL_CHECKS_ERROR_TTL),
        ChecksLoad::Read { at, found, .. } if found.threads.failure().is_some() => {
            (at, PULL_CHECKS_ERROR_TTL)
        }
        ChecksLoad::Read { at, found, .. } if has_pending(found) => (at, PULL_CHECKS_PENDING_TTL),
        ChecksLoad::Read { at, .. } => (at, PULL_CHECKS_TTL),
    };
    load.ask() != listed || m.clock.mono().saturating_duration_since(*at) >= lasts
}

fn ask_pull_checks(m: &mut Model, repo: RepoRoot, pr: PullRequest, listed: ListedAs) -> Effect {
    let load = ChecksLoad::asking(m.pull_checks.remove(&pr), listed.clone());
    m.pull_checks.insert(pr.clone(), load);
    m.docs.invalidate_layout();
    Effect::ReadPullChecks { repo, pr, listed }
}

/// Asks for the pull requests of each repo's branches, for every repo answered
/// longer ago than `max_age`, or with branches it wasn't asked about. One with
/// no session and no selected entry is asked only about what is checked out.
fn list_pull_requests(m: &mut Model, max_age: Duration) -> Vec<Effect> {
    let Some(snapshot) = m.snapshot() else {
        return Vec::new();
    };
    let wanted: Vec<PullAsk> = snapshot
        .repos()
        .iter()
        .filter_map(|r| {
            let repo = r.key().root()?.clone();
            let heads = r.entries().iter().filter_map(|e| e.head()?.branch());
            let in_use = in_use(m, r);
            let refs = m.repo_refs(&repo).filter(|_| in_use);
            let local = refs.into_iter().flat_map(|refs| &refs.branches().local);
            let created = r.entries().iter().filter(|_| in_use);
            let created = created
                .filter_map(|e| m.tracked(e.name()))
                .flat_map(|t| &t.created_branches);
            let branches = heads.chain(created).chain(local.map(LocalBranch::name));
            let branches = with_bases(m, &repo, branches);
            Some(PullAsk { repo, branches })
        })
        .collect();
    m.pulls
        .due(wanted, m.clock.mono(), max_age)
        .into_iter()
        .map(Effect::ListPullRequests)
        .collect()
}

/// `branches`, and those the open ones are onto, down to the trunk. What is
/// under one is only known once it was asked about, so a chain takes an ask for
/// each.
fn with_bases<'a>(
    m: &'a Model,
    repo: &RepoRoot,
    branches: impl Iterator<Item = &'a BranchName>,
) -> BTreeSet<BranchName> {
    let branches: BTreeSet<&BranchName> = branches.collect();
    let mut asked: BTreeSet<BranchName> = branches.iter().copied().cloned().collect();
    let Some(refs) = m.repo_refs(repo) else {
        return asked;
    };
    let pull = |branch: &BranchName| m.pulls.for_branch(repo, branch);
    let onto = |branch: &BranchName| {
        let base = pull(branch)?.base.as_ref();
        base.filter(|base| !refs.trunk().is(base))
    };
    let mut followed = HashSet::new();
    for branch in branches.iter().filter(|b| Work::of(pull(b)) == Work::Open) {
        let under = std::iter::successors(onto(branch), |base| onto(base));
        asked.extend(under.take_while(|base| followed.insert(*base)).cloned());
    }
    asked
}

fn on_pull_requests(m: &mut Model, repo: &RepoRoot, heard: Heard) -> Vec<Effect> {
    let on_screen = hovered_pulls(m).map_or_else(Vec::new, |(_, pulls)| pulls);
    for pull in &heard.found {
        let load = m.pull_checks.get(&pull.pr);
        let running = matches!(load, Some(ChecksLoad::Read { found, .. }) if has_pending(found));
        // The rollup can be the same once they finish, and only what is on
        // screen is read again.
        if running && !on_screen.iter().any(|(pr, _)| *pr == pull.pr) {
            m.pull_checks.remove(&pull.pr);
        }
    }
    if let Some(failed) = m.pulls.answered(repo.clone(), m.clock.mono(), heard)
        && !matches!(
            failed.kind,
            Unlisted::NoTool | Unlisted::NotHosted | Unlisted::Unauthenticated
        )
    {
        m.info(format!(
            "reading the pull requests of {}: {}",
            repo.name(),
            Cause::of(&failed).first_line(m)
        ));
    }
    m.docs.invalidate_layout();
    request_pull_checks(m)
}

/// GitHub answered the lookup `ticket` asked, for the switcher or the form,
/// whichever is open.
fn on_pull_request_branch(
    m: &mut Model,
    ticket: Ticket,
    result: Result<agent_core::pulls::PullRequestHead, Cause>,
) -> Vec<Effect> {
    if let Overlay::Switcher(switcher) = &mut m.overlay {
        switcher.head.answered(ticket, result);
        return Vec::new();
    }
    in_form(m, |form| form.head.answered(ticket, result))
}

/// Asks GitHub once for the branch of the pull request the switcher's query
/// links, when no repo's list has it.
fn look_up_linked_branch(m: &mut Model) -> Option<Effect> {
    if !m.pulls.is_enabled() {
        if let Overlay::Switcher(switcher) = &mut m.overlay {
            switcher.head = HeadLookup::Unasked;
        }
        return None;
    }
    let Overlay::Switcher(switcher) = &m.overlay else {
        return None;
    };
    let linked =
        switcher::linked(switcher.query.text.as_str()).filter(|pr| m.pulls.find(pr).is_none());
    if linked.as_ref() == switcher.head.pull_request() {
        return None;
    }
    let ticket = linked.as_ref().map(|_| m.ticket());
    let Overlay::Switcher(switcher) = &mut m.overlay else {
        return None;
    };
    let (Some(pr), Some(ticket)) = (linked, ticket) else {
        switcher.head = HeadLookup::Unasked;
        return None;
    };
    switcher.head = HeadLookup::Asking {
        pr: pr.clone(),
        ticket,
    };
    Some(Effect::LookUpBranch { pr, ticket })
}

fn on_picker_key(m: &mut Model, mut picker: RepoPicker, key: &KeyEvent) -> Vec<Effect> {
    let mut effects = Vec::new();
    match picker.field.press(key, &m.start_dir, m.home.as_deref()) {
        FieldPress::Passed => {
            let rows = picks(m, &picker);
            match key.code {
                KeyCode::Esc => return effects,
                KeyCode::Enter => match picked(&picker, &rows).map(|(_, pick)| pick) {
                    Some(Pick::Listed(root)) => {
                        m.select_repo(&RepoKey::Root(root.clone()));
                        return effects;
                    }
                    Some(Pick::Known(root) | Pick::New(root)) => {
                        return vec![Effect::Job(Job::ListRepo(root.path().to_path_buf()))];
                    }
                    Some(Pick::Folder(_)) => {
                        let ticket = m.ticket();
                        let folder = picker.ask(ticket);
                        let new = folder.map(|folder| NewSource { folder, ticket });
                        effects.extend(new.map(Effect::AddSource));
                    }
                    None => {}
                },
                _ => {
                    let nav = m.keys.pressed(KeyField::Nav, key).then_some(1);
                    if let Some(by) = choosing(key).or(nav) {
                        let at = picked(&picker, &rows).map(|(at, _)| at);
                        let to = stepped(at, by, rows.len());
                        if let Some(repo) = to.and_then(|to| rows[to].repo()) {
                            picker.field.choose(repo.clone());
                        }
                    } else {
                        picker.field.edit(key);
                    }
                }
            }
        }
        FieldPress::Taken => {}
        FieldPress::Asks(read) => effects.push(Effect::ReadFolders(read)),
    }
    m.overlay = Overlay::Picker(picker);
    effects
}

fn on_actions_key(m: &mut Model, target: SessionName, key: &KeyEvent) -> Vec<Effect> {
    let action = match key.code {
        KeyCode::Char(c) if (key.modifiers - KeyModifiers::SHIFT).is_empty() => {
            m.actions.get(c).cloned()
        }
        _ => None,
    };
    match (key.code, action) {
        (KeyCode::Esc, _) => Vec::new(),
        (_, Some(action)) => run_action(m, &target, &action),
        (_, None) => {
            m.overlay = Overlay::Actions(target);
            Vec::new()
        }
    }
}

/// Applies `edit` to the open form (unless it's creating), then refreshes
/// its checks. Leaving the repo field puts its folders away.
fn edit_form(m: &mut Model, edit: impl FnOnce(&mut NewAgent)) {
    let now = m.clock.mono();
    let limit = m.name_limit;
    if let Overlay::New(form) = &mut m.overlay {
        if let Phase::Submitting { .. } = form.phase {
            return;
        }
        let before = form.task.clone();
        edit(form);
        form.error = None;
        if form.task != before {
            form.prompt_changed(now, limit);
        }
        if form.focus != Field::Repo {
            form.repo.put_away();
        }
    }
}

fn on_new_key(m: &mut Model, key: &KeyEvent) -> Vec<Effect> {
    let Overlay::New(form) = &m.overlay else {
        return Vec::new();
    };
    if let Phase::Submitting { ticket, launch } = &form.phase {
        // Esc backgrounds it: the form closes, the pane stops waiting, and
        // the agent previews once a refresh shows it.
        if key.code == KeyCode::Esc {
            let (ticket, name) = (*ticket, launch.session());
            m.abandon(ticket);
            m.follow = Some(Follow::Started {
                name: Some(name),
                ticket,
            });
            m.overlay = Overlay::None;
        }
        return Vec::new();
    }
    if let Overlay::New(form) = &mut m.overlay
        && form.focus == Field::Repo
    {
        form.error = None;
        match form.repo.press(key, &m.start_dir, m.home.as_deref()) {
            FieldPress::Passed => {}
            FieldPress::Taken => return Vec::new(),
            FieldPress::Asks(read) => return vec![Effect::ReadFolders(read)],
        }
    }
    let Overlay::New(form) = &m.overlay else {
        return Vec::new();
    };
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    if let Some(by) = choosing(key).filter(|_| form.focus == Field::Repo) {
        let RepoRows { mut rows, at } = m.derive(form).repos;
        if let Some(to) = stepped(at, by, rows.len()) {
            edit_form(m, |form| form.repo.choose(rows.swap_remove(to)));
        }
        return Vec::new();
    }
    if let Some(by) = choosing(key).filter(|_| form.focus == Field::Harness) {
        let rows = m.harness_rows(&form.harness);
        if let Some(to) = stepped(rows.at, by, rows.rows.len()) {
            let id = rows.rows[to].0.clone();
            edit_form(m, |form| form.harness = Choice::of(id));
        }
        return Vec::new();
    }
    let harness_fields = m.harness_fields();
    if form.focus == Field::Harness && ctrl(key, 'd') {
        let id = m.highlighted_harness(&form.harness);
        return set_default_harness(m, id);
    }
    if form.focus == Field::Harness && key.code == KeyCode::Esc && !form.harness.text().is_empty() {
        edit_form(m, |form| form.harness = Choice::default());
        return Vec::new();
    }
    let tab_complete = (form.focus == Field::Harness && !form.harness.text().is_empty())
        .then(|| m.highlighted_harness(&form.harness))
        .flatten();
    match key.code {
        KeyCode::Esc => m.overlay = Overlay::None,
        KeyCode::Enter if !alt => return submit(m),
        _ if ctrl(key, 'e') && form.kind.first_field() == FirstField::Prompt => {
            let task = form.task.clone();
            edit_form(m, |form| form.focus = Field::Task);
            return vec![Effect::EditTask(task)];
        }
        KeyCode::Tab => {
            if let Some(id) = tab_complete {
                edit_form(m, |form| form.harness = Choice::of(id));
            } else {
                edit_form(m, |form| {
                    if form.focus == Field::Harness && !form.harness.text().is_empty() {
                        form.harness = Choice::default();
                    }
                    form.focus = form.focus.next_for(harness_fields);
                });
            }
        }
        _ => edit_form(m, |form| edit_new_key(form, key, harness_fields)),
    }
    Vec::new()
}

/// A name has no spaces, so typing or pasting one gives a dash.
fn in_name(c: char) -> char {
    if c.is_whitespace() { '-' } else { c }
}

fn edit_new_key(form: &mut NewAgent, key: &KeyEvent, harness_fields: crate::model::HarnessFields) {
    match key.code {
        _ if adds_line(key)
            && form.focus == Field::Task
            && form.kind.first_field() == FirstField::Prompt =>
        {
            form.task.push('\n');
        }
        _ if ctrl(key, 'r') => form.name.clear(),
        KeyCode::Tab => form.focus = form.focus.next_for(harness_fields),
        KeyCode::BackTab => form.focus = form.focus.previous_for(harness_fields),
        code => match form.focus {
            Field::Task => {
                crate::typed::press(&mut form.task, key);
            }
            Field::Name => {
                let code = match code {
                    KeyCode::Char(c) => KeyCode::Char(in_name(c)),
                    code => code,
                };
                form.name.press(&KeyEvent { code, ..*key });
            }
            Field::Repo => form.repo.edit(key),
            Field::Harness => {
                form.harness.press(key);
            }
        },
    }
}

/// Does what the form's check says ⏎ does: create the agent, start its
/// idle worktree, or attach to it. A task can't reach an exited agent, so
/// that's refused rather than silently dropped.
fn submit(m: &mut Model) -> Vec<Effect> {
    let ticket = m.ticket();
    let Overlay::New(form) = &m.overlay else {
        return Vec::new();
    };
    let derived = m.derive(form);
    if form.enter_goes_on(&derived.submission) {
        let harness_fields = m.harness_fields();
        edit_form(m, |form| form.focus = form.focus.next_for(harness_fields));
        return Vec::new();
    }
    if matches!(m.detected_harnesses, crate::model::DetectedHarnesses::None) {
        if let Overlay::New(form) = &mut m.overlay {
            form.error = Some(Cause::message(
                "no installed harness found on PATH".to_owned(),
            ));
        }
        return Vec::new();
    }
    let chosen_harness = if let Some(id) = form.harness.chosen() {
        Some(id.clone())
    } else if !form.harness.text().is_empty() {
        m.highlighted_harness(&form.harness)
    } else {
        m.active_default_harness().cloned()
    };
    let Some(chosen_harness) = chosen_harness else {
        if let Overlay::New(form) = &mut m.overlay {
            form.focus = Field::Harness;
            form.error = Some(Cause::message("no harness matches".to_owned()));
        }
        return Vec::new();
    };
    let Overlay::New(form) = &mut m.overlay else {
        return Vec::new();
    };
    if let Phase::Submitting { .. } = form.phase {
        return Vec::new();
    }
    let launch = match derived.submission {
        Submission::Ready(launch) => launch,
        Submission::Blocked(blocked) => {
            form.error = blocked.reason().map(Cause::message);
            match blocked {
                Blocked::NoRepo => form.focus = Field::Repo,
                Blocked::NoName => form.focus = Field::Name,
                Blocked::Name
                | Blocked::Empty(_)
                | Blocked::Prompt(_)
                | Blocked::Target(_)
                | Blocked::OnAnotherBranch(_)
                | Blocked::InAnotherRepo(_)
                | Blocked::Checking
                | Blocked::ExitedWithPrompt
                | Blocked::NotNew => {}
            }
            return Vec::new();
        }
    };
    form.phase = Phase::Submitting {
        ticket,
        launch: launch.clone(),
    };
    let session = launch.session();
    m.set_pane(Pane::Connecting {
        name: session.clone(),
        ticket,
        landing: Landing::Preview,
    });
    m.launching.push((ticket, session.clone()));
    m.follow = Some(Follow::Started {
        name: Some(session),
        ticket,
    });
    vec![Effect::Job(Job::Launch {
        launch,
        harness: chosen_harness,
        ticket,
    })]
}

/// For an agent about to be stopped on purpose, whose session ending is no
/// failure to start.
fn let_go_of(m: &mut Model, name: &SessionName) {
    if let Some(tracked) = m.tracked_mut(name) {
        tracked.starting = None;
    }
    if m.pane.session() == Some(name) {
        m.set_pane(Pane::Empty);
    }
}

fn remove(m: &mut Model, approved: Approved, choices: Option<BranchChoices>) -> Vec<Effect> {
    let name = approved.name();
    let called = m.called(&name);
    let had = m.mark(&name);
    if let Err(underway) = m.in_flight.remove(name.clone(), called, had) {
        m.say_busy(&name, underway);
        return Vec::new();
    }
    match approved.plan().deletes() {
        Deletes::Session { .. }
        | Deletes::Agent {
            session: SessionFate::Goes | SessionFate::GoesButScratch | SessionFate::GoesAlone(_),
            ..
        }
        | Deletes::Folder {
            session: SessionFate::Goes | SessionFate::GoesButScratch | SessionFate::GoesAlone(_),
            ..
        } => let_go_of(m, &name),
        Deletes::Agent {
            session: SessionFate::Stays(_),
            ..
        }
        | Deletes::Folder {
            session: SessionFate::Stays(_),
            ..
        } => {}
    }
    m.unmark([&name]);
    vec![Effect::Job(Job::Remove(approved, choices))]
}

fn answered(m: &mut Model, answer: Answer, choices: Option<BranchChoices>) -> Vec<Effect> {
    match answer {
        Answer::Remove(approved) => remove(m, approved, choices),
        Answer::KillOnly(kill) => {
            let_go_of(m, kill.name());
            vec![Effect::Job(Job::Kill(kill))]
        }
    }
}

fn on_confirm_key(m: &mut Model, confirm: Confirm, key: &KeyEvent) -> Vec<Effect> {
    match (confirm, key.code) {
        (Confirm::Kill(running), KeyCode::Char('y') | KeyCode::Enter) => {
            let_go_of(m, running.name());
            vec![Effect::Job(Job::Kill(running.into()))]
        }
        (Confirm::Quit(_), KeyCode::Char('y') | KeyCode::Enter) => vec![Effect::Quit],
        (_, KeyCode::Esc | KeyCode::Char('n' | 'q')) => Vec::new(),
        (Confirm::Switch(ask), code) => switching::on_key(m, ask, code),
        (Confirm::Branches(ask), code) => deleting::on_key(m, ask, code),
        (confirm @ (Confirm::Restart(_) | Confirm::Restarts(_)), code) => {
            restart::on_restart_key(m, confirm, code)
        }
        (
            confirm @ (Confirm::MarkedKills(_)
            | Confirm::MarkedRemovals(_)
            | Confirm::MarkedRestarts(_)),
            code,
        ) => marks::on_confirm_key(m, confirm, code),
        (Confirm::Remove(proposal), KeyCode::Char(key)) => match proposal.answer(key) {
            Ok(answer) => answered(m, answer, None),
            Err(proposal) => {
                m.overlay = Overlay::Confirm(Confirm::Remove(proposal));
                Vec::new()
            }
        },
        (confirm, _) => {
            m.overlay = Overlay::Confirm(confirm);
            Vec::new()
        }
    }
}

/// The row of `rows` drawn on screen row `y`.
fn row_at<T: Clone>(rows: &[(u16, T)], y: u16) -> Option<T> {
    rows.iter()
        .find(|(at, _)| *at == y)
        .map(|(_, row)| row.clone())
}

/// A click over [2] or [3] focuses it with the cursor on the row clicked,
/// taking the keys back from the agent. The wheel moves the cursor of the
/// panel already focused and is ignored elsewhere, so it never changes
/// focus. `None` when it's over neither.
fn on_lower_panel(
    m: &mut Model,
    mouse: MouseEvent,
    at: Position,
    clicked: bool,
) -> Option<Vec<Effect>> {
    let step = if matches!(mouse.kind, MouseEventKind::ScrollUp) {
        -1
    } else {
        1
    };
    let typing = matches!(m.focus(), Focus::Agent(_));
    let over_agent = m.areas.agent_panel.contains(at);
    let over_changes = m.areas.changes_panel.contains(at);
    if !(over_agent || over_changes) {
        return None;
    }
    if !clicked {
        let focused = match m.panel {
            Panel::Agent { .. } => over_agent,
            Panel::Changes => over_changes,
            Panel::Agents | Panel::Main(..) => false,
        };
        if focused && !typing {
            m.move_in_panel(step);
        }
        return Some(Vec::new());
    }
    m.pane.set_nav();
    if over_agent {
        let row = row_at(&m.areas.agent_rows, mouse.row).map(|hit| hit.row);
        m.panel.leave_document();
        if !matches!(m.panel, Panel::Agent { .. }) {
            m.panel = Panel::activity();
        }
        if let Some(row) = row {
            m.point_at(row);
        }
        return Some(Vec::new());
    }
    let row = row_at(&m.areas.change_rows, mouse.row);
    if m.panel.list() == Listed::Changes {
        m.panel.leave_document();
    } else {
        m.enter_changes();
    }
    if let Some(row) = row {
        m.set_changes_row(row);
    }
    Some(Vec::new())
}

fn on_terminal_drag(m: &mut Model, mouse: MouseEvent, at: Position) -> Option<Vec<Effect>> {
    if m.shows_document() || m.peeking() {
        if let Some(c) = m.pane.connection_mut() {
            c.drag = None;
        }
        return None;
    }
    let c = m.pane.connection_mut()?;
    let drag = c.drag?;
    if c.term.modes().mouse == agent_term::MouseReporting::Sgr {
        c.drag = None;
        return None;
    }
    match mouse.kind {
        MouseEventKind::Drag(MouseButton::Left) => {
            if let Some(cell) = CellPos::clamped_within(m.areas.terminal, at) {
                c.drag = Some(drag.move_to(cell));
            }
            Some(Vec::new())
        }
        MouseEventKind::Up(MouseButton::Left) => {
            c.drag = None;
            let drag = CellPos::clamped_within(m.areas.terminal, at)
                .map_or(drag, |cell| drag.move_to(cell));
            if let Some(selection) = drag.selection() {
                let text = c.term.selected_text(selection);
                return Some(copy(m, text));
            }
            Some(Vec::new())
        }
        _ => {
            c.drag = None;
            None
        }
    }
}

fn on_terminal_mouse(
    m: &mut Model,
    mouse: MouseEvent,
    cell: CellPos,
    clicked: bool,
    scrolling: bool,
) -> Vec<Effect> {
    if clicked && m.shows_document() {
        m.focus_document();
        return Vec::new();
    }
    if scrolling && m.shows_document() {
        let up = matches!(mouse.kind, MouseEventKind::ScrollUp);
        m.docs.scroll_by(if up { -SCROLL } else { SCROLL });
        return Vec::new();
    }
    if let Some(c) = m.pane.connection_mut() {
        let modes = c.term.modes();
        let forwards = c.mode == Mode::Agent || (c.mode == Mode::Nav && scrolling);
        if forwards && let Some(bytes) = encode_mouse(mouse.kind, cell, modes) {
            return vec![Effect::Pty {
                to: c.name.clone(),
                bytes,
            }];
        }
        if modes.mouse != agent_term::MouseReporting::Sgr {
            if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
                c.drag = Some(crate::model::Drag::Pressed(cell));
            } else if scrolling && modes.screen == agent_term::Screen::Main {
                c.drag = None;
                let delta = if matches!(mouse.kind, MouseEventKind::ScrollUp) {
                    SCROLL
                } else {
                    -SCROLL
                };
                c.term.scroll(delta);
            }
        }
    }
    Vec::new()
}

fn on_mouse(m: &mut Model, mouse: MouseEvent) -> Vec<Effect> {
    let at = Position::new(mouse.column, mouse.row);
    let clicked = matches!(mouse.kind, MouseEventKind::Down(_));
    if let Focus::Overlay(_) = m.focus() {
        if let Some(c) = m.pane.connection_mut() {
            c.drag = None;
        }
        return Vec::new();
    }
    if let Some(effects) = on_terminal_drag(m, mouse, at) {
        return effects;
    }
    if m.peeking() || m.areas.status.contains(at) {
        return Vec::new();
    }
    let scrolling = matches!(
        mouse.kind,
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
    );
    if clicked || scrolling {
        stop_waiting(m);
    }
    if let Some(cell) = CellPos::within(m.areas.terminal, at) {
        return on_terminal_mouse(m, mouse, cell, clicked, scrolling);
    }
    if clicked && let Some(c) = m.pane.connection_mut() {
        c.drag = None;
    }
    if (clicked || scrolling)
        && let Some(effects) = on_lower_panel(m, mouse, at, clicked)
    {
        return effects;
    }
    if clicked {
        m.pane.set_nav();
        let hit = m
            .areas
            .rows
            .iter()
            .find(|(y, _)| *y == mouse.row)
            .map(|(_, c)| c.clone());
        if let Some(cursor) = hit {
            m.panel = Panel::Agents;
            m.set_cursor(cursor);
        }
    }
    Vec::new()
}

#[cfg(test)]
mod tests;
