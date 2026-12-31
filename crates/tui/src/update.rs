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
use agent_core::config::{KeyField, SavedEntry};
use agent_core::discover::{RepoFolder, Searched, SourceKind};
use agent_core::model::{
    Checkout, Entry, EntryState, Head, Repo, RepoKey, Snapshot, Startable, Unremovable,
};
use agent_core::names::{
    BranchName, CarriageReturn, InvalidPrompt, Prompt, PullRequest, SessionName, WebLink, clean,
};
use agent_core::ops::{
    Approved, BackgroundFate, Deletes, Reached, RemovalPlan, StartFailed, SwitchTo,
};
use agent_core::paths::{AgentWorktree, RepoRoot};
use agent_core::ports::{
    ActivityDetail, CheckState, ClientId, Edit, FileState, Heard, Listing, LocalBranch, Log,
    Observation, Probe, PullChecks, RangeFiles, ReadTo, RepoRefs, TitleRead, TranscriptStamp,
    Unlisted,
};
use agent_core::revision::{Commit, DiffRange};
use agent_core::several::Several;
use agent_core::tenancy::SessionFate;
use agent_term::{CellPos, encode_key, encode_mouse};
use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Position;

use crate::branches::{BranchRow, Unbased, Work};
use crate::cause::Cause;
use crate::document::{DiffKey, Doc, Documents, FolderKey, Hover, Key};
use crate::folders::{FieldPress, FolderRead, NoFolders, PathField, choosing, stepped};
use crate::keymap::Situation;
use crate::keyspec::Sendable;
use crate::log::{EntryKey, Nav};
use crate::model::{
    ActivityRow, Answer, Areas, Arrival, Blocked, ChangesAt, ChangesDrill, ChangesList, ChangesTab,
    CheckHealth, Checked, ChecksLoad, CommentDraft, Company, Confirm, Cursor, DirCheck, Direction,
    Drawn, Edge, Enter, Entering, Errand, Field, FirstField, FirstLine, Focus, Fold, Follow,
    FormKind, HeadLookup, HelpState, INFO_TTL, Inspected, Inspection, Landing, Launchable, Listed,
    ListedAs, LogKey, Look, Mention, Missing, Mode, Model, Moment, NamingState, Need, NewAgent,
    Overlay, Pane, Panel, Peek, Phase, Planning, PromptEdit, Query, Reach, Recipient, RefsLoad,
    RefsNews, Reply, ReplyTo, RepoInput, RepoRows, Screen, Stacking, StatusKind, Submission,
    TerminalFocus, Ticket, Tips, Underway, Unreachable, View, WARNING_TTL, Watch, WatchView,
    WorkRoom, Written, elsewhere_banner, fuzzy_match, match_rank, repo_matches, unlisted,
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
use crate::typed::{Columns, Message};
use crate::view::display_path;
use crate::worker::{
    Arrived, Gone, ImageError, Job, Making, Move, Msg, NewSource, Outcome, OutputRead,
    OutputRequest, ScrollbackRead, SendError, Sightings, SourceAdded,
};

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
        reuse: Vec<(PathBuf, agent_core::ports::FileDiff)>,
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
        harness: agent_core::ports::HarnessId,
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

fn ctrl(key: &KeyEvent, c: char) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char(c)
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
            edit_form(m, |form| {
                for c in sanitize_paste(text).chars() {
                    type_into(form, c);
                }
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
        Overlay::Switcher(switcher) => {
            for c in sanitize_paste(text).chars().filter(|c| !c.is_control()) {
                switcher.query.push(c);
            }
        }
        Overlay::Move(moving) => moving.paste(&pasted_text(text)),
        Overlay::Picker(picker) => picker.field.paste(&pasted_text(text)),
        Overlay::HarnessPicker(picker) => {
            picker.field.edit(|t| {
                for c in sanitize_paste(text).chars().filter(|c| !c.is_control()) {
                    t.push(c);
                }
            });
        }
        Overlay::Confirm(_)
        | Overlay::Help(_)
        | Overlay::Actions(_)
        | Overlay::Planning { .. }
        | Overlay::Gathering(_) => {
            m.info("paste not taken: Esc closes this first");
        }
    }
    Vec::new()
}

/// A paste for the agent being typed into, if one is.
fn forward_paste(m: &Model, text: &str) -> Option<Vec<Effect>> {
    let c = m.pane.connection().filter(|c| c.mode == Mode::Agent)?;
    Some(vec![Effect::Pty {
        to: c.name.clone(),
        bytes: paste_bytes(&sanitize_paste(text), c.term.modes()),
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
    m.overlay = Overlay::None;
    match result {
        Ok(plan) => m.overlay = Overlay::Confirm(Confirm::Remove(plan.into())),
        Err(e) => m.failed(&e),
    }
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
                m.info(format!("closed {n} other window(s) on {called}"));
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

/// One that wasn't removed gets its mark back if it is still listed. Once
/// every removal has answered, one status says how they went.
fn on_removed(m: &mut Model, name: &SessionName, result: Result<Gone, Cause>) -> Vec<Effect> {
    if let Some(batch) = &mut m.removals
        && batch.answer(name, result) == crate::marks::Mark::Marked
        && m.snapshot().is_some_and(|s| s.entry(name).is_some())
    {
        m.track(name).mark = crate::marks::Mark::Marked;
    }
    if let Some(done) = m.removals.take_if(|batch| batch.is_done()) {
        let (text, kind) = done.summary(m);
        m.status = Some(crate::model::Status {
            text,
            kind,
            at: m.clock.mono(),
        });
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
    if matches!(watched.and_then(|w| w.watch.log.as_ref()), Some(Ok(Some(detail))) if matches!(detail.outcome, agent_core::ports::Outcome::Finished { .. }))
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
    let known: HashSet<SessionName> = listed.chain(m.moves.names()).cloned().collect();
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
        "{n} comment{} drafted for {} · s sends them",
        if n == 1 { "" } else { "s" },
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
    let mut effects = Vec::new();
    let to = match code {
        KeyCode::Char('j') | KeyCode::Down => crate::review::step(lines, at, 1),
        KeyCode::Char('k') | KeyCode::Up => crate::review::step(lines, at, -1),
        KeyCode::Char('g') | KeyCode::Home => crate::review::first(lines),
        KeyCode::Char('G') | KeyCode::End => crate::review::last(lines),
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
                | crate::review::LineKind::Context => return Some(effects),
            });
            m.diff_view.owner = None;
            return Some(effects);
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
            return Some(copy(m, text));
        }
        KeyCode::Char('e') => {
            let line = lines.get(at)?;
            if !matches!(line.kind, crate::review::LineKind::Entry(_)) {
                return None;
            }
            let root = selected_root(m)?;
            effects.push(Effect::Edit(Open::File {
                root,
                file: line.path.clone(),
            }));
            return Some(effects);
        }
        KeyCode::PageDown | KeyCode::PageUp => {
            scroll_page(m, code);
            return Some(effects);
        }
        _ => return None,
    };
    if let Some(to) = to {
        m.diff_view.cursor = to;
        m.reveal_line();
    }
    Some(effects)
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
    let to = match code {
        KeyCode::Char('j') | KeyCode::Down => crate::review::step(lines, at, 1),
        KeyCode::Char('k') | KeyCode::Up => crate::review::step(lines, at, -1),
        KeyCode::Char('g') | KeyCode::Home => crate::review::first(lines),
        KeyCode::Char('G') | KeyCode::End => crate::review::last(lines),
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
    if let Some(to) = to {
        m.diff_view.cursor = to;
        m.reveal_line();
    }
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
    let (to, motion) = match code {
        KeyCode::Char('j') | KeyCode::Down => {
            let to = (at + 1).min(last);
            (to, down(to))
        }
        KeyCode::Char('k') | KeyCode::Up => (at.saturating_sub(1), Motion::Up),
        KeyCode::Char('g') | KeyCode::Home => (0, Motion::Start),
        KeyCode::Char('G') | KeyCode::End => (last, Motion::End),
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
        KeyCode::Char('e') => return Some(Step::Edit(edit_log(&contents.source, editing?, at))),
        _ => return None,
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

/// Control characters other than newlines and tabs could end a bracketed
/// paste early and run the rest as keystrokes.
fn sanitize_paste(text: &str) -> String {
    clean(text, CarriageReturn::Keep, None)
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
    match code {
        KeyCode::Esc | KeyCode::Backspace => m.panel.leave_document(),
        KeyCode::Char('1' | '2' | '3') => {
            m.panel.leave_document();
            return focus_key(m, code);
        }
        KeyCode::Char('j') | KeyCode::Down => m.docs.scroll_by(1),
        KeyCode::Char('k') | KeyCode::Up => m.docs.scroll_by(-1),
        KeyCode::Char('g') | KeyCode::Home => m.docs.scroll_to_start(),
        KeyCode::Char('G') | KeyCode::End => m.docs.scroll_to_end(),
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
    match key.code {
        KeyCode::Char('d') if ctrl(key, 'd') => half_page(m, Direction::Forward),
        KeyCode::Char('u') if ctrl(key, 'u') => half_page(m, Direction::Back),
        KeyCode::Char('J') if m.hover().is_some() => m.docs.scroll_by(SCROLL),
        KeyCode::Char('K') if m.hover().is_some() => m.docs.scroll_by(-SCROLL),
        KeyCode::PageDown => m.page_in_panel(m.half_page() * 2),
        KeyCode::PageUp => m.page_in_panel(-m.half_page() * 2),
        KeyCode::Char('j') | KeyCode::Down => m.move_in_panel(1),
        KeyCode::Char('k') | KeyCode::Up => m.move_in_panel(-1),
        KeyCode::Char('g') | KeyCode::Home => m.panel_to_edge(Edge::First),
        KeyCode::Char('G') | KeyCode::End => m.panel_to_edge(Edge::Last),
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
                if m.underway(&name) == Some(Underway::Moving) {
                    m.say_busy(&name, Underway::Moving);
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
        Unreachable::Busy(underway) => format!("{called} is {}", underway.says()),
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

/// Query editing for the switcher. Other keys are ignored.
fn edit_query(query: &mut Query, key: &KeyEvent, len: usize, keys: &Sendable) {
    match key.code {
        KeyCode::Down => query.step(1, len),
        KeyCode::Up => query.step(-1, len),
        _ if ctrl(key, 'n') || keys.pressed(KeyField::Nav, key) => query.step(1, len),
        _ if ctrl(key, 'p') => query.step(-1, len),
        KeyCode::Backspace => query.pop(),
        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => query.push(c),
        _ => {}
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
        &help.filter,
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
        KeyCode::Backspace => {
            help.filter.pop();
            help.selected = 0;
        }
        KeyCode::Char(c) if !control => {
            help.typing = true;
            help.filter.push(c);
            help.selected = 0;
        }
        _ => {}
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
        Overlay::Actions(target) => on_actions_key(m, target, &key),
        Overlay::HarnessPicker(picker) => on_harness_picker_key(m, picker, &key),
    }
}

fn on_harnesses_detected(
    m: &mut Model,
    ticket: Ticket,
    installed: Vec<agent_core::ports::HarnessId>,
) -> Vec<Effect> {
    if m.harnesses_ticket != Some(ticket) {
        return Vec::new();
    }
    m.harnesses_ticket = None;
    m.detected_harnesses = crate::model::DetectedHarnesses::from_installed(installed);
    if !m.has_harness_picker() {
        match &mut m.overlay {
            Overlay::New(form) if form.focus == Field::Harness => form.focus = Field::Task,
            Overlay::HarnessPicker(picker) => {
                m.overlay = match picker.target {
                    crate::model::HarnessTarget::NewNoRepo => Overlay::Talk(Recipient::NoRepo),
                    crate::model::HarnessTarget::SwitchAgent { .. } => Overlay::None,
                };
            }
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
            agent_core::ports::HarnessId,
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
    let Overlay::HarnessPicker(picker) = &mut m.overlay else {
        return;
    };
    let crate::model::HarnessTarget::SwitchAgent { estimate, mode, .. } = &mut picker.target else {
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

fn toggle_switch_mode(target: &mut crate::model::HarnessTarget) {
    if let crate::model::HarnessTarget::SwitchAgent { estimate, mode, .. } = target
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
    if !matches!(m.reach(entry), Reach::Other { .. }) {
        return Vec::new();
    }
    let Ok(at) = entry.startable() else {
        return Vec::new();
    };
    let name = entry.name().clone();
    if m.moves_here().is_some_and(|(n, _)| n == &name) {
        return Vec::new();
    }
    if m.elsewhere(&name) {
        m.info(format!("{} is open in another window", m.called(&name)));
        return Vec::new();
    }
    let current = entry.harness().cloned();
    let shown = entry.session().cloned().map(Box::new);
    let mut field = crate::model::HarnessField::default();
    if let Some(id) = current.clone() {
        field.choose(id);
    }
    let estimate_ticket = m.ticket();
    m.overlay = Overlay::HarnessPicker(crate::model::HarnessPicker {
        target: crate::model::HarnessTarget::SwitchAgent {
            at: Box::new(at.clone()),
            shown,
            current,
            estimate: crate::model::HandoffEstimate::Checking(estimate_ticket),
            mode: agent_core::handoff::SwitchMode::Transfer,
            step: crate::model::SwitchStep::ChooseHarness,
        },
        field,
    });
    vec![Effect::Job(Job::EstimateHandoff {
        at,
        ticket: estimate_ticket,
    })]
}

fn on_choose_model_key(
    m: &mut Model,
    mut picker: crate::model::HarnessPicker,
    key: &KeyEvent,
) -> Vec<Effect> {
    if key.code == KeyCode::Enter {
        let crate::model::HarnessTarget::SwitchAgent {
            ref at,
            ref shown,
            mode,
            step:
                crate::model::SwitchStep::ChooseModel {
                    ref target,
                    ref model,
                },
            ..
        } = picker.target
        else {
            m.overlay = Overlay::HarnessPicker(picker);
            return Vec::new();
        };
        let chosen = match model.parsed() {
            Ok(chosen) => chosen,
            Err(why) => {
                m.error(why.to_string());
                m.overlay = Overlay::HarnessPicker(picker);
                return Vec::new();
            }
        };
        let to = SwitchTo {
            harness: target.clone(),
            model: chosen,
            mode,
        };
        return switching::request(m, (**at).clone(), shown.as_deref().cloned(), to);
    }

    if let crate::model::HarnessTarget::SwitchAgent {
        estimate,
        mode,
        step,
        ..
    } = &mut picker.target
        && let crate::model::SwitchStep::ChooseModel { model, .. } = step
    {
        match key.code {
            KeyCode::Tab => {
                if matches!(estimate, crate::model::HandoffEstimate::Available(_)) {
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
            KeyCode::Esc if model.text().is_empty() => {
                *step = crate::model::SwitchStep::ChooseHarness;
            }
            KeyCode::Esc => model.clear(),
            _ if ctrl(key, 'u') => model.clear(),
            _ if ctrl(key, 'w') => model.edit(delete_word),
            KeyCode::Backspace => model.edit(|t| {
                t.pop();
            }),
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL) && !c.is_control() =>
            {
                model.edit(|t| t.push(c));
            }
            _ => {}
        }
    }
    m.overlay = Overlay::HarnessPicker(picker);
    Vec::new()
}

fn confirm_harness_picker(m: &mut Model, mut picker: crate::model::HarnessPicker) -> Vec<Effect> {
    let Some(id) = m.highlighted_harness(&picker.field) else {
        m.info("no harness matches");
        m.overlay = Overlay::HarnessPicker(picker);
        return Vec::new();
    };
    match picker.target {
        crate::model::HarnessTarget::NewNoRepo => {
            m.errand.set_harness(id);
            m.overlay = Overlay::Talk(Recipient::NoRepo);
            Vec::new()
        }
        crate::model::HarnessTarget::SwitchAgent {
            at,
            shown,
            current,
            estimate,
            mode,
            ..
        } => {
            let label = m.harness_label_of(&id).to_owned();
            if current.as_ref() == Some(&id) {
                m.overlay = Overlay::None;
                m.info(format!("{} already uses {label}", m.called(&at.name())));
                return Vec::new();
            }
            picker.target = crate::model::HarnessTarget::SwitchAgent {
                at,
                shown,
                current,
                estimate,
                mode,
                step: crate::model::SwitchStep::ChooseModel {
                    target: id,
                    model: crate::model::ModelField::default(),
                },
            };
            m.overlay = Overlay::HarnessPicker(picker);
            Vec::new()
        }
    }
}

fn on_harness_picker_key(
    m: &mut Model,
    mut picker: crate::model::HarnessPicker,
    key: &KeyEvent,
) -> Vec<Effect> {
    if matches!(
        picker.target,
        crate::model::HarnessTarget::SwitchAgent {
            step: crate::model::SwitchStep::ChooseModel { .. },
            ..
        }
    ) {
        return on_choose_model_key(m, picker, key);
    }
    if let Some(by) = choosing(key) {
        let rows = m.harness_rows(&picker.field);
        if let Some(to) = stepped(rows.at, by, rows.rows.len()) {
            picker.field.choose(rows.rows[to].0.clone());
        }
        m.overlay = Overlay::HarnessPicker(picker);
        return Vec::new();
    }
    match key.code {
        KeyCode::Esc => {
            if picker.field.text().is_empty() {
                if matches!(picker.target, crate::model::HarnessTarget::NewNoRepo) {
                    m.overlay = Overlay::Talk(Recipient::NoRepo);
                } else {
                    m.overlay = Overlay::None;
                }
            } else {
                picker.field.clear_filter();
                m.overlay = Overlay::HarnessPicker(picker);
            }
        }
        KeyCode::Tab => {
            toggle_switch_mode(&mut picker.target);
            m.overlay = Overlay::HarnessPicker(picker);
        }
        KeyCode::Enter => return confirm_harness_picker(m, picker),
        _ if ctrl(key, 'd') => {
            if let Some(id) = m
                .highlighted_harness(&picker.field)
                .filter(|id| id != &m.harness)
            {
                let ticket = m.ticket();
                m.default_harness_ticket = Some(ticket);
                m.overlay = Overlay::HarnessPicker(picker);
                return vec![Effect::Job(Job::SetDefaultHarness {
                    id,
                    home: m.home.clone(),
                    ticket,
                })];
            }
            m.overlay = Overlay::HarnessPicker(picker);
        }
        _ if ctrl(key, 'u') => {
            picker.field.clear_filter();
            m.overlay = Overlay::HarnessPicker(picker);
        }
        _ if ctrl(key, 'w') => {
            picker.field.edit(delete_word);
            m.overlay = Overlay::HarnessPicker(picker);
        }
        KeyCode::Backspace => {
            picker.field.edit(|t| {
                t.pop();
            });
            m.overlay = Overlay::HarnessPicker(picker);
        }
        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) && !c.is_control() => {
            picker.field.edit(|t| t.push(c));
            m.overlay = Overlay::HarnessPicker(picker);
        }
        _ => m.overlay = Overlay::HarnessPicker(picker),
    }
    Vec::new()
}

/// The editing keys the send box and the comment box share. Up and down
/// move between wrapped rows, so they need the columns of the box, which
/// the one-row comment box has none of. Query and form fields stay
/// single-line strings.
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
            let mut picker = crate::model::HarnessPicker::default();
            if let Some(id) = m.errand.harness().cloned() {
                picker.field.choose(id);
            }
            m.overlay = Overlay::HarnessPicker(picker);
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
        _ => edit_query(&mut switcher.query, key, rows.len(), &m.keys),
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
    result: Result<agent_core::ports::PullRequestHead, Cause>,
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
    let linked = switcher::linked(&switcher.query.text).filter(|pr| m.pulls.find(pr).is_none());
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
                code => {
                    let nav = m.keys.pressed(KeyField::Nav, key).then_some(1);
                    if let Some(by) = choosing(key).or(nav) {
                        let at = picked(&picker, &rows).map(|(at, _)| at);
                        let to = stepped(at, by, rows.len());
                        if let Some(repo) = to.and_then(|to| rows[to].repo()) {
                            picker.field.choose(repo.clone());
                        }
                    } else {
                        picker.field.edit(|text| match code {
                            KeyCode::Backspace => {
                                text.pop();
                            }
                            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                                text.push(c);
                            }
                            _ => {}
                        });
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

/// Types `c` into the focused field of the new-agent form, dropping what
/// the field can't hold.
fn type_into(form: &mut NewAgent, c: char) {
    match form.focus {
        Field::Task if !c.is_control() || c == '\n' || c == '\t' => form.task.push(c),
        Field::Name if c.is_whitespace() => form.name.push('-'),
        Field::Name if !c.is_control() => form.name.push(c),
        Field::Repo if !c.is_control() => form.repo.edit(|text| text.push(c)),
        Field::Harness if !c.is_control() => form.harness.edit(|text| text.push(c)),
        Field::Task | Field::Name | Field::Repo | Field::Harness => {}
    }
}

/// Deletes the last word of `text`, and the space before it.
fn delete_word(text: &mut String) {
    let trimmed = text.trim_end_matches([' ', '\n', '-', '/']).len();
    let start = text[..trimmed]
        .rfind([' ', '\n', '-', '/'])
        .map_or(0, |i| i + 1);
    text.truncate(start);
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
            edit_form(m, |form| form.harness.choose(id));
        }
        return Vec::new();
    }
    let harness_fields = m.harness_fields();
    if form.focus == Field::Harness && ctrl(key, 'd') {
        if let Some(id) = m
            .highlighted_harness(&form.harness)
            .filter(|id| id != &m.harness)
        {
            let ticket = m.ticket();
            m.default_harness_ticket = Some(ticket);
            return vec![Effect::Job(Job::SetDefaultHarness {
                id,
                home: m.home.clone(),
                ticket,
            })];
        }
        return Vec::new();
    }
    if form.focus == Field::Harness && key.code == KeyCode::Esc && !form.harness.text().is_empty() {
        edit_form(m, |form| form.harness.clear_filter());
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
                edit_form(m, |form| form.harness.choose(id));
            } else {
                edit_form(m, |form| {
                    if form.focus == Field::Harness && !form.harness.text().is_empty() {
                        form.harness.clear_filter();
                    }
                    form.focus = form.focus.next_for(harness_fields);
                });
            }
        }
        _ => edit_form(m, |form| edit_new_key(form, key, harness_fields)),
    }
    Vec::new()
}

fn edit_new_key(form: &mut NewAgent, key: &KeyEvent, harness_fields: crate::model::HarnessFields) {
    match key.code {
        KeyCode::Enter
            if form.focus == Field::Task && form.kind.first_field() == FirstField::Prompt =>
        {
            form.task.push('\n');
        }
        _ if ctrl(key, 'j')
            && form.focus == Field::Task
            && form.kind.first_field() == FirstField::Prompt =>
        {
            form.task.push('\n');
        }
        _ if ctrl(key, 'r') => form.name.clear(),
        _ if ctrl(key, 'u') => match form.focus {
            Field::Task => form.task.clear(),
            Field::Name => form.name.clear(),
            Field::Repo => form.repo = PathField::default(),
            Field::Harness => form.harness.clear_filter(),
        },
        _ if ctrl(key, 'w') => match form.focus {
            Field::Task => delete_word(&mut form.task),
            Field::Name => delete_word(&mut form.name),
            Field::Repo => form.repo.edit(delete_word),
            Field::Harness => form.harness.edit(delete_word),
        },
        KeyCode::Tab => form.focus = form.focus.next_for(harness_fields),
        KeyCode::BackTab => form.focus = form.focus.previous_for(harness_fields),
        KeyCode::Backspace => match form.focus {
            Field::Task => {
                form.task.pop();
            }
            Field::Name => {
                form.name.pop();
            }
            Field::Repo => form.repo.edit(|text| {
                text.pop();
            }),
            Field::Harness => form.harness.edit(|text| {
                text.pop();
            }),
        },
        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            type_into(form, c);
        }
        _ => {}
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

fn remove(m: &mut Model, approved: Approved) -> Vec<Effect> {
    match approved.plan().deletes() {
        Deletes::Session { .. }
        | Deletes::Agent {
            session: SessionFate::Goes | SessionFate::GoesButScratch | SessionFate::GoesAlone(_),
            ..
        }
        | Deletes::Folder {
            session: SessionFate::Goes | SessionFate::GoesButScratch | SessionFate::GoesAlone(_),
            ..
        } => let_go_of(m, &approved.name()),
        Deletes::Agent {
            session: SessionFate::Stays(_),
            ..
        }
        | Deletes::Folder {
            session: SessionFate::Stays(_),
            ..
        } => {}
    }
    let name = approved.name();
    let called = m.called(&name);
    let had = m.mark(&name);
    m.unmark([&name]);
    let batch = m.removals.get_or_insert_with(Default::default);
    batch.add(name, called, had);
    vec![Effect::Job(Job::Remove(approved))]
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
            Ok(Answer::Remove(approved)) => remove(m, approved),
            Ok(Answer::KillOnly(kill)) => {
                let_go_of(m, kill.name());
                vec![Effect::Job(Job::Kill(kill))]
            }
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
mod tests {
    use crate::track::{LOG_REFRESH, LOG_SLOW_REFRESH, PROBE_EVERY, TreeSource};

    use crate::model::{Found, Unsent};

    use agent_core::activity::Hold;
    use agent_core::discover::{Observation, assemble};
    use agent_core::paths::{Layout, RepoRoot};
    use agent_core::ports::{
        BranchPullRequest, Identity, RepoWorktrees, SessionInfo, SessionStatus,
    };
    use agent_core::revision::{BranchBase, BranchRange, Commit};
    use agent_core::testing::{commit, edited_refs, local_branch, remote_branch, sha};
    use crossterm::event::KeyEvent;

    use super::*;
    use crate::fixtures::tick;
    use crate::fixtures::{asking, name, reported, wt};
    use crate::model::{Blocked, CheckoutNaming, Launchable, NameCheck, PrBranch, Row, Visibility};

    fn own_head(branch: &str) -> agent_core::ports::PullRequestHead {
        agent_core::ports::PullRequestHead {
            branch: branch.parse().expect("parses"),
            cross_repository: false,
        }
    }

    fn switcher_names(m: &Model, query: &str) -> Vec<SessionName> {
        let mut switcher = Switcher::default();
        switcher.query.text = query.into();
        switcher::rows(m, &switcher)
            .into_iter()
            .filter_map(|row| match row {
                SwitchRow::Agent { name, .. } => Some(name),
                SwitchRow::Finding(_) | SwitchRow::Checkout(_) => None,
            })
            .collect()
    }

    #[test]
    fn the_keys_for_the_tree_change_nothing_in_changes_for_an_agent_with_no_repo() {
        for view in [ChangesView::Tree, ChangesView::Flat] {
            for pressed in ['`', '-', '='] {
                let mut m = crate::fixtures::exited_with_no_repo("stats", "pull stats");
                m.enter_changes();
                m.changes_view = view;
                let src = HashSet::from([PathBuf::from("src")]);
                let folded = HashMap::from([(TreeSource::Uncommitted, src)]);
                m.track(&name("stats")).collapsed = folded.clone();
                update(&mut m, key(KeyCode::Char(pressed)));
                let context = format!("{view:?} {pressed}");
                assert_eq!(m.changes_view, view, "{context}");
                assert_eq!(m.track(&name("stats")).collapsed, folded, "{context}");
                assert!(m.status.is_none(), "{context}");
            }
        }
    }

    #[test]
    fn removing_an_agent_with_no_repo_asks_what_is_in_its_folder() {
        let mut m = crate::fixtures::fleet_beside(1, &["stats"]);
        m.set_cursor(Cursor::Entry(name("stats")));
        let effects = update(&mut m, key(KeyCode::Char('D')));
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::Job(Job::PlanRemoval { target: agent_core::model::Removable::Folder(folder), .. })]
                    if folder.name().as_str() == "stats"
            ),
            "asks for a plan"
        );
        assert!(matches!(m.overlay, Overlay::Planning { .. }));
    }

    #[test]
    fn an_empty_folder_goes_with_y_and_one_with_files_only_with_a_capital_y() {
        for (files, wrong, right) in [(false, 'Y', 'y'), (true, 'y', 'Y')] {
            let world = agent_core::testing::World::new();
            let folder = world.own_folder("stats");
            if files {
                std::fs::write(folder.path().join("a"), "x").expect("writes");
            }
            let plan = crate::fixtures::planned_removal(&world, "stats");
            let mut m = crate::fixtures::fleet_beside(1, &["stats"]);
            m.overlay = Overlay::Confirm(Confirm::Remove(plan.into()));
            assert!(update(&mut m, key(KeyCode::Char(wrong))).is_empty());
            let effects = update(&mut m, key(KeyCode::Char(right)));
            assert!(matches!(effects.as_slice(), [Effect::Job(Job::Remove(_))]));
        }
    }

    #[test]
    fn killing_an_exited_agent_with_no_repo_says_what_removes_it() {
        let mut m = crate::fixtures::exited_with_no_repo("stats", "pull stats");
        assert!(update(&mut m, key(KeyCode::Char('d'))).is_empty());
        let status = m.status.expect("says why");
        assert_eq!(status.text, "pull stats isn't running. D removes it");
    }

    #[test]
    fn typing_the_name_of_an_idle_agent_with_no_repo_starts_it_in_its_folder() {
        let layout = Layout::new("/w".into()).expect("absolute");
        let folder = layout.own_folder("stats".parse().expect("parses"));
        let obs = Observation {
            folders: vec![agent_core::discover::SeenFolder {
                folder: folder.clone(),
                about: agent_core::model::OneOff::default(),
            }],
            ..Observation::default()
        };
        let snapshot = assemble(&obs, &layout, &[], agent_core::testing::NAME_LIMIT).0;
        let mut m = crate::fixtures::model("/elsewhere");
        update(&mut m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
        let mut form = NewAgent::new(FormKind::New, None);
        form.name = "stats".into();
        let submission = m.derive(&form).submission;
        assert!(
            matches!(&submission, Submission::Ready(Launchable::Start { at, .. })
                if at.cwd() == folder.path()),
            "{submission:?}"
        );
    }

    fn snapshot(sessions: Vec<SessionInfo>, pins: &[&str]) -> agent_core::model::Snapshot {
        snapshot_with_web(wt("/src/web"), sessions, pins)
    }

    fn snapshot_with_web(
        web: agent_core::model::Worktree,
        sessions: Vec<SessionInfo>,
        pins: &[&str],
    ) -> agent_core::model::Snapshot {
        let obs = Observation {
            sessions: agent_core::testing::standing(sessions),
            repos: vec![
                (
                    RepoRoot::new("/src/api".into()).expect("absolute"),
                    RepoWorktrees {
                        main: wt("/src/api"),
                        linked: vec![wt("/w/api/fix"), wt("/w/api/idle")],
                    },
                ),
                (
                    RepoRoot::new("/src/web".into()).expect("absolute"),
                    RepoWorktrees {
                        main: web,
                        linked: Vec::new(),
                    },
                ),
            ],
            ..Observation::default()
        };
        let pins: Vec<SessionName> = pins.iter().map(|p| name(p)).collect();
        assemble(
            &obs,
            &Layout::new("/w".into()).expect("absolute"),
            &pins,
            agent_core::testing::NAME_LIMIT,
        )
        .0
    }

    fn root(path: &str) -> RepoRoot {
        RepoRoot::new(path.into()).expect("absolute")
    }

    /// A snapshot with `extra` repos (main checkout only) beyond `api` and `web`.
    fn snapshot_with(extra: &[&str]) -> agent_core::model::Snapshot {
        let mut obs = Observation {
            sessions: agent_core::tenancy::SessionListing::default(),
            repos: vec![
                (
                    root("/src/api"),
                    RepoWorktrees {
                        main: wt("/src/api"),
                        linked: Vec::new(),
                    },
                ),
                (
                    root("/src/web"),
                    RepoWorktrees {
                        main: wt("/src/web"),
                        linked: Vec::new(),
                    },
                ),
            ],
            ..Observation::default()
        };
        for path in extra {
            obs.repos.push((
                root(path),
                RepoWorktrees {
                    main: wt(path),
                    linked: Vec::new(),
                },
            ));
        }
        assemble(
            &obs,
            &Layout::new("/w".into()).expect("absolute"),
            &[],
            agent_core::testing::NAME_LIMIT,
        )
        .0
    }

    /// [0] as drawn with `rows` showing.
    fn paged(m: &mut Model, rows: usize) {
        m.areas.main = Some(crate::model::MainLayout {
            height: rows,
            ..Default::default()
        });
    }

    #[test]
    fn ctrl_d_and_ctrl_u_move_half_a_page_in_the_focused_panel() {
        let mut m = model(&[]);
        m.areas.page = 6;
        let selected_before = selected(&m);
        update(&mut m, key_with(KeyCode::Char('d'), KeyModifiers::CONTROL));
        assert_ne!(selected(&m), selected_before, "moves the selection in [1]");
        assert_eq!(
            selected(&m).as_deref(),
            Some("idle"),
            "stops at the end rather than wrapping"
        );
        m.panel = Panel::activity();
        paged(&mut m, 6);
        update(&mut m, key_with(KeyCode::Char('d'), KeyModifiers::CONTROL));
        assert_eq!(m.docs.scroll, 3, "from [2] it's half a page of [0]");
        update(&mut m, key_with(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(m.docs.scroll, 0);
        paged(&mut m, 1);
        update(&mut m, key_with(KeyCode::Char('d'), KeyModifiers::CONTROL));
        assert_eq!(m.docs.scroll, 1, "at least one row");
    }

    #[test]
    fn enter_on_an_agent_still_being_created_does_nothing_until_its_launch_lands() {
        let mut m = model(&[]);
        let ticket = m.ticket();
        m.launching.push((ticket, name("idle")));
        m.set_cursor(Cursor::Entry(name("idle")));
        assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
        assert!(
            m.status
                .as_ref()
                .is_some_and(|s| s.text.contains("still starting"))
        );
        assert!(matches!(m.pane, Pane::Empty), "no connection was started");
        // A refresh showing the worktree idle doesn't lift the guard.
        update(
            &mut m,
            Msg::Snapshot(Ok((snapshot(Vec::new(), &[]), Vec::new()))),
        );
        m.set_cursor(Cursor::Entry(name("idle")));
        assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
        // The launch landing does, whichever way it went.
        update(
            &mut m,
            Msg::Launched {
                ticket,
                result: Err(Cause::message("no".into())),
            },
        );
        assert_eq!(m.launching.len(), 0);
        let effects = update(&mut m, key(KeyCode::Enter));
        assert!(
            matches!(effects.as_slice(), [Effect::Job(Job::Start { .. })]),
            "the idle worktree starts as usual"
        );
    }

    fn picks_for(m: &Model, text: &str) -> String {
        let mut picker = RepoPicker::default();
        picker.field.paste(text);
        let home = m.home.as_deref();
        picker.follow(&m.start_dir, home, m.clock.mono());
        format!("{:?}", picks(m, &picker))
    }

    fn rows(rows: &[Pick]) -> String {
        format!("{rows:?}")
    }

    #[test]
    fn the_picker_offers_the_repos_of_the_config_then_the_others_each_once() {
        let mut m = model(&[]);
        crate::fixtures::catalogued(&mut m, vec![root("/srv/code/tools"), root("/src/api")]);
        assert_eq!(
            picks_for(&m, ""),
            rows(&[
                Pick::Listed(root("/src/api")),
                Pick::Known(root("/srv/code/tools")),
                Pick::Listed(root("/src/web")),
            ]),
            "api isn't offered twice"
        );
        assert_eq!(
            picks_for(&m, "to"),
            rows(&[Pick::Known(root("/srv/code/tools"))])
        );
        assert_eq!(picks_for(&m, "zzz"), "[]");
        assert_eq!(picks_for(&m, "~bob/x"), "[]");
    }

    #[test]
    fn the_picker_puts_an_exact_name_before_a_longer_one_within_its_group() {
        let mut m = model(&[]);
        crate::fixtures::catalogued(&mut m, vec![root("/srv/apis"), root("/srv/api")]);
        assert_eq!(
            picks_for(&m, "api"),
            rows(&[
                Pick::Listed(root("/src/api")),
                Pick::Known(root("/srv/api")),
                Pick::Known(root("/srv/apis")),
            ])
        );
    }

    #[test]
    fn picking_a_catalogue_repo_lists_it_then_focuses_it_once_it_shows() {
        let mut m = model(&[]);
        crate::fixtures::catalogued(&mut m, vec![root("/srv/code/tools")]);
        update(&mut m, key(KeyCode::Char('p')));
        type_text(&mut m, "tools");
        let effects = update(&mut m, key(KeyCode::Enter));
        assert!(
            matches!(effects.as_slice(), [Effect::Job(Job::ListRepo(dir))] if dir == std::path::Path::new("/srv/code/tools"))
        );
        assert!(matches!(m.overlay, Overlay::None));

        update(
            &mut m,
            Msg::Done(Ok(Outcome::Listed(agent_core::ops::Listed {
                repo: root("/srv/code/tools"),
                listing: Listing::Added,
            }))),
        );
        let following = Some(Follow::Repo {
            root: root("/srv/code/tools"),
            until: m.snapshots + 2,
        });
        assert_eq!(m.follow, following);
        update(&mut m, Msg::Snapshot(Ok((snapshot_with(&[]), Vec::new()))));
        assert_eq!(
            m.follow, following,
            "a refresh from before the listing keeps the follow"
        );
        update(
            &mut m,
            Msg::Snapshot(Ok((snapshot_with(&["/srv/code/tools"]), Vec::new()))),
        );
        assert_eq!(m.follow, None);
        assert_eq!(selected(&m).as_deref(), Some("tools"));
    }

    #[test]
    fn a_name_nothing_has_keeps_the_picker_open() {
        let mut m = model(&[]);
        update(&mut m, key(KeyCode::Char('p')));
        type_text(&mut m, "zzz");
        assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
        assert!(matches!(m.overlay, Overlay::Picker(_)));
    }

    #[test]
    fn a_listed_repo_that_never_shows_stops_being_followed() {
        let mut m = model(&[]);
        update(
            &mut m,
            Msg::Done(Ok(Outcome::Listed(agent_core::ops::Listed {
                repo: root("/srv/code/tools"),
                listing: Listing::Added,
            }))),
        );
        update(&mut m, Msg::Snapshot(Ok((snapshot_with(&[]), Vec::new()))));
        assert!(m.follow.is_some());
        update(&mut m, Msg::Snapshot(Ok((snapshot_with(&[]), Vec::new()))));
        assert_eq!(
            m.follow, None,
            "the refresh the listing caused didn't show it, so later picks aren't blocked"
        );
    }

    #[test]
    fn listing_a_repo_doesnt_clobber_a_launch_being_followed() {
        let mut m = model(&[]);
        let ticket = m.ticket();
        m.follow = Some(Follow::Started {
            name: Some(name("web")),
            ticket,
        });
        update(
            &mut m,
            Msg::Done(Ok(Outcome::Listed(agent_core::ops::Listed {
                repo: root("/srv/code/tools"),
                listing: Listing::AlreadyListed,
            }))),
        );
        assert_eq!(
            m.follow,
            Some(Follow::Started {
                name: Some(name("web")),
                ticket,
            })
        );
        assert!(
            m.status
                .as_ref()
                .is_some_and(|s| s.text == "tools is already listed")
        );
    }

    /// `api` (main exited, agent `fix` live, agent `idle` with no session) and `web` (main only).
    fn model(pins: &[&str]) -> Model {
        let sessions = vec![
            SessionInfo {
                name: name("fix"),
                status: SessionStatus::Live {
                    cwd: Some("/w/api/fix".into()),
                },
                identity: Identity::Unidentified,
            },
            SessionInfo {
                name: name("api"),
                status: SessionStatus::Exited { cwd: None },
                identity: Identity::Unidentified,
            },
        ];
        let mut m = crate::fixtures::model("/w/api/fix/src");
        m.view = crate::model::View::Focus;
        m.visibility = Visibility::All;
        update(
            &mut m,
            Msg::Snapshot(Ok((snapshot(sessions, pins), Vec::new()))),
        );
        m.changes_view = ChangesView::Flat;
        m
    }

    #[test]
    fn a_worktree_over_the_hosts_limit_says_why_it_cant_start_and_can_still_be_removed() {
        let long = "an-over-the-limit-worktree";
        let obs = Observation {
            sessions: agent_core::tenancy::SessionListing::default(),
            repos: vec![(
                RepoRoot::new("/src/api".into()).expect("absolute"),
                RepoWorktrees {
                    main: wt("/src/api"),
                    linked: vec![wt(&format!("/w/api/{long}"))],
                },
            )],
            ..Observation::default()
        };
        let snapshot = assemble(
            &obs,
            &Layout::new("/w".into()).expect("absolute"),
            &[],
            agent_core::testing::NAME_LIMIT,
        )
        .0;
        let mut m = crate::fixtures::model("/elsewhere");
        m.visibility = Visibility::All;
        update(&mut m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
        m.set_cursor(Cursor::Entry(name(long)));

        let effects = update(&mut m, key(KeyCode::Enter));
        assert!(
            effects
                .iter()
                .all(|e| !matches!(e, Effect::Job(Job::Start { .. }))),
            "nothing starts"
        );
        let status = m.status.as_ref().expect("a status says why");
        assert_eq!(status.kind, crate::model::StatusKind::Error);
        assert!(
            status.text.contains("session host's limit"),
            "{}",
            status.text
        );

        crate::fixtures::connect(&mut m, "api", Mode::Nav);
        update(&mut m, key(KeyCode::Char(' ')));
        for c in long.chars() {
            update(&mut m, key(KeyCode::Char(c)));
        }
        assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
        assert_eq!(selected(&m).as_deref(), Some(long));
        assert!(matches!(m.pane, Pane::Empty), "no other agent is shown");

        let hints = crate::keymap::footer(
            &crate::keymap::Situation::of(&m),
            &crate::keymap::Spelling::default(),
        );
        assert!(hints.iter().all(|h| h.keys != "⏎"), "no ⏎ hint");
        assert!(hints.iter().any(|h| h.keys == "D"), "D still offered");
    }

    fn key(code: KeyCode) -> Msg {
        key_with(code, KeyModifiers::NONE)
    }

    fn key_with(code: KeyCode, modifiers: KeyModifiers) -> Msg {
        Msg::Key(KeyEvent::new(code, modifiers))
    }

    fn selected(m: &Model) -> Option<String> {
        m.cursor()
            .and_then(Cursor::entry_name)
            .map(ToString::to_string)
    }

    #[test]
    fn starts_on_the_agent_containing_the_cwd() {
        assert_eq!(selected(&model(&[])).as_deref(), Some("fix"));
    }

    #[test]
    fn focus_moves_within_the_repo_and_wraps() {
        let mut m = model(&[]);
        let order: Vec<_> = (0..3)
            .map(|_| {
                update(&mut m, key(KeyCode::Char('j')));
                selected(&m).expect("succeeds")
            })
            .collect();
        assert_eq!(order, ["idle", "api", "fix"]);
    }

    #[test]
    fn overview_expands_only_the_selected_repo_and_collapses_single_entry_repos() {
        let mut m = model(&[]);
        update(&mut m, key(KeyCode::Char('[')));
        let rows = m.rows();
        assert_eq!(rows.len(), 5, "{rows:?}");
        assert!(
            matches!(rows.last(), Some(Row::Entry { name, place: crate::model::Placement::Solo }) if name.as_str() == "web")
        );
    }

    #[test]
    fn enter_on_a_repo_row_focuses_it() {
        let mut m = model(&[]);
        update(&mut m, key(KeyCode::Char('[')));
        update(&mut m, key(KeyCode::Char('g')));
        assert!(matches!(m.cursor(), Some(Cursor::Repo(_))));
        update(&mut m, key(KeyCode::Enter));
        assert_eq!(m.view, View::Focus);
        assert_eq!(selected(&m).as_deref(), Some("api"));
    }

    #[test]
    fn cursor_falls_back_within_its_repo_when_its_entry_goes() {
        let mut m = model(&[]);
        let obs = Observation {
            repos: vec![(
                RepoRoot::new("/src/api".into()).expect("absolute"),
                RepoWorktrees {
                    main: wt("/src/api"),
                    linked: Vec::new(),
                },
            )],
            ..Observation::default()
        };
        let snap = assemble(
            &obs,
            &Layout::new("/w".into()).expect("absolute"),
            &[],
            agent_core::testing::NAME_LIMIT,
        )
        .0;
        update(&mut m, Msg::Snapshot(Ok((snap, Vec::new()))));
        assert_eq!(selected(&m).as_deref(), Some("api"));
    }

    #[test]
    fn pins_come_early_in_the_switcher() {
        let mut m = model(&["idle"]);
        m.touch_mru(&name("fix"));
        m.touch_mru(&name("api"));
        let order: Vec<_> = m
            .switcher_items()
            .iter()
            .map(|(_, e)| e.name().to_string())
            .collect();
        assert_eq!(order, ["api", "idle", "fix", "web"]);
    }

    fn with_activity(m: &mut Model) {
        let mut all = m.activities.take().unwrap_or_default();
        for agent in ["fix", "api"] {
            all.insert(
                name(agent),
                reported(
                    agent_core::activity::State::Working { tools: Vec::new() },
                    5,
                ),
            );
        }
        m.activities = Some(all);
    }

    fn with_changes(m: &mut Model, files: usize) {
        let changed: Vec<agent_core::ports::Change> = (0..files)
            .map(|i| {
                agent_core::ports::Change::untracked(
                    format!("src/f{i}.rs"),
                    agent_core::ports::Added::Unread,
                )
            })
            .collect();
        m.set_test_facts(
            &name("fix"),
            Ok(agent_core::ports::WorktreeFacts {
                pending: changed.clone(),
                changed,
                ..crate::fixtures::unchanged()
            }),
        );
        m.settle();
    }

    fn with_paths(m: &mut Model, paths: &[&str]) {
        let changed: Vec<agent_core::ports::Change> = paths
            .iter()
            .map(|p| {
                agent_core::ports::Change::tracked(
                    *p,
                    agent_core::ports::Lines::Counted {
                        added: 2,
                        removed: 1,
                    },
                    agent_core::ports::TrackedState::Committed,
                )
            })
            .collect();
        m.set_test_facts(
            &name("fix"),
            Ok(agent_core::ports::WorktreeFacts {
                pending: changed.clone(),
                changed,
                ..crate::fixtures::unchanged()
            }),
        );
        m.settle();
    }

    fn tree_labels(m: &Model) -> Vec<String> {
        m.change_list().iter().map(|r| r.label.clone()).collect()
    }

    const PATHS: [&str; 5] = [
        "a/b/one.rs",
        "a/b/two.rs",
        "a/c/three.rs",
        "top.rs",
        "z/deep/er/four.rs",
    ];

    #[test]
    fn the_tree_is_the_default_and_a_backtick_switches_to_the_flat_list_and_back() {
        assert_eq!(crate::fixtures::model("/").changes_view, ChangesView::Tree);
        let mut m = model(&[]);
        m.changes_view = ChangesView::Tree;
        with_paths(&mut m, &PATHS);
        m.enter_changes();
        assert_eq!(tree_labels(&m)[0], "a");
        m.enter_changes_at(8);
        assert_eq!(tree_labels(&m)[8], "top.rs");
        update(&mut m, key(KeyCode::Char('`')));
        assert_eq!(m.changes_view, ChangesView::Flat);
        assert_eq!(
            crate::fixtures::on_changes_row(&m),
            Some(3),
            "the cursor stays on top.rs"
        );
        update(&mut m, key(KeyCode::Char('`')));
        assert_eq!(m.changes_view, ChangesView::Tree);
        assert_eq!(crate::fixtures::on_changes_row(&m), Some(8));
    }

    fn with_scopes(m: &mut Model) {
        use agent_core::ports::{Change, Edit, Lines, TrackedState};
        let change = |path: &str, added, state| {
            Change::tracked(path, Lines::Counted { added, removed: 0 }, state)
        };
        let edited = TrackedState::Unstaged(Edit::Modified);
        m.set_test_facts(
            &name("fix"),
            Ok(agent_core::ports::WorktreeFacts {
                ahead: 3,
                compared: agent_core::ports::Compared::Branch {
                    branch: "fix".parse().expect("parses"),
                    base: crate::fixtures::origin_main(),
                },
                changed: vec![
                    change("a/old.rs", 40, TrackedState::Committed),
                    change("a/hot.rs", 9, edited),
                ],
                pending: vec![change("a/hot.rs", 2, edited)],
                ..crate::fixtures::unchanged()
            }),
        );
    }

    #[test]
    fn changes_start_on_files_tab_and_brackets_cycle_all_three_tabs() {
        let mut m = model(&[]);
        m.changes_view = ChangesView::Flat;
        with_scopes(&mut m);
        assert_eq!(m.place().tab(), ChangesTab::Files);
        assert_eq!(tree_labels(&m), ["a/hot.rs"], "only uncommitted files");
        assert_eq!(m.changes().len(), 1);
        m.enter_changes();
        update(&mut m, key(KeyCode::Char(']')));
        assert_eq!(m.place().tab(), ChangesTab::Branches);
        update(&mut m, key(KeyCode::Char(']')));
        assert_eq!(m.place().tab(), ChangesTab::Commits);
        update(&mut m, key(KeyCode::Char(']')));
        assert_eq!(m.place().tab(), ChangesTab::Files);
        update(&mut m, key(KeyCode::Char('[')));
        assert_eq!(m.place().tab(), ChangesTab::Commits);
        update(&mut m, key(KeyCode::Char('[')));
        assert_eq!(m.place().tab(), ChangesTab::Branches);
        update(&mut m, key(KeyCode::Char('1')));
        update(&mut m, key(KeyCode::Char('3')));
        assert_eq!(
            m.place().tab(),
            ChangesTab::Branches,
            "refocusing keeps the tab"
        );
    }

    #[test]
    fn the_bracket_hint_names_the_next_changes_tab() {
        let mut m = model(&[]);
        with_scopes(&mut m);
        m.set_cursor(crate::model::Cursor::Entry(name("fix")));
        let hint = |m: &Model| crate::keymap::Situation::of(m).next_changes_tab;
        assert_eq!(hint(&m), "tab: branches");
        m.cycle_changes_tab(Direction::Forward);
        assert_eq!(hint(&m), "tab: commits");
        m.cycle_changes_tab(Direction::Forward);
        assert_eq!(hint(&m), "tab: files");
    }

    #[test]
    fn switching_back_to_files_tab_resets_cursor_to_first_row() {
        let mut m = model(&[]);
        m.changes_view = ChangesView::Flat;
        with_scopes(&mut m);
        m.enter_changes();
        update(&mut m, key(KeyCode::Char(']')));
        update(&mut m, key(KeyCode::Char('[')));
        assert_eq!(m.place().tab(), ChangesTab::Files);
        assert_eq!(crate::fixtures::on_changes_row(&m), Some(0));
    }

    #[test]
    fn the_diff_under_the_cursor_is_read_against_the_tab_it_is_in() {
        use agent_core::ports::DiffBase;
        let mut m = model(&[]);
        m.changes_view = ChangesView::Flat;
        with_scopes(&mut m);
        crate::fixtures::read_refs(&mut m);
        let base = |m: &Model| match m.hovered_document() {
            Some((
                Key::Diff(DiffKey {
                    of: crate::document::DiffOf::Checkout { base, .. },
                    ..
                }),
                _,
            )) => base,
            other => panic!("a diff, got {other:?}"),
        };
        m.enter_changes();
        assert_eq!(base(&m), DiffBase::Head);
        update(&mut m, key(KeyCode::Char(']')));
        update(&mut m, key(KeyCode::Enter));
        assert_eq!(base(&m), DiffBase::Fork(crate::fixtures::origin_main()));
    }

    #[test]
    fn enter_on_a_folder_folds_it_and_the_cursor_stays_on_it() {
        let mut m = model(&[]);
        m.changes_view = ChangesView::Tree;
        with_paths(&mut m, &PATHS);
        m.enter_changes_at(1);
        assert_eq!(
            tree_labels(&m),
            [
                "a",
                "b",
                "one.rs",
                "two.rs",
                "c",
                "three.rs",
                "z/deep/er",
                "four.rs",
                "top.rs"
            ]
        );
        update(&mut m, key(KeyCode::Enter));
        assert_eq!(
            crate::fixtures::on_changes_row(&m),
            Some(1),
            "Enter folds instead of opening [0]"
        );
        assert_eq!(
            tree_labels(&m),
            ["a", "b", "c", "three.rs", "z/deep/er", "four.rs", "top.rs"]
        );
        update(&mut m, key(KeyCode::Enter));
        assert_eq!(tree_labels(&m).len(), 9);
        m.enter_changes_at(2);
        update(&mut m, key(KeyCode::Enter));
        assert!(
            matches!(m.panel, Panel::Main(..)),
            "a file still opens its diff"
        );
    }

    #[test]
    fn dash_folds_everything_equals_opens_everything_and_the_state_is_per_agent() {
        let mut m = model(&[]);
        m.changes_view = ChangesView::Tree;
        with_paths(&mut m, &PATHS);
        m.enter_changes_at(2);
        update(&mut m, key(KeyCode::Char('-')));
        assert_eq!(tree_labels(&m), ["a", "z/deep/er", "top.rs"]);
        assert_eq!(
            crate::fixtures::on_changes_row(&m),
            Some(0),
            "the cursor goes to the folder holding its row"
        );
        with_paths(&mut m, &["a/b/one.rs", "new/file.rs", "top.rs"]);
        assert_eq!(
            tree_labels(&m),
            ["a/b", "new", "file.rs", "top.rs"],
            "a closed folder stays closed while the files change and a new one starts open"
        );
        update(&mut m, key(KeyCode::Char('=')));
        assert_eq!(tree_labels(&m).len(), 5);
        let other = name("api");
        assert!(
            m.tracked(&other)
                .is_none_or(|t| t.collapsed(&TreeSource::Uncommitted).is_empty())
        );
    }

    fn closed(m: &Model) -> Vec<String> {
        m.tracked(&name("fix"))
            .into_iter()
            .flat_map(|t| t.collapsed(&TreeSource::Uncommitted))
            .map(|p| p.to_string_lossy().into_owned())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    #[test]
    fn a_closed_chain_stays_closed_when_it_splits_and_when_it_merges_back() {
        let mut m = model(&[]);
        m.changes_view = ChangesView::Tree;
        with_paths(&mut m, &["a/b/c/x.rs", "top.rs"]);
        m.enter_changes();
        update(&mut m, key(KeyCode::Enter));
        assert_eq!(tree_labels(&m), ["a/b/c", "top.rs"]);
        assert_eq!(closed(&m), ["a/b/c"]);

        with_paths(&mut m, &["a/b/c/x.rs", "a/y.rs", "top.rs"]);
        assert_eq!(tree_labels(&m), ["a", "b/c", "y.rs", "top.rs"]);
        let rows = m.change_list();
        assert_eq!(rows[0].node, crate::tree::Node::Folder { open: true });
        assert_eq!(rows[1].node, crate::tree::Node::Folder { open: false });

        with_paths(&mut m, &["a/b/c/x.rs", "top.rs"]);
        assert_eq!(tree_labels(&m), ["a/b/c", "top.rs"], "merged and closed");
    }

    #[test]
    fn closing_an_outer_folder_keeps_a_chain_it_merges_into_closed_and_enter_opens_all_of_it() {
        let mut m = model(&[]);
        m.changes_view = ChangesView::Tree;
        with_paths(&mut m, &["a/b/c/x.rs", "a/y.rs"]);
        m.enter_changes();
        update(&mut m, key(KeyCode::Enter));
        assert_eq!(closed(&m), ["a"]);
        with_paths(&mut m, &["a/b/c/x.rs"]);
        assert_eq!(tree_labels(&m), ["a/b/c"]);
        assert_eq!(
            m.change_list()[0].node,
            crate::tree::Node::Folder { open: false },
            "the outer folder was closed"
        );
        m.enter_changes();
        update(&mut m, key(KeyCode::Enter));
        assert!(closed(&m).is_empty(), "{:?}", closed(&m));
        assert_eq!(tree_labels(&m), ["a/b/c", "x.rs"]);
    }

    #[test]
    fn dash_closes_the_intermediate_folders_of_a_chain_too() {
        let mut m = model(&[]);
        m.changes_view = ChangesView::Tree;
        with_paths(&mut m, &["a/b/c/x.rs", "top.rs"]);
        m.enter_changes();
        update(&mut m, key(KeyCode::Char('-')));
        assert_eq!(closed(&m), ["a", "a/b", "a/b/c"]);
        with_paths(&mut m, &["a/b/c/x.rs", "a/b/y.rs", "top.rs"]);
        assert_eq!(
            tree_labels(&m),
            ["a/b", "top.rs"],
            "still closed after a split"
        );
    }

    #[test]
    fn closed_folders_that_no_longer_exist_are_forgotten() {
        let mut m = model(&[]);
        m.changes_view = ChangesView::Tree;
        with_paths(&mut m, &["a/b/x.rs", "d/y.rs"]);
        update(&mut m, key(KeyCode::Char('3')));
        update(&mut m, key(KeyCode::Char('-')));
        assert_eq!(closed(&m), ["a", "a/b", "d"]);
        with_paths(&mut m, &["d/y.rs"]);
        assert_eq!(closed(&m), ["d"]);
    }

    #[test]
    fn the_changes_cursor_stays_on_its_file_when_rows_appear_above_it() {
        let mut m = model(&[]);
        m.changes_view = ChangesView::Tree;
        with_paths(&mut m, &["b.rs", "c.rs"]);
        update(&mut m, key(KeyCode::Char('3')));
        update(&mut m, key(KeyCode::Char('j')));
        let on = |m: &Model| m.file_under_cursor().map(|(_, f)| f);
        assert_eq!(on(&m), Some("c.rs".into()));
        let refreshed = |m: &mut Model, paths: &[&str]| {
            let changed: Vec<agent_core::ports::Change> = paths
                .iter()
                .map(|p| agent_core::ports::Change::untracked(*p, agent_core::ports::Added::Unread))
                .collect();
            update(
                m,
                Msg::Inspected {
                    name: name("fix"),
                    stacking: Stacking::default(),
                    read: Ok(Inspected::of(agent_core::ports::WorktreeFacts {
                        pending: changed.clone(),
                        changed,
                        ..crate::fixtures::unchanged()
                    })),
                    created: Ok(Vec::new()),
                },
            );
        };
        m.track(&name("fix")).inspection = Some(Inspection {
            events: None,
            unreported: crate::model::Unreported::default(),
            at: m.clock.mono(),
            stacking: crate::model::Stacking::default(),
        });
        refreshed(&mut m, &["a.rs", "aa/z.rs", "b.rs", "c.rs"]);
        assert_eq!(on(&m), Some("c.rs".into()), "rows above came and went");
        refreshed(&mut m, &["a.rs", "b.rs"]);
        assert_eq!(
            on(&m),
            Some("b.rs".into()),
            "the file is gone, so the nearest row"
        );
    }

    #[test]
    fn the_changes_cursor_on_a_folder_follows_it_when_its_chain_changes() {
        let mut m = model(&[]);
        m.changes_view = ChangesView::Tree;
        with_paths(&mut m, &["a/b/x.rs", "top.rs"]);
        m.enter_changes();
        m.settle();
        with_paths(&mut m, &["a/b/x.rs", "a/y.rs", "top.rs"]);
        assert_eq!(
            m.folder_under_cursor().map(|r| r.label),
            Some("b".into()),
            "the chain split and the cursor stays on the same folder, a/b"
        );
    }

    #[test]
    fn the_tree_is_built_once_per_epoch_view_and_fold_state() {
        let mut m = model(&[]);
        m.changes_view = ChangesView::Tree;
        with_paths(&mut m, &PATHS);
        let first = m.change_list();
        assert!(std::sync::Arc::ptr_eq(&first, &m.change_list()));
        m.enter_changes();
        m.toggle_folder();
        m.settle();
        let folded = m.change_list();
        assert!(
            !std::sync::Arc::ptr_eq(&first, &folded),
            "fold state changed"
        );
        assert!(std::sync::Arc::ptr_eq(&folded, &m.change_list()));
        m.toggle_changes_view();
        m.settle();
        assert!(!std::sync::Arc::ptr_eq(&folded, &m.change_list()), "view");
        m.toggle_changes_view();
        m.settle();
        let before = m.change_list();
        with_paths(&mut m, &PATHS);
        assert!(!std::sync::Arc::ptr_eq(&before, &m.change_list()), "facts");
    }

    #[test]
    fn changing_the_folds_or_facts_builds_the_tree_once_before_anything_reads_it() {
        let mut m = model(&[]);
        m.changes_view = ChangesView::Tree;
        with_paths(&mut m, &PATHS);
        m.enter_changes();
        let first = m.change_list();
        m.toggle_folder();
        let folded = m.change_list();
        assert!(!std::sync::Arc::ptr_eq(&first, &folded));
        assert!(std::sync::Arc::ptr_eq(&folded, &m.change_list()));
        m.fold_all(false);
        m.settle();
        let opened = m.change_list();
        assert!(std::sync::Arc::ptr_eq(&opened, &m.change_list()));
        with_paths(&mut m, &PATHS);
        m.settle();
        let reread = m.change_list();
        assert!(std::sync::Arc::ptr_eq(&reread, &m.change_list()));
    }

    #[test]
    fn resizing_gives_the_terminal_pane_its_new_room_before_the_next_draw() {
        let mut m = model(&[]);
        let size = ratatui::layout::Rect::new(0, 0, 150, 40);
        resized(&mut m, size);
        assert_eq!(
            m.areas.terminal,
            crate::view::geometry(size, m.screen).terminal
        );
    }

    #[test]
    fn dash_in_the_flat_list_says_there_are_no_folders() {
        let mut m = model(&[]);
        with_paths(&mut m, &PATHS);
        m.enter_changes();
        update(&mut m, key(KeyCode::Char('-')));
        assert!(
            m.status
                .as_ref()
                .is_some_and(|s| s.text.contains("no folders"))
        );
    }

    #[test]
    fn a_folder_row_is_not_a_file_for_e_and_reads_as_a_folder_in_main() {
        let mut m = model(&[]);
        m.changes_view = ChangesView::Tree;
        with_paths(&mut m, &PATHS);
        m.enter_changes();
        assert!(m.file_under_cursor().is_none());
        assert!(
            matches!(m.hover(), Some(crate::document::Hover::Folder(k)) if k.path == std::path::Path::new("a"))
        );
        let effects = update(&mut m, key(KeyCode::Char('e')));
        assert!(
            matches!(effects.as_slice(), [Effect::Edit(Open::Checkout(dir))] if dir.ends_with("a")),
            "the runner reports a folder missing from disk"
        );
        m.enter_changes_at(2);
        assert!(m.file_under_cursor().is_some());
    }

    #[test]
    fn number_keys_focus_panels_and_esc_returns_to_the_list() {
        let mut m = model(&[]);
        with_changes(&mut m, 3);
        with_activity(&mut m);
        update(&mut m, key(KeyCode::Char('2')));
        assert_eq!(m.panel, Panel::activity());
        update(&mut m, key(KeyCode::Char('3')));
        assert_eq!(crate::fixtures::on_changes_row(&m), Some(0));
        assert!(update(&mut m, key(KeyCode::Esc)).is_empty());
        assert_eq!(
            m.panel,
            Panel::Agents,
            "Esc leaves [3] before it leaves NAV"
        );
        update(&mut m, key(KeyCode::Char('2')));
        update(&mut m, key(KeyCode::Char('1')));
        assert_eq!(m.panel, Panel::Agents);
        with_changes(&mut m, 0);
        update(&mut m, key(KeyCode::Char('3')));
        assert_eq!(
            crate::fixtures::on_changes_row(&m),
            Some(0),
            "[3] takes focus even with nothing to list"
        );
        update(&mut m, key(KeyCode::Char('j')));
        update(&mut m, key(KeyCode::Char('k')));
        assert_eq!(crate::fixtures::on_changes_row(&m), Some(0));
    }

    #[test]
    fn j_and_k_move_within_the_focused_panel() {
        let mut m = model(&[]);
        with_changes(&mut m, 3);
        with_activity(&mut m);
        update(&mut m, key(KeyCode::Char('3')));
        for _ in 0..5 {
            update(&mut m, key(KeyCode::Char('j')));
        }
        assert_eq!(
            crate::fixtures::on_changes_row(&m),
            Some(2),
            "the cursor stops at the last file"
        );
        assert_eq!(selected(&m).as_deref(), Some("fix"), "the selection stays");
        update(&mut m, key(KeyCode::Char('g')));
        assert_eq!(crate::fixtures::on_changes_row(&m), Some(0));
        update(&mut m, key(KeyCode::Char('G')));
        update(&mut m, key(KeyCode::Char('k')));
        assert_eq!(crate::fixtures::on_changes_row(&m), Some(1));
        let effects = update(&mut m, key(KeyCode::Char('e')));
        assert!(
            matches!(effects.as_slice(), [Effect::Edit(Open::File { root, file })] if root.ends_with("w/api/fix") && file == std::path::Path::new("src/f1.rs")),
            "e opens the file under the cursor"
        );
        update(&mut m, key(KeyCode::Char('2')));
        update(&mut m, key(KeyCode::Char('j')));
        update(&mut m, key(KeyCode::Char('j')));
        assert_eq!(m.panel, Panel::activity());
        assert_eq!(m.row_at(), 0, "[2] has only its activity row");
        update(&mut m, key(KeyCode::Char('1')));
        update(&mut m, key(KeyCode::Char('j')));
        assert_eq!(
            selected(&m).as_deref(),
            Some("idle"),
            "[1] moves the selection"
        );
    }

    #[test]
    fn panels_fall_back_to_the_list() {
        let mut m = model(&[]);
        with_changes(&mut m, 3);
        with_activity(&mut m);
        update(&mut m, key(KeyCode::Char('3')));
        update(&mut m, key(KeyCode::Char('}')));
        assert_eq!(m.panel, Panel::Agents, "a new selection starts in [1]");
        update(&mut m, key(KeyCode::Char('{')));
        update(&mut m, key(KeyCode::Char('2')));
        m.revalidate();
        assert_eq!(m.panel, Panel::activity(), "the same agent keeps [2]");
        update(&mut m, key(KeyCode::Esc));
        update(&mut m, key(KeyCode::Char('[')));
        update(&mut m, key(KeyCode::Char('g')));
        assert!(matches!(m.cursor(), Some(Cursor::Repo(_))));
        update(&mut m, key(KeyCode::Char('2')));
        assert_eq!(m.panel, Panel::Agents, "a repo row has no [2]");
    }

    #[test]
    fn tab_cycles_the_panels_and_wraps() {
        let mut m = model(&[]);
        with_changes(&mut m, 3);
        with_activity(&mut m);
        update(&mut m, key(KeyCode::Tab));
        assert_eq!(m.panel, Panel::activity());
        update(&mut m, key(KeyCode::Tab));
        assert_eq!(crate::fixtures::on_changes_row(&m), Some(0));
        update(&mut m, key(KeyCode::Tab));
        assert_eq!(m.panel, Panel::Agents);
        update(&mut m, key(KeyCode::BackTab));
        assert_eq!(crate::fixtures::on_changes_row(&m), Some(0));
        update(&mut m, key(KeyCode::BackTab));
        assert_eq!(m.panel, Panel::activity());
    }

    #[test]
    fn h_and_l_move_between_the_left_panels_like_shift_tab_and_tab() {
        let mut m = model(&[]);
        with_changes(&mut m, 3);
        with_activity(&mut m);
        update(&mut m, key(KeyCode::Char('l')));
        assert_eq!(m.panel, Panel::activity());
        update(&mut m, key(KeyCode::Char('l')));
        assert_eq!(crate::fixtures::on_changes_row(&m), Some(0));
        update(&mut m, key(KeyCode::Char('l')));
        assert_eq!(m.panel, Panel::Agents);
        update(&mut m, key(KeyCode::Char('h')));
        assert_eq!(crate::fixtures::on_changes_row(&m), Some(0));
        update(&mut m, key(KeyCode::Char('h')));
        assert_eq!(m.panel, Panel::activity());
        m.panel = Panel::Main(
            crate::model::Origin::Activity {
                offset: 0,
                row: crate::model::ActivityRow::Main,
            },
            None,
        );
        update(&mut m, key(KeyCode::Char('l')));
        assert_eq!(crate::fixtures::on_changes_row(&m), Some(0));
    }

    #[test]
    fn l_no_longer_attaches_and_t_says_send_moved() {
        let mut m = model(&[]);
        let effects = update(&mut m, key(KeyCode::Char('l')));
        assert!(effects.is_empty());
        update(&mut m, key(KeyCode::Char('t')));
        assert_eq!(
            m.status.as_ref().map(|s| s.text.as_str()),
            Some("send is s now")
        );
    }

    #[test]
    fn tab_skips_panels_that_have_nothing_to_focus() {
        let mut m = model(&[]);
        with_changes(&mut m, 3);
        update(&mut m, key(KeyCode::Tab));
        assert_eq!(
            crate::fixtures::on_changes_row(&m),
            Some(0),
            "no activity recorded"
        );
        update(&mut m, key(KeyCode::Tab));
        assert_eq!(m.panel, Panel::Agents);
        with_changes(&mut m, 0);
        with_activity(&mut m);
        update(&mut m, key(KeyCode::BackTab));
        assert_eq!(m.panel, Panel::activity(), "no files");
        m.work_room = WorkRoom::TooShort;
        with_changes(&mut m, 3);
        update(&mut m, key(KeyCode::Tab));
        assert_eq!(m.panel, Panel::Agents, "no room for [3]");
    }

    #[test]
    fn tab_from_a_document_goes_to_the_panel_after_its_origin() {
        let mut m = model(&[]);
        with_changes(&mut m, 3);
        with_activity(&mut m);
        m.panel = Panel::Main(
            crate::model::Origin::Activity {
                offset: 0,
                row: crate::model::ActivityRow::Main,
            },
            None,
        );
        update(&mut m, key(KeyCode::Tab));
        assert_eq!(crate::fixtures::on_changes_row(&m), Some(0));
        m.panel = Panel::Main(crate::model::Origin::Changes, None);
        update(&mut m, key(KeyCode::Tab));
        assert_eq!(m.panel, Panel::Agents);
    }

    #[test]
    fn a_tab_switch_reschedules_the_preview_so_the_pane_never_sticks() {
        let mut m = model(&["fix"]);
        m.pane = Pane::Empty;
        m.preview_at = None;
        update(&mut m, key(KeyCode::Char(']')));
        assert!(
            m.preview_at.is_some(),
            "the selection may have changed under the tab"
        );
    }

    #[test]
    fn brackets_cycle_the_tabs_of_the_list_only() {
        let mut m = model(&["fix"]);
        with_changes(&mut m, 3);
        with_activity(&mut m);
        update(&mut m, key(KeyCode::Char('[')));
        assert_eq!(m.view, View::Overview);
        update(&mut m, key(KeyCode::Char(']')));
        assert_eq!(m.view, View::Focus);
        update(&mut m, key(KeyCode::Char('2')));
        update(&mut m, key(KeyCode::Char(']')));
        assert_eq!(m.view, View::Focus, "[2] switches its own tabs, not [1]'s");
        assert_eq!(m.activity_tab, crate::model::ActivityTab::Commands);
        assert_eq!(m.panel, Panel::activity());
    }

    #[test]
    fn e_with_no_file_under_the_cursor_falls_through() {
        let mut m = model(&[]);
        with_changes(&mut m, 3);
        update(&mut m, key(KeyCode::Char('3')));
        update(&mut m, key(KeyCode::Char('G')));
        with_changes(&mut m, 1);
        let effects = update(&mut m, key(KeyCode::Char('e')));
        assert!(
            matches!(effects.as_slice(), [Effect::Edit(Open::File { file, .. })] if file == std::path::Path::new("src/f0.rs")),
            "the cursor is clamped to the files left"
        );
        with_changes(&mut m, 0);
        let effects = update(&mut m, key(KeyCode::Enter));
        assert!(
            !effects.iter().any(|e| matches!(e, Effect::Edit(_))),
            "with nothing under the cursor, ⏎ enters as in [1]"
        );
    }

    fn scrollback_read(effects: &[Effect]) -> (SessionName, PathBuf, Ticket) {
        let [Effect::Job(Job::ReadScrollback { name, root, ticket })] = effects else {
            panic!("one scrollback read, got {} effects", effects.len())
        };
        (name.clone(), root.clone(), *ticket)
    }

    #[test]
    fn capital_e_asks_a_worker_to_read_the_selected_agents_scrollback_and_opens_nothing_yet() {
        let mut m = model(&[]);
        let (name, root, _) = scrollback_read(&update(&mut m, key(KeyCode::Char('E'))));
        assert_eq!(name.as_str(), "fix");
        assert!(root.ends_with("w/api/fix"));
    }

    #[test]
    fn capital_e_works_from_the_activity_panel_too() {
        let mut m = model(&[]);
        update(&mut m, key(KeyCode::Char('2')));
        let effects = update(&mut m, key(KeyCode::Char('E')));
        assert_eq!(scrollback_read(&effects).0.as_str(), "fix");
    }

    #[test]
    fn the_scrollback_opens_as_text_at_its_last_line_when_the_read_returns() {
        let mut m = model(&[]);
        let (name, root, ticket) = scrollback_read(&update(&mut m, key(KeyCode::Char('E'))));
        let effects = update(
            &mut m,
            Msg::ScrollbackRead(ScrollbackRead {
                ticket,
                name,
                root,
                result: Ok("one\ntwo  \nthree\n\n".into()),
            }),
        );
        let [
            Effect::Edit(Open::Transcript {
                text,
                line,
                name,
                kind,
                ..
            }),
        ] = effects.as_slice()
        else {
            panic!("one document to open")
        };
        assert_eq!(text, "one\ntwo  \nthree\n");
        assert_eq!(line.get(), 3);
        assert_eq!(name, "fix-scrollback");
        assert_eq!(*kind, Document::Text);
    }

    #[test]
    fn a_scrollback_read_that_a_newer_one_replaced_opens_nothing() {
        let mut m = model(&[]);
        let (name, root, stale) = scrollback_read(&update(&mut m, key(KeyCode::Char('E'))));
        update(&mut m, key(KeyCode::Char('E')));
        let effects = update(
            &mut m,
            Msg::ScrollbackRead(ScrollbackRead {
                ticket: stale,
                name,
                root,
                result: Ok("late".into()),
            }),
        );
        assert!(effects.is_empty());
    }

    #[test]
    fn a_failed_scrollback_read_says_why_and_opens_nothing() {
        let mut m = model(&[]);
        let (name, root, ticket) = scrollback_read(&update(&mut m, key(KeyCode::Char('E'))));
        let effects = update(
            &mut m,
            Msg::ScrollbackRead(ScrollbackRead {
                ticket,
                name,
                root,
                result: Err(Cause::of(&std::io::Error::other("no host"))),
            }),
        );
        assert!(effects.is_empty());
        let said = m.status.as_ref().expect("a status");
        assert!(said.text.contains("couldn't read the scrollback of fix"));
        assert!(said.text.contains("no host"));
    }

    #[test]
    fn capital_e_with_nothing_selected_says_to_select_an_agent() {
        let mut m = model(&[]);
        m.load = crate::model::Load::Pending;
        let effects = update(&mut m, key(KeyCode::Char('E')));
        assert!(effects.is_empty());
        assert_eq!(
            m.status.as_ref().map(|s| s.text.as_str()),
            Some("select an agent to read its scrollback")
        );
    }

    #[test]
    fn e_opens_the_selected_checkout_from_the_list() {
        let mut m = model(&[]);
        let effects = update(&mut m, key(KeyCode::Char('e')));
        assert!(
            matches!(effects.as_slice(), [Effect::Edit(Open::Checkout(path))] if path.ends_with("w/api/fix"))
        );
        assert!(
            update(&mut m, key(KeyCode::Char('o'))).is_empty(),
            "o is free"
        );
    }

    #[test]
    fn idle_and_exited_checkouts_start_through_agent() {
        let mut m = model(&[]);
        assert!(update(&mut m, key(KeyCode::Char('j'))).is_empty());
        let effects = update(&mut m, key(KeyCode::Enter));
        assert!(matches!(
            effects.as_slice(),
            [Effect::Job(Job::Start { .. })]
        ));
        update(&mut m, key(KeyCode::Char('j')));
        let effects = update(&mut m, key(KeyCode::Enter));
        assert!(
            matches!(effects.as_slice(), [Effect::Job(Job::Start { at, .. })] if at.name().as_str() == "api"),
            "an exited main checkout restarts through agent, not the recorded command"
        );
    }

    #[test]
    fn a_failed_start_only_clears_its_own_pending_pane() {
        let mut m = model(&[]);
        update(&mut m, key(KeyCode::Char('j')));
        let effects = update(&mut m, key(KeyCode::Enter));
        let [Effect::Job(Job::Start { ticket: stale, .. })] = effects.as_slice() else {
            panic!()
        };
        let stale = *stale;
        update(&mut m, key(KeyCode::Char('j')));
        update(&mut m, key(KeyCode::Enter));
        update(
            &mut m,
            Msg::Launched {
                ticket: stale,
                result: Err(Cause::message("boom".into())),
            },
        );
        assert!(matches!(&m.pane, Pane::Connecting { name, .. } if name.as_str() == "api"));
    }

    #[test]
    fn kill_needs_confirmation() {
        let mut m = model(&[]);
        assert!(update(&mut m, key(KeyCode::Char('d'))).is_empty());
        assert!(matches!(m.overlay, Overlay::Confirm(Confirm::Kill(_))));
        assert!(update(&mut m, key(KeyCode::Char('x'))).is_empty());
        let effects = update(&mut m, key(KeyCode::Char('y')));
        assert!(
            matches!(effects.as_slice(), [Effect::Job(Job::Kill(r))] if r.name().as_str() == "fix")
        );
    }

    #[test]
    fn the_session_the_tui_runs_in_cant_be_killed_or_activated() {
        let mut m = model(&[]);
        m.own_session = Some(name("fix"));
        assert!(update(&mut m, key(KeyCode::Char('d'))).is_empty());
        assert!(matches!(m.overlay, Overlay::None));
        assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
    }

    fn type_text(m: &mut Model, text: &str) {
        for c in text.chars() {
            update(m, key(KeyCode::Char(c)));
        }
    }

    fn form(m: &Model) -> &NewAgent {
        match &m.overlay {
            Overlay::New(form) => form,
            _ => panic!("the form isn't open"),
        }
    }

    fn derived(m: &Model) -> crate::model::Derived {
        m.derive(form(m))
    }

    fn open_form(m: &mut Model) {
        update(m, key(KeyCode::Char('n')));
    }

    #[test]
    fn c_opens_the_checkout_form_and_names_the_agent_from_the_branch_or_link() {
        let mut m = model(&[]);
        update(&mut m, key(KeyCode::Char('c')));
        assert_eq!(form(&m).kind, FormKind::Checkout);
        assert_eq!(derived(&m).suggestion, None);
        assert!(matches!(
            derived(&m).submission,
            Submission::Blocked(Blocked::Empty(FirstField::Target))
        ));

        type_text(&mut m, "axel/chargebee-webhook-handler-classes");
        let d = derived(&m);
        assert_eq!(d.name, "axel-chargebee");
        assert_eq!(
            d.suggestion.map(|s| s.source),
            Some(crate::model::NameSource::Branch)
        );
        assert!(matches!(
            d.submission,
            Submission::Ready(Launchable::Checkout {
                target: agent_core::names::Checkout::Branch(_),
                ..
            })
        ));

        update(&mut m, key(KeyCode::Esc));
        update(&mut m, key(KeyCode::Char('c')));
        update(
            &mut m,
            Msg::Paste("https://github.com/acme/api/pull/482".into()),
        );
        let d = derived(&m);
        assert_eq!(d.name, "pr-482");
        assert_eq!(
            d.suggestion.map(|s| s.source),
            Some(crate::model::NameSource::PullRequest(PrBranch::Asking)),
            "named by the number until GitHub says which branch"
        );

        update(&mut m, key(KeyCode::Esc));
        update(&mut m, key(KeyCode::Char('c')));
        type_text(&mut m, "https://github.com/acme/api/issues/5");
        assert!(matches!(
            derived(&m).submission,
            Submission::Blocked(Blocked::Target(_))
        ));
        assert!(
            matches!(form(&m).naming.state, NamingState::Idle),
            "never asks the model"
        );
    }

    fn branch_lookup(effects: &[Effect]) -> Option<(u64, Ticket)> {
        effects.iter().find_map(|e| match e {
            Effect::LookUpBranch { pr, ticket } => Some((pr.number, *ticket)),
            _ => None,
        })
    }

    fn checkout_naming(m: &Model) -> Option<CheckoutNaming> {
        match derived(m).submission {
            Submission::Ready(Launchable::Checkout { naming, .. }) => Some(naming),
            _ => None,
        }
    }

    #[test]
    fn a_pull_requests_name_gains_its_branch_once_github_answers() {
        let mut m = model(&[]);
        update(&mut m, key(KeyCode::Char('c')));
        update(
            &mut m,
            Msg::Paste("https://github.com/acme/api/pull/69181".into()),
        );
        let Some((69181, ticket)) = branch_lookup(&tick(&mut m)) else {
            panic!("GitHub is asked for the branch");
        };
        assert_eq!(branch_lookup(&tick(&mut m)), None, "asked once");
        assert_eq!(derived(&m).name, "pr-69181");
        assert_eq!(
            checkout_naming(&m),
            Some(CheckoutNaming::Branch),
            "a launch before the answer names the agent from the branch it looks up"
        );

        update(
            &mut m,
            Msg::PullRequestBranch {
                ticket,
                result: Ok(own_head("chore/enum-predicates")),
            },
        );
        let d = derived(&m);
        assert_eq!(d.name, "pr-69181-chore-enum");
        assert_eq!(
            d.suggestion.map(|s| s.source),
            Some(crate::model::NameSource::PullRequest(PrBranch::Found))
        );
        assert_eq!(checkout_naming(&m), Some(CheckoutNaming::Form));
    }

    #[test]
    fn a_typed_name_outlasts_the_pull_requests_branch() {
        let mut m = model(&[]);
        update(&mut m, key(KeyCode::Char('c')));
        update(
            &mut m,
            Msg::Paste("https://github.com/acme/api/pull/69181".into()),
        );
        let Some((_, ticket)) = branch_lookup(&tick(&mut m)) else {
            panic!("GitHub is asked for the branch");
        };
        update(&mut m, key(KeyCode::Tab));
        type_text(&mut m, "review-enums");
        update(
            &mut m,
            Msg::PullRequestBranch {
                ticket,
                result: Ok(own_head("chore/enum-predicates")),
            },
        );
        assert_eq!(derived(&m).name, "review-enums");
        assert_eq!(checkout_naming(&m), Some(CheckoutNaming::Form));
    }

    #[test]
    fn an_answer_about_a_pull_request_since_edited_away_is_dropped() {
        let mut m = model(&[]);
        update(&mut m, key(KeyCode::Char('c')));
        type_text(&mut m, "https://github.com/acme/api/pull/48");
        let Some((48, stale)) = branch_lookup(&tick(&mut m)) else {
            panic!("GitHub is asked for the branch");
        };
        type_text(&mut m, "2");
        let Some((482, ticket)) = branch_lookup(&tick(&mut m)) else {
            panic!("the new link is asked about");
        };
        update(
            &mut m,
            Msg::PullRequestBranch {
                ticket: stale,
                result: Ok(own_head("feature/old")),
            },
        );
        assert_eq!(derived(&m).name, "pr-482", "an answer for #48");
        update(
            &mut m,
            Msg::PullRequestBranch {
                ticket,
                result: Ok(own_head("feature/x")),
            },
        );
        assert_eq!(derived(&m).name, "pr-482-feature-x");

        update(&mut m, key(KeyCode::Backspace));
        tick(&mut m);
        update(
            &mut m,
            Msg::PullRequestBranch {
                ticket,
                result: Ok(own_head("feature/x")),
            },
        );
        assert_eq!(
            derived(&m).name,
            "pr-48",
            "#482's answer doesn't name #48 once it's linked again"
        );
    }

    #[test]
    fn a_failed_branch_lookup_keeps_the_number_and_says_why() {
        let mut m = model(&[]);
        update(&mut m, key(KeyCode::Char('c')));
        update(
            &mut m,
            Msg::Paste("https://github.com/acme/api/pull/482".into()),
        );
        let Some((_, ticket)) = branch_lookup(&tick(&mut m)) else {
            panic!("GitHub is asked for the branch");
        };
        let why = Cause::message("gh: not logged in".into());
        update(
            &mut m,
            Msg::PullRequestBranch {
                ticket,
                result: Err(why.clone()),
            },
        );
        let d = derived(&m);
        assert_eq!(d.name, "pr-482");
        assert_eq!(
            d.suggestion.map(|s| s.source),
            Some(crate::model::NameSource::PullRequest(PrBranch::Failed(why)))
        );
        assert_eq!(checkout_naming(&m), Some(CheckoutNaming::Branch));
    }

    #[test]
    fn a_pull_request_in_a_prompt_is_named_by_its_branch_once_known() {
        let mut m = model(&[]);
        open_form(&mut m);
        type_text(
            &mut m,
            "review https://github.com/acme/api/pull/482 for races",
        );
        let Some((482, ticket)) = branch_lookup(&tick(&mut m)) else {
            panic!("GitHub is asked for the branch");
        };
        assert_eq!(derived(&m).name, "pr-482");
        update(
            &mut m,
            Msg::PullRequestBranch {
                ticket,
                result: Ok(own_head("feature/x")),
            },
        );
        assert_eq!(derived(&m).name, "pr-482-feature-x");

        update(&mut m, key(KeyCode::Esc));
        open_form(&mut m);
        type_text(
            &mut m,
            "https://linear.app/t/issue/ENG-9/races https://github.com/acme/api/pull/482",
        );
        assert_eq!(
            branch_lookup(&tick(&mut m)),
            None,
            "a Linear link names it first"
        );
    }

    #[test]
    fn a_name_already_an_agent_attaches_on_its_branch_and_is_refused_on_another() {
        let on_branch = |path: &str, branch: &str| agent_core::model::Worktree {
            path: path.into(),
            head: agent_core::model::Head::Branch(branch.parse().expect("parses")),
        };
        let obs = Observation {
            sessions: agent_core::testing::standing(vec![SessionInfo {
                name: name("fix"),
                status: SessionStatus::Live {
                    cwd: Some("/w/api/fix".into()),
                },
                identity: Identity::Unidentified,
            }]),
            repos: vec![(
                root("/src/api"),
                RepoWorktrees {
                    main: wt("/src/api"),
                    linked: vec![on_branch("/w/api/fix", "feature/x"), wt("/w/api/idle")],
                },
            )],
            ..Observation::default()
        };
        let snapshot = assemble(
            &obs,
            &Layout::new("/w".into()).expect("absolute"),
            &[],
            agent_core::testing::NAME_LIMIT,
        )
        .0;
        let mut m = crate::fixtures::model("/w/api/fix/src");
        m.view = crate::model::View::Focus;
        m.visibility = Visibility::All;
        update(&mut m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
        update(&mut m, key(KeyCode::Char('c')));
        type_text(&mut m, "feature/x");
        update(&mut m, key(KeyCode::Tab));
        type_text(&mut m, "fix");
        assert!(matches!(
            derived(&m).submission,
            Submission::Ready(Launchable::Checkout { .. })
        ));
        update(&mut m, key(KeyCode::BackTab));
        type_text(&mut m, "-old");
        assert!(matches!(
            derived(&m).submission,
            Submission::Blocked(Blocked::OnAnotherBranch(Some(on))) if on.as_str() == "feature/x"
        ));
        update(&mut m, key(KeyCode::Enter));
        assert!(
            matches!(form(&m).phase, Phase::Editing),
            "refused before the worker"
        );

        update(&mut m, key(KeyCode::Esc));
        update(&mut m, key(KeyCode::Char('c')));
        update(
            &mut m,
            Msg::Paste("https://github.com/acme/api/pull/9".into()),
        );
        update(&mut m, key(KeyCode::Tab));
        type_text(&mut m, "fix");
        assert!(
            matches!(
                derived(&m).submission,
                Submission::Ready(Launchable::Checkout { .. })
            ),
            "a pull request's branch isn't known until the worker asks"
        );
    }

    #[test]
    fn a_name_that_is_an_agent_in_another_repo_is_refused() {
        let mut m = model(&[]);
        update(&mut m, key(KeyCode::Char('c')));
        type_text(&mut m, "fix-ci");
        update(&mut m, key(KeyCode::Tab));
        type_text(&mut m, "fix");
        update(&mut m, key(KeyCode::Tab));
        type_text(&mut m, "web");
        assert!(matches!(
            derived(&m).submission,
            Submission::Blocked(Blocked::InAnotherRepo(repo)) if repo.name().as_deref() == Some("api")
        ));
    }

    #[test]
    fn a_pull_request_link_picks_the_repo_it_names_while_nothing_is_typed() {
        let mut m = model(&[]);
        update(&mut m, key(KeyCode::Char('c')));
        update(
            &mut m,
            Msg::Paste("https://github.com/acme/web/pull/9".into()),
        );
        assert_eq!(
            derived(&m).repo_input,
            crate::model::RepoInput::Default(Some(root("/src/web")))
        );
        update(&mut m, key(KeyCode::Tab));
        update(&mut m, key(KeyCode::Tab));
        type_text(&mut m, "api");
        assert!(matches!(
            derived(&m).repo_input,
            crate::model::RepoInput::Search(Some(found)) if found == root("/src/api")
        ));

        update(&mut m, key(KeyCode::Esc));
        update(&mut m, key(KeyCode::Char('c')));
        update(
            &mut m,
            Msg::Paste("https://github.com/acme/other/pull/9".into()),
        );
        assert_eq!(
            derived(&m).repo_input,
            crate::model::RepoInput::Default(Some(root("/src/api"))),
            "an unknown repo keeps the selected one"
        );
    }

    #[test]
    fn enter_in_the_checkout_form_submits_a_checkout_in_the_chosen_repo() {
        let mut m = model(&[]);
        update(&mut m, key(KeyCode::Char('c')));
        type_text(&mut m, "fix-ci");
        let effects = update(&mut m, key(KeyCode::Enter));
        let Some(Effect::Job(Job::Launch { launch, ticket, .. })) = effects.first() else {
            panic!("launches");
        };
        assert_eq!(
            *launch,
            Launchable::Checkout {
                name: name("fix-ci").to_string().parse().expect("parses"),
                naming: CheckoutNaming::Form,
                repo: crate::model::RepoChoice::Known(root("/src/api")),
                target: "fix-ci".parse().expect("parses"),
            }
        );
        assert!(matches!(form(&m).phase, Phase::Submitting { .. }));
        assert_eq!(m.launching, vec![(*ticket, name("fix-ci"))]);
        update(
            &mut m,
            Msg::Launched {
                ticket: *ticket,
                result: Err(Cause::message(
                    "branch fix-ci not found locally or on origin".into(),
                )),
            },
        );
        assert!(matches!(form(&m).phase, Phase::Editing));
        assert_eq!(
            form(&m).error.as_ref().map(|e| e.says(&m)).as_deref(),
            Some("branch fix-ci not found locally or on origin")
        );
    }

    #[test]
    fn a_checkout_that_reaches_another_worktree_is_followed_by_its_real_name() {
        let mut m = model(&[]);
        update(&mut m, key(KeyCode::Char('c')));
        type_text(&mut m, "feature/x");
        let effects = update(&mut m, key(KeyCode::Enter));
        let Some(Effect::Job(Job::Launch { ticket, .. })) = effects.first() else {
            panic!("launches");
        };
        let ticket = *ticket;
        update(&mut m, key(KeyCode::Esc));
        assert!(matches!(m.follow, Some(Follow::Started { .. })));
        update(
            &mut m,
            Msg::Launched {
                ticket,
                result: Ok(Arrived {
                    session: name("idle"),
                    spec: agent_core::process::LaunchSpec::new("agent"),
                }),
            },
        );
        assert!(
            matches!(&m.follow, Some(Follow::Started { name: Some(n), .. }) if *n == name("idle"))
        );
    }

    #[test]
    fn new_opens_on_the_selected_repo_and_derives_the_name() {
        let mut m = model(&[]);
        open_form(&mut m);
        assert_eq!(
            form(&m)
                .default_repo
                .as_ref()
                .map(|r| r.name().into_owned())
                .as_deref(),
            Some("api")
        );
        type_text(&mut m, "Fix the flaky login test");
        assert_eq!(
            form(&m).name,
            "",
            "the name is a suggestion, not typed text"
        );
        assert_eq!(derived(&m).name, "fix-flaky-login-test");
        assert!(matches!(&derived(&m).check, NameCheck::Free(_)));
    }

    #[test]
    fn derived_names_never_point_at_an_existing_agent() {
        let mut m = model(&[]);
        open_form(&mut m);
        type_text(&mut m, "fix");
        assert_eq!(derived(&m).name, "fix-2");
        assert!(matches!(&derived(&m).check, NameCheck::Free(_)));
    }

    #[test]
    fn a_name_an_agent_has_in_another_case_is_never_offered_or_submitted() {
        let mut m = model(&[]);
        open_form(&mut m);
        type_text(&mut m, "FIX");
        assert!(derived(&m).name.eq_ignore_ascii_case("fix-2"));
        update(&mut m, key(KeyCode::Tab));
        type_text(&mut m, "Fix");
        let taken = NameCheck::OtherCase(name("fix"));
        assert_eq!(derived(&m).check, taken);
        assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
    }

    #[test]
    fn overlong_names_cant_be_submitted() {
        let mut m = model(&[]);
        open_form(&mut m);
        update(&mut m, key(KeyCode::Tab));
        type_text(&mut m, "a-name-that-is-far-too-long");
        assert!(matches!(
            &derived(&m).check,
            NameCheck::TooLong { over, limit: 20 } if over.get() == 7
        ));
        assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
        assert!(matches!(m.overlay, Overlay::New(_)));
    }

    #[test]
    fn typing_a_name_replaces_the_suggestion() {
        let mut m = model(&[]);
        open_form(&mut m);
        type_text(&mut m, "add dark mode");
        update(&mut m, key(KeyCode::Tab));
        type_text(&mut m, "dm");
        assert_eq!(derived(&m).name, "dm");
        update(&mut m, key_with(KeyCode::Char('r'), KeyModifiers::CONTROL));
        assert_eq!(
            derived(&m).name,
            "add-dark-mode",
            "⌃R goes back to the suggestion"
        );
    }

    mod interrupts {
        use super::*;
        use agent_core::activity::{Current, InterruptSignal, Talk};
        use agent_core::ports::{Probe, TranscriptStamp};

        const WORKER: &str = "auth-refresh-2";

        fn current() -> Current {
            Current {
                at: TranscriptRef::new("/t/s.jsonl"),
                talk: Talk::Spoken,
            }
        }

        fn watching(states: &[(&str, State)]) -> Model {
            let mut m = crate::fixtures::fleet(10);
            let mut activities = HashMap::new();
            for (agent, state) in states {
                let mut activity = reported(state.clone(), 5);
                activity.current = Some(current().into());
                activity.interrupts = InterruptSignal::Transcript;
                activities.insert(name(agent), activity);
            }
            m.activities = Some(activities);
            m
        }

        fn probes(effects: &[Effect]) -> Vec<(String, Option<TranscriptStamp>)> {
            effects
                .iter()
                .filter_map(|e| match e {
                    Effect::ProbeTranscript { name, seen, .. } => {
                        Some((name.to_string(), seen.clone()))
                    }
                    _ => None,
                })
                .collect()
        }

        fn working() -> State {
            State::Working { tools: Vec::new() }
        }

        fn stamp(len: u64) -> TranscriptStamp {
            TranscriptStamp::new(len, None)
        }

        fn standing(m: &Model) -> Standing {
            m.activity(&name(WORKER))
                .and_then(Activity::probeable)
                .expect("going or stopped")
                .1
        }

        fn answer(m: &mut Model, standing: Standing, result: Result<Probe, Cause>) {
            update(
                m,
                Msg::Probed {
                    name: name(WORKER),
                    standing,
                    result,
                },
            );
        }

        fn newer(m: &mut Model) {
            let mut newer = reported(working(), 0);
            newer.current = Some(current().into());
            newer.interrupts = InterruptSignal::Transcript;
            newer.events = 2;
            update(m, Msg::Activities(HashMap::from([(name(WORKER), newer)])));
        }

        #[test]
        fn every_going_or_interrupted_agent_is_read_not_only_the_one_shown() {
            let mut m = watching(&[
                (WORKER, working()),
                ("obs-layout-4", State::Delegating),
                ("docs-sweep-6", State::Interrupted),
                ("payroll-fix-3", State::Done { summary: None }),
                ("bell-fix-5", State::Idle),
            ]);
            m.set_cursor(Cursor::Entry(name("payroll-fix-3")));
            let mut checked: Vec<String> = probes(&tick(&mut m)).into_iter().map(|p| p.0).collect();
            checked.sort();
            assert_eq!(checked, ["auth-refresh-2", "docs-sweep-6", "obs-layout-4"]);
        }

        #[test]
        fn a_harness_that_sends_an_event_for_an_interrupt_is_not_read() {
            let mut m = watching(&[(WORKER, working())]);
            if let Some(activity) = m.activities.as_mut().and_then(|a| a.get_mut(&name(WORKER))) {
                activity.interrupts = InterruptSignal::Reported;
            }
            assert_eq!(probes(&tick(&mut m)), []);
        }

        #[test]
        fn an_agent_whose_hooks_named_no_transcript_has_none_to_read() {
            let mut m = watching(&[(WORKER, working())]);
            if let Some(activity) = m.activities.as_mut().and_then(|a| a.get_mut(&name(WORKER))) {
                activity.current = None;
            }
            assert_eq!(probes(&tick(&mut m)), []);
        }

        #[test]
        fn an_agent_is_read_again_only_once_the_interval_has_passed() {
            let mut m = watching(&[(WORKER, working())]);
            assert_eq!(probes(&tick(&mut m)).len(), 1);
            let soon = m.clock.after(PROBE_EVERY / 2);
            assert_eq!(probes(&tick_at(&mut m, soon)), [], "too soon");
            let due = m.clock.after(PROBE_EVERY);
            assert_eq!(probes(&tick_at(&mut m, due)).len(), 1);
        }

        #[test]
        fn the_file_as_last_found_travels_with_the_next_read_while_nothing_new_was_reported() {
            let mut m = watching(&[(WORKER, working())]);
            let proof = standing(&m);
            assert_eq!(probes(&tick(&mut m)), [(WORKER.to_string(), None)]);
            answer(&mut m, proof.clone(), Ok(Probe::Going(stamp(10))));
            let due = m.clock.after(PROBE_EVERY);
            assert_eq!(
                probes(&tick_at(&mut m, due)),
                [(WORKER.to_string(), Some(stamp(10)))]
            );
        }

        #[test]
        fn a_report_since_the_last_read_makes_the_next_one_read_the_file_again() {
            let mut m = watching(&[(WORKER, working())]);
            let proof = standing(&m);
            tick(&mut m);
            answer(&mut m, proof.clone(), Ok(Probe::Going(stamp(10))));
            newer(&mut m);
            let due = m.clock.after(PROBE_EVERY);
            assert_eq!(probes(&tick_at(&mut m, due)), [(WORKER.to_string(), None)]);
        }

        #[test]
        fn an_answer_for_an_older_proof_does_not_overwrite_what_a_newer_read_found() {
            let mut m = watching(&[(WORKER, working())]);
            let old = standing(&m);
            tick(&mut m);
            newer(&mut m);
            let due = m.clock.after(PROBE_EVERY);
            tick_at(&mut m, due);
            answer(&mut m, old, Ok(Probe::Going(stamp(10))));
            let due = m.clock.after(PROBE_EVERY * 2);
            assert_eq!(probes(&tick_at(&mut m, due)), [(WORKER.to_string(), None)]);
        }

        #[test]
        fn a_failed_read_is_told_once_and_the_next_one_reads_the_file_again() {
            let mut m = watching(&[(WORKER, working())]);
            let proof = standing(&m);
            tick(&mut m);
            answer(&mut m, proof.clone(), Ok(Probe::Going(stamp(10))));
            let due = m.clock.after(PROBE_EVERY);
            tick_at(&mut m, due);
            answer(&mut m, proof.clone(), Err(Cause::message("io".into())));
            assert!(status(&m).contains("couldn't read auth-refresh-2's transcript"));
            m.status = None;
            let due = m.clock.after(PROBE_EVERY * 2);
            assert_eq!(probes(&tick_at(&mut m, due)), [(WORKER.to_string(), None)]);
            answer(&mut m, proof.clone(), Err(Cause::message("io".into())));
            assert_eq!(status(&m), "", "once is enough");
        }

        #[test]
        fn an_agent_with_no_transcript_is_not_read_again_for_that_proof() {
            let mut m = watching(&[(WORKER, working())]);
            let proof = standing(&m);
            tick(&mut m);
            answer(&mut m, proof.clone(), Ok(Probe::NoTranscript));
            let due = m.clock.after(PROBE_EVERY * 5);
            assert_eq!(probes(&tick_at(&mut m, due)), []);
            newer(&mut m);
            let due = m.clock.after(PROBE_EVERY * 6);
            assert_eq!(
                probes(&tick_at(&mut m, due)).len(),
                1,
                "a new proof asks again"
            );
        }

        #[test]
        fn an_interrupted_agent_is_shown_as_stopped_and_its_transcript_is_still_watched() {
            let mut m = watching(&[(WORKER, State::Interrupted)]);
            let (_, entry) = m
                .snapshot()
                .and_then(|s| s.entry(&name(WORKER)))
                .expect("listed");
            assert!(matches!(
                m.status(entry),
                crate::model::AgentStatus::Interrupted { .. }
            ));
            assert_eq!(probes(&tick(&mut m)).len(), 1, "it may carry on");
        }
    }

    mod approvals {
        use super::*;
        use crate::fixtures::{ask_to_run, found_call};
        use crate::model::{AgentStatus, Doing};
        use agent_core::ports::CallSeen;

        const WORKER: &str = "auth-refresh-2";

        fn status_of(m: &Model) -> AgentStatus {
            let (_, entry) = m
                .snapshot()
                .and_then(|s| s.entry(&name(WORKER)))
                .expect("listed");
            m.status(entry)
        }

        fn asking_to_run_make() -> Model {
            let mut m = crate::fixtures::fleet(10);
            ask_to_run(&mut m, WORKER, "make");
            assert!(matches!(status_of(&m), AgentStatus::Asking { .. }));
            assert!(m.needs_you().contains(&name(WORKER)));
            assert_eq!(m.hold(&name(WORKER)), Some(Hold::Asking));
            m
        }

        #[test]
        fn an_approved_command_shows_as_running_and_takes_messages_before_it_ends() {
            let mut m = asking_to_run_make();
            let effects = tick(&mut m);
            found_call(&mut m, &effects, WORKER, CallSeen::Started, 30);
            let status = status_of(&m);
            assert!(
                matches!(
                    &status,
                    AgentStatus::Working { doing: Doing::Tool { name, .. }, .. } if name == "Bash"
                ),
                "{status:?}"
            );
            assert!(!m.needs_you().contains(&name(WORKER)));
            assert_eq!(m.hold(&name(WORKER)), None);
        }

        #[test]
        fn an_agent_that_carries_on_after_a_refusal_shows_as_working_and_takes_messages() {
            let mut m = asking_to_run_make();
            let effects = tick(&mut m);
            found_call(&mut m, &effects, WORKER, CallSeen::Over, 30);
            let status = status_of(&m);
            assert!(
                matches!(&status, AgentStatus::Working { doing, .. } if !matches!(doing, Doing::Tool { .. })),
                "{status:?}"
            );
            assert!(!m.needs_you().contains(&name(WORKER)));
            assert_eq!(m.hold(&name(WORKER)), None);
        }

        #[test]
        fn a_command_that_last_started_before_it_asked_still_needs_the_user() {
            let mut m = asking_to_run_make();
            let effects = tick(&mut m);
            found_call(&mut m, &effects, WORKER, CallSeen::Started, 90);
            assert!(matches!(status_of(&m), AgentStatus::Asking { .. }));
            assert!(m.needs_you().contains(&name(WORKER)));
            assert_eq!(m.hold(&name(WORKER)), Some(Hold::Asking));
        }

        #[test]
        fn the_file_a_start_before_the_question_was_found_in_travels_with_the_next_read() {
            let mut m = asking_to_run_make();
            let effects = tick(&mut m);
            found_call(&mut m, &effects, WORKER, CallSeen::Started, 90);
            let due = m.clock.after(PROBE_EVERY);
            let seen = tick_at(&mut m, due).into_iter().find_map(|e| match e {
                Effect::ProbeTranscript { name: of, seen, .. } if of == name(WORKER) => seen,
                _ => None,
            });
            assert_eq!(
                seen,
                Some(agent_core::ports::TranscriptStamp::new(10, None))
            );
        }
    }

    #[test]
    fn a_pause_in_typing_is_measured_on_the_clock_the_tick_is_given() {
        let mut m = model(&[]);
        open_form(&mut m);
        type_text(&mut m, "why is the export slow");
        let asks = |effects: Vec<Effect>| {
            effects
                .iter()
                .filter(|e| matches!(e, Effect::SuggestName { .. }))
                .count()
        };
        let almost = m
            .clock
            .after(crate::model::NAMING_DEBOUNCE.saturating_sub(Duration::from_millis(1)));
        assert_eq!(asks(tick_at(&mut m, almost)), 0, "typing hasn't paused");
        let paused = m.clock.after(Duration::from_millis(1));
        assert_eq!(asks(tick_at(&mut m, paused)), 1);
        let after = m.clock.after(crate::model::NAMING_DEBOUNCE);
        assert_eq!(asks(tick_at(&mut m, after)), 0, "asked once");
    }

    #[test]
    fn typing_again_before_the_pause_ends_asks_for_the_newer_prompt_only() {
        let mut m = model(&[]);
        open_form(&mut m);
        type_text(&mut m, "why is the export slow");
        let half = m.clock.after(crate::model::NAMING_DEBOUNCE / 2);
        m.clock = half;
        type_text(&mut m, "?");
        let first_due = m.clock.after(crate::model::NAMING_DEBOUNCE / 2);
        let effects = tick_at(&mut m, first_due);
        assert!(
            !effects
                .iter()
                .any(|e| matches!(e, Effect::SuggestName { .. })),
            "the earlier pause was pushed back"
        );
        let due = m.clock.after(crate::model::NAMING_DEBOUNCE);
        let asked: Vec<_> = tick_at(&mut m, due)
            .into_iter()
            .filter_map(|e| match e {
                Effect::SuggestName { edit, .. } => Some(edit),
                _ => None,
            })
            .collect();
        assert_eq!(asked, [form(&m).naming.edit]);
    }

    #[test]
    fn an_info_message_expires_on_the_clock_the_tick_is_given() {
        let mut m = model(&[]);
        m.info("took a moment");
        let almost = m.clock.after(INFO_TTL);
        tick_at(&mut m, almost);
        assert!(m.status.is_some(), "kept for exactly its time to live");
        let over = m.clock.after(Duration::from_millis(1));
        tick_at(&mut m, over);
        assert!(m.status.is_none());
        m.error("kept");
        let long = m.clock.after(INFO_TTL * 10);
        tick_at(&mut m, long);
        assert!(m.status.is_some(), "errors stay until a key");
    }

    #[test]
    fn the_preview_waits_out_its_debounce_on_the_models_clock() {
        let mut m = model(&[]);
        m.schedule_preview();
        let almost = m
            .clock
            .after(crate::model::PREVIEW_DEBOUNCE.saturating_sub(Duration::from_millis(1)));
        tick_at(&mut m, almost);
        assert!(m.preview_at.is_some(), "still waiting");
        let due = m.clock.after(Duration::from_millis(1));
        tick_at(&mut m, due);
        assert!(m.preview_at.is_none(), "taken once it is due");
    }

    fn type_repo(m: &mut Model, text: &str) {
        update(m, key(KeyCode::BackTab));
        type_text(m, text);
    }

    #[test]
    fn a_typed_repo_path_is_looked_at_by_the_worker_once_and_never_by_the_form() {
        let mut m = model(&[]);
        open_form(&mut m);
        type_text(&mut m, "add dark mode");
        type_repo(&mut m, "/no/such/place");
        let dir = std::path::PathBuf::from("/no/such/place");
        assert_eq!(derived(&m).repo_input, RepoInput::Checking(dir.clone()));
        assert!(
            matches!(
                derived(&m).submission,
                Submission::Blocked(Blocked::Checking)
            ),
            "nothing is submitted on a guess"
        );
        let checks = |effects: &[Effect]| {
            effects
                .iter()
                .filter(|e| matches!(e, Effect::Job(Job::CheckDir(_))))
                .count()
        };
        assert_eq!(checks(&tick(&mut m)), 1);
        assert_eq!(checks(&tick(&mut m)), 0, "asked once per path");

        update(
            &mut m,
            Msg::DirChecked {
                path: "/another".into(),
                found: Found::Dir,
            },
        );
        assert_eq!(
            derived(&m).repo_input,
            RepoInput::Checking(dir.clone()),
            "an answer about another path counts for nothing"
        );
        update(
            &mut m,
            Msg::DirChecked {
                path: dir.clone(),
                found: Found::Nothing,
            },
        );
        assert_eq!(derived(&m).repo_input, RepoInput::Missing(dir.clone()));
        assert_eq!(checks(&tick(&mut m)), 0, "answered");

        type_text(&mut m, "x");
        assert!(matches!(derived(&m).repo_input, RepoInput::Checking(_)));
        assert_eq!(checks(&tick(&mut m)), 1, "a new path is asked about");
    }

    #[test]
    fn a_directory_the_worker_found_is_a_path_to_launch_in() {
        let mut m = model(&[]);
        open_form(&mut m);
        type_text(&mut m, "add dark mode");
        type_repo(&mut m, "/src/new");
        tick(&mut m);
        update(
            &mut m,
            Msg::DirChecked {
                path: "/src/new".into(),
                found: Found::Dir,
            },
        );
        assert!(matches!(
            derived(&m).submission,
            Submission::Ready(Launchable::Create {
                repo: crate::model::RepoChoice::Path(_),
                ..
            })
        ));
    }

    #[test]
    fn the_model_is_asked_once_typing_pauses_and_only_its_latest_answer_counts() {
        let mut m = model(&[]);
        open_form(&mut m);
        type_text(&mut m, "why is the export slow");
        let Overlay::New(f) = &mut m.overlay else {
            panic!()
        };
        f.naming.state = NamingState::Due(m.clock.mono());
        let effects = tick(&mut m);
        let Some(edit) = effects.iter().find_map(|e| match e {
            Effect::SuggestName { edit, .. } => Some(*edit),
            _ => None,
        }) else {
            panic!("no ask")
        };
        update(
            &mut m,
            Msg::NameSuggested {
                edit: PromptEdit::default(),
                name: "stale".parse().ok(),
            },
        );
        assert_eq!(
            derived(&m).suggestion.map(|s| s.source),
            Some(crate::model::NameSource::Words)
        );
        update(
            &mut m,
            Msg::NameSuggested {
                edit,
                name: "slow-export".parse().ok(),
            },
        );
        assert_eq!(derived(&m).name, "slow-export");
        type_text(&mut m, "!");
        assert_ne!(
            derived(&m).name,
            "slow-export",
            "a new prompt drops the old answer"
        );
    }

    #[test]
    fn linked_prompts_are_named_from_the_link_without_asking() {
        let mut m = model(&[]);
        open_form(&mut m);
        type_text(
            &mut m,
            "look at https://linear.app/t/issue/ENG-7/broken-export please",
        );
        assert_eq!(derived(&m).name, "eng-7-broken-export");
        assert!(matches!(form(&m).naming.state, NamingState::Idle));
    }

    #[test]
    fn submitting_creates_in_the_chosen_repo_and_connects() {
        let mut m = model(&[]);
        open_form(&mut m);
        type_text(&mut m, "add dark mode");
        let effects = update(&mut m, key(KeyCode::Enter));
        let [
            Effect::Job(Job::Launch {
                launch:
                    Launchable::Create {
                        name,
                        repo: crate::model::RepoChoice::Known(root),
                        task: Some(task),
                    },
                ticket,
                ..
            }),
        ] = effects.as_slice()
        else {
            panic!("expected a create job");
        };
        assert_eq!(name.as_str(), "add-dark-mode");
        assert_eq!(root.name(), "api");
        assert_eq!(task.as_str(), "add dark mode");
        assert!(
            matches!(&m.pane, Pane::Connecting { name, .. } if name.as_str() == "add-dark-mode")
        );
        let ticket = *ticket;
        update(
            &mut m,
            Msg::Launched {
                ticket,
                result: Err(Cause::message("boom".into())),
            },
        );
        assert_eq!(
            form(&m).error.as_ref().map(|e| e.says(&m)).as_deref(),
            Some("boom")
        );
        assert_eq!(
            form(&m).task,
            "add dark mode",
            "the text survives a failure"
        );
        assert!(matches!(form(&m).phase, Phase::Editing) && m.follow.is_none());
    }

    #[test]
    fn typed_names_attach_to_live_agents_with_the_task() {
        let mut m = model(&[]);
        open_form(&mut m);
        type_text(&mut m, "rerun ci");
        update(&mut m, key(KeyCode::Tab));
        type_text(&mut m, "fix");
        assert!(matches!(&derived(&m).check, NameCheck::Live { .. }));
        let effects = update(&mut m, key(KeyCode::Enter));
        assert!(matches!(
            effects.as_slice(),
            [Effect::Job(Job::Launch {
                launch: Launchable::Attach { task: Some(_), .. },
                ..
            })]
        ));
    }

    #[test]
    fn idle_worktrees_start_with_the_task_and_main_checkouts_are_refused() {
        let mut m = model(&[]);
        open_form(&mut m);
        type_text(&mut m, "go");
        update(&mut m, key(KeyCode::Tab));
        type_text(&mut m, "idle");
        assert!(matches!(&derived(&m).check, NameCheck::Idle { .. }));
        update(&mut m, key_with(KeyCode::Char('u'), KeyModifiers::CONTROL));
        type_text(&mut m, "web");
        assert!(matches!(&derived(&m).check, NameCheck::MainCheckout(_)));
        assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
    }

    #[test]
    fn a_main_checkout_is_started_from_the_list_not_the_form() {
        let mut m = model(&[]);
        open_form(&mut m);
        type_text(&mut m, "go");
        update(&mut m, key(KeyCode::Tab));
        type_text(&mut m, "api");
        assert!(matches!(derived(&m).check, NameCheck::MainCheckout(_)));
        assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
    }

    #[test]
    fn a_prompt_that_gives_no_name_sends_enter_to_the_name_and_says_one_is_needed() {
        let mut m = model(&[]);
        open_form(&mut m);
        let nothing = Submission::Blocked(Blocked::Empty(FirstField::Prompt));
        let on_repo = |m: &mut Model| {
            edit_form(m, |form| {
                form.repo.choose(root("/src/api"));
                form.focus = Field::Repo;
            });
        };
        on_repo(&mut m);
        assert_eq!(derived(&m).submission, nothing);
        assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
        assert_eq!((form(&m).focus, &form(&m).error), (Field::Task, &None));
        type_text(&mut m, "???");
        on_repo(&mut m);
        assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
        assert_eq!(form(&m).focus, Field::Name);
        let why = form(&m).error.as_ref().map(|why| why.says(&m));
        assert_eq!(why.as_deref(), Some("type a name"));
        type_text(&mut m, "x");
        assert_eq!(form(&m).error, None);
        assert_eq!(update(&mut m, key(KeyCode::Enter)).len(), 1);
    }

    /// The rows under the form's repo field, and the one highlighted.
    fn repo_rows(m: &Model) -> (Vec<String>, Option<usize>) {
        let RepoRows { rows, at } = derived(m).repos;
        let path = |repo: &RepoRoot| repo.path().display().to_string();
        (rows.iter().map(path).collect(), at)
    }

    fn launched_in(effects: &[Effect]) -> RepoRoot {
        let [
            Effect::Job(Job::Launch {
                launch:
                    Launchable::Create {
                        repo: crate::model::RepoChoice::Known(repo),
                        ..
                    },
                ..
            }),
        ] = effects
        else {
            panic!("an agent is created");
        };
        repo.clone()
    }

    #[test]
    fn the_repo_field_lists_every_repo_with_the_default_chosen_and_enter_takes_the_one_moved_to() {
        let mut m = model(&[]);
        crate::fixtures::catalogued(&mut m, vec![root("/srv/tools")]);
        open_form(&mut m);
        type_text(&mut m, "add dark mode");
        update(&mut m, key(KeyCode::BackTab));
        let every = ["/src/api", "/src/web", "/srv/tools"].map(String::from);
        assert_eq!(repo_rows(&m), (every.to_vec(), Some(0)));
        update(&mut m, key(KeyCode::Down));
        update(&mut m, key(KeyCode::Down));
        assert_eq!(repo_rows(&m), (every.to_vec(), Some(2)));
        let effects = update(&mut m, key(KeyCode::Enter));
        assert_eq!(launched_in(&effects), root("/srv/tools"));
    }

    #[test]
    fn with_no_default_no_repo_is_chosen_until_one_is_moved_to_and_enter_shows_them() {
        let mut m = crate::fixtures::fleet(0);
        crate::fixtures::catalogued(&mut m, vec![root("/srv/api"), root("/srv/web")]);
        open_form(&mut m);
        type_text(&mut m, "add dark mode");
        assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
        assert_eq!(form(&m).focus, Field::Repo);
        assert_eq!(repo_rows(&m).1, None);
        assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
        update(&mut m, key(KeyCode::Down));
        let effects = update(&mut m, key(KeyCode::Enter));
        assert_eq!(launched_in(&effects), root("/srv/api"));
    }

    #[test]
    fn enter_on_a_repo_goes_to_the_prompt_while_there_is_nothing_to_name_the_agent_after() {
        let mut m = model(&[]);
        open_form(&mut m);
        update(&mut m, key(KeyCode::BackTab));
        update(&mut m, key(KeyCode::Down));
        assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
        assert_eq!(form(&m).focus, Field::Task);
        type_text(&mut m, "add dark mode");
        let effects = update(&mut m, key(KeyCode::Enter));
        assert_eq!(launched_in(&effects), root("/src/web"));
    }

    #[test]
    fn a_better_match_found_after_leaving_the_repo_field_does_not_take_its_place() {
        let mut m = model(&[]);
        crate::fixtures::catalogued(&mut m, vec![root("/srv/tools")]);
        open_form(&mut m);
        type_text(&mut m, "add dark mode");
        update(&mut m, key(KeyCode::BackTab));
        type_text(&mut m, "to");
        update(&mut m, key(KeyCode::Tab));
        assert_eq!(form(&m).focus, Field::Task);
        crate::fixtures::catalogued(&mut m, vec![root("/srv/to"), root("/srv/tools")]);
        let effects = update(&mut m, key(KeyCode::Enter));
        assert_eq!(launched_in(&effects), root("/srv/tools"));
    }

    #[test]
    fn a_repo_found_later_is_chosen_only_while_none_is() {
        let mut m = crate::fixtures::fleet(0);
        open_form(&mut m);
        type_text(&mut m, "add dark mode");
        update(&mut m, key(KeyCode::BackTab));
        type_text(&mut m, "to");
        assert_eq!(repo_rows(&m).1, None);
        for found in [&["/srv/tools"][..], &["/srv/to", "/srv/tools"]] {
            let found = found.iter().map(|path| root(path));
            let searched = vec![crate::fixtures::searched("/srv", found)];
            let warnings = Vec::new();
            update(&mut m, Msg::Catalogue { searched, warnings });
        }
        let effects = update(&mut m, key(KeyCode::Enter));
        assert_eq!(launched_in(&effects), root("/srv/tools"));
    }

    #[test]
    fn moving_among_repos_does_nothing_while_the_name_is_an_agents() {
        let mut m = model(&["fix"]);
        open_form(&mut m);
        update(&mut m, key(KeyCode::BackTab));
        let before = derived(&m).repo_input;
        update(&mut m, key(KeyCode::BackTab));
        type_text(&mut m, "fix");
        update(&mut m, key(KeyCode::Tab));
        assert!(derived(&m).submission.goes_to_existing());
        update(&mut m, key(KeyCode::Down));
        assert_eq!(derived(&m).repo_input, before);
        assert_eq!(derived(&m).repos, RepoRows::default());
    }

    #[test]
    fn enter_on_a_repo_goes_to_the_branch_while_that_is_empty() {
        for name in ["", "mine"] {
            let mut m = model(&[]);
            super::open_form(&mut m, FormKind::Checkout);
            update(&mut m, key(KeyCode::Tab));
            type_text(&mut m, name);
            update(&mut m, key(KeyCode::Tab));
            update(&mut m, key(KeyCode::Down));
            assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
            assert_eq!(form(&m).focus, Field::Task);
            assert!(form(&m).error.is_none());
            assert_eq!(
                derived(&m).repo_input,
                RepoInput::Search(Some(root("/src/web")))
            );
        }
    }

    #[test]
    fn typing_or_clearing_the_repo_field_drops_the_repo_that_was_chosen() {
        let mut m = model(&[]);
        open_form(&mut m);
        update(&mut m, key(KeyCode::BackTab));
        update(&mut m, key(KeyCode::Down));
        assert_eq!(repo_rows(&m).1, Some(1));
        type_text(&mut m, "a");
        assert_eq!(repo_rows(&m), (vec!["/src/api".into()], Some(0)));
        update(&mut m, key(KeyCode::Backspace));
        assert_eq!(repo_rows(&m).1, Some(0), "not the one from before");
        update(&mut m, key(KeyCode::Down));
        update(&mut m, key_with(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(repo_rows(&m).1, Some(0), "the default");
    }

    #[test]
    fn backgrounding_a_create_lets_the_pane_go_and_previews_it_once_it_shows() {
        let mut m = model(&[]);
        open_form(&mut m);
        type_text(&mut m, "add dark mode");
        let effects = update(&mut m, key(KeyCode::Enter));
        let [Effect::Job(Job::Launch { ticket, .. })] = effects.as_slice() else {
            panic!()
        };
        let ticket = *ticket;
        update(&mut m, key(KeyCode::Esc));
        assert!(matches!(m.overlay, Overlay::None));
        assert_eq!(
            m.pane.awaiting(ticket),
            None,
            "navigating can't be undone by the late result"
        );
        assert!(
            matches!(&m.follow, Some(Follow::Started { name: Some(name), .. }) if name.as_str() == "add-dark-mode")
        );
    }

    #[test]
    fn a_failed_create_keeps_other_follows() {
        let mut m = model(&[]);
        m.follow = Some(Follow::Restored(name("web")));
        let ticket = m.ticket();
        update(
            &mut m,
            Msg::Launched {
                ticket,
                result: Err(Cause::message("boom".into())),
            },
        );
        assert_eq!(m.follow, Some(Follow::Restored(name("web"))));
    }

    #[test]
    fn a_start_is_found_when_case_folding_changes_byte_lengths() {
        use crate::model::starting;
        assert_eq!(starting("kelvin", "\u{212A}E"), Some("lvin"));
        assert_eq!(starting("api", "AP"), Some("i"));
        assert_eq!(starting("api", "x"), None);
    }

    fn with_actions(m: &mut Model) {
        m.actions = r#"
            [[action]]
            key = "t"
            label = "tests"
            run = ["bin/test", "{name}", "{repo}"]

            [[action]]
            key = "s"
            label = "dev server"
            terminal_event = { name = "agent-spawn-dev", value = "{path}" }
        "#
        .parse::<agent_core::config::Config>()
        .expect("succeeds")
        .actions;
    }

    #[test]
    fn actions_run_on_the_selected_agent_with_its_details_as_arguments() {
        let mut m = model(&[]);
        with_actions(&mut m);
        update(&mut m, key(KeyCode::Char('x')));
        assert!(matches!(&m.overlay, Overlay::Actions(n) if n.as_str() == "fix"));
        let effects = update(&mut m, key(KeyCode::Char('t')));
        assert!(matches!(m.overlay, Overlay::None));
        let [Effect::Job(Job::Run { label, launch })] = effects.as_slice() else {
            panic!("expected a run")
        };
        assert_eq!(
            (label.as_str(), launch.program.to_str()),
            ("tests on fix", Some("bin/test"))
        );
        assert_eq!(launch.args, ["fix", "/src/api"]);
    }

    fn asked_needs(effects: &[Effect]) -> Vec<Need> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::CheckElsewhere(look) => Some(look.need),
                _ => None,
            })
            .collect()
    }

    fn after_action(key_char: char) -> Model {
        let mut m = model(&[]);
        with_actions(&mut m);
        update(&mut m, key(KeyCode::Char('x')));
        update(&mut m, key(KeyCode::Char(key_char)));
        m.preview_at = None;
        m
    }

    #[test]
    fn an_action_that_leaves_the_tui_running_is_followed_shortly_by_one_look_for_other_windows() {
        for action in ['s', 't'] {
            let mut m = after_action(action);
            let early = m
                .clock
                .after(ELSEWHERE_RECHECK_AFTER.saturating_sub(Duration::from_millis(1)));
            assert!(asked_needs(&tick_at(&mut m, early)).is_empty(), "not yet");
            let due = m.clock.after(ELSEWHERE_RECHECK_AFTER);
            assert_eq!(asked_needs(&tick_at(&mut m, due)), [Need::Refresh]);
            let after = m.clock.after(ELSEWHERE_RECHECK_AFTER * 2);
            assert!(
                asked_needs(&tick_at(&mut m, after)).is_empty(),
                "asked once"
            );
        }
    }

    #[test]
    fn the_look_after_an_action_waits_for_a_pane_that_is_checking_and_asks_once_it_settles() {
        let mut m = after_action('s');
        let due = m.clock.after(ELSEWHERE_RECHECK_AFTER);
        m.pane = Pane::Checking {
            name: name("fix"),
            then: Checked::Preview,
            until: due.mono() + Duration::from_secs(60),
        };
        assert!(asked_needs(&tick_at(&mut m, due)).is_empty(), "deferred");
        m.pane = Pane::Empty;
        let next = m.clock.after(Duration::from_millis(100));
        assert_eq!(asked_needs(&tick_at(&mut m, next)), [Need::Refresh]);
    }

    #[test]
    fn actions_needing_a_checkout_git_cannot_read_are_refused() {
        let mut m = model(&[]);
        with_actions(&mut m);
        m.track(&name("fix")).inspection = Some(Inspection {
            events: None,
            unreported: crate::model::Unreported::default(),
            at: m.clock.mono(),
            stacking: crate::model::Stacking::default(),
        });
        update(
            &mut m,
            Msg::Inspected {
                name: name("fix"),
                stacking: Stacking::default(),
                read: Err(Cause::message("not a git repository".into())),
                created: Ok(Vec::new()),
            },
        );
        update(&mut m, key(KeyCode::Char('x')));
        assert!(update(&mut m, key(KeyCode::Char('s'))).is_empty());
        assert!(
            m.status
                .as_ref()
                .is_some_and(|s| s.kind == StatusKind::Error && s.text.contains("no {path}"))
        );
    }

    #[test]
    fn without_actions_x_says_where_to_add_them() {
        let mut m = model(&[]);
        update(&mut m, key(KeyCode::Char('x')));
        assert!(matches!(m.overlay, Overlay::None));
        assert!(
            m.status
                .as_ref()
                .is_some_and(|s| s.text.contains("config.toml"))
        );
    }

    #[test]
    fn kill_is_only_offered_for_running_sessions() {
        let mut m = model(&[]);
        update(&mut m, key(KeyCode::Char('d')));
        assert!(
            matches!(&m.overlay, Overlay::Confirm(Confirm::Kill(r)) if r.name().as_str() == "fix")
        );
        update(&mut m, key(KeyCode::Esc));
        update(&mut m, key(KeyCode::Char('j')));
        update(&mut m, key(KeyCode::Char('j')));
        assert_eq!(selected(&m).as_deref(), Some("api"));
        update(&mut m, key(KeyCode::Char('d')));
        assert!(matches!(m.overlay, Overlay::None));
        assert!(
            m.status
                .as_ref()
                .is_some_and(|s| s.text == "api isn't running. D removes it")
        );
    }

    #[test]
    fn the_restored_selection_is_previewed_like_any_other() {
        let sessions = vec![
            SessionInfo {
                name: name("fix"),
                status: SessionStatus::Live {
                    cwd: Some("/w/api/fix".into()),
                },
                identity: Identity::Unidentified,
            },
            SessionInfo {
                name: name("web"),
                status: SessionStatus::Live {
                    cwd: Some("/src/web".into()),
                },
                identity: Identity::Unidentified,
            },
        ];
        let mut m = crate::fixtures::model("/elsewhere");
        m.view = crate::model::View::Focus;
        m.visibility = Visibility::All;
        m.follow = Some(Follow::Restored(name("web")));
        update(
            &mut m,
            Msg::Snapshot(Ok((snapshot(sessions, &[]), Vec::new()))),
        );
        assert_eq!(selected(&m).as_deref(), Some("web"));
        m.preview_at = m.preview_at.map(|_| m.clock.mono());
        let effects = tick(&mut m);
        assert_eq!(checked_sessions(&m, &effects), ["web"]);
        let effects = crate::fixtures::sighted(&mut m, &[]);
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::Attach { name, .. } if name.as_str() == "web"))
        );
        assert_eq!(
            crate::fixtures::attach_landings(&m, &effects),
            [Landing::Preview]
        );
    }

    #[test]
    fn starting_inside_an_agent_beats_the_restored_selection() {
        let sessions = vec![
            SessionInfo {
                name: name("fix"),
                status: SessionStatus::Live {
                    cwd: Some("/w/api/fix".into()),
                },
                identity: Identity::Unidentified,
            },
            SessionInfo {
                name: name("web"),
                status: SessionStatus::Live {
                    cwd: Some("/src/web".into()),
                },
                identity: Identity::Unidentified,
            },
        ];
        let mut m = crate::fixtures::model("/w/api/fix/src");
        m.view = crate::model::View::Focus;
        m.visibility = Visibility::All;
        m.follow = Some(Follow::Restored(name("web")));
        update(
            &mut m,
            Msg::Snapshot(Ok((snapshot(sessions, &[]), Vec::new()))),
        );
        assert_eq!(selected(&m).as_deref(), Some("fix"));
    }

    #[test]
    fn opening_under_active_filter_skips_hidden_exited_entries_for_first_live_agent() {
        let sessions = vec![
            SessionInfo {
                name: name("api"),
                status: SessionStatus::Exited {
                    cwd: Some("/src/api".into()),
                },
                identity: Identity::Unidentified,
            },
            SessionInfo {
                name: name("web"),
                status: SessionStatus::Live {
                    cwd: Some("/src/web".into()),
                },
                identity: Identity::Unidentified,
            },
        ];
        let mut m = crate::fixtures::model("/elsewhere");
        m.visibility = Visibility::Active;
        m.follow = Some(Follow::Restored(name("api")));
        update(
            &mut m,
            Msg::Snapshot(Ok((snapshot(sessions, &[]), Vec::new()))),
        );
        assert_eq!(selected(&m).as_deref(), Some("web"));

        // Starting inside an exited repo also skips it when an active agent exists.
        let sessions = vec![
            SessionInfo {
                name: name("api"),
                status: SessionStatus::Exited {
                    cwd: Some("/src/api".into()),
                },
                identity: Identity::Unidentified,
            },
            SessionInfo {
                name: name("web"),
                status: SessionStatus::Live {
                    cwd: Some("/src/web".into()),
                },
                identity: Identity::Unidentified,
            },
        ];
        let mut inside = crate::fixtures::model("/src/api");
        inside.visibility = Visibility::Active;
        update(
            &mut inside,
            Msg::Snapshot(Ok((snapshot(sessions, &[]), Vec::new()))),
        );
        assert_eq!(selected(&inside).as_deref(), Some("web"));
    }

    fn two_live() -> Model {
        let sessions = vec![
            SessionInfo {
                name: name("fix"),
                status: SessionStatus::Live {
                    cwd: Some("/w/api/fix".into()),
                },
                identity: Identity::Unidentified,
            },
            SessionInfo {
                name: name("web"),
                status: SessionStatus::Live {
                    cwd: Some("/src/web".into()),
                },
                identity: Identity::Unidentified,
            },
        ];
        let mut m = crate::fixtures::model("/elsewhere");
        m.view = crate::model::View::Focus;
        m.visibility = Visibility::All;
        update(
            &mut m,
            Msg::Snapshot(Ok((snapshot(sessions, &[]), Vec::new()))),
        );
        m
    }

    fn inspected(m: &mut Model) -> Vec<String> {
        let mut names: Vec<String> = tick(m)
            .into_iter()
            .filter_map(|e| match e {
                Effect::Inspect { name, .. } => Some(name.to_string()),
                _ => None,
            })
            .collect();
        names.sort();
        names
    }

    fn inspected_earlier(m: &mut Model, secs: u64) {
        for last in m.agents.values_mut().filter_map(|t| t.inspection.as_mut()) {
            last.at -= Duration::from_secs(secs);
        }
    }

    #[test]
    fn every_checkout_is_inspected_and_again_soon_after_its_agent_reports() {
        let mut m = two_live();
        let earlier = inspected_earlier;
        assert_eq!(inspected(&mut m), ["api", "fix", "idle", "web"]);
        assert_eq!(inspected(&mut m), [""; 0]);
        m.activities
            .get_or_insert_default()
            .insert(name("fix"), reported(agent_core::activity::State::Idle, 0));
        assert_eq!(
            inspected(&mut m),
            [""; 0],
            "not straight after the last read"
        );
        earlier(&mut m, 5);
        assert_eq!(inspected(&mut m), ["fix"]);
        earlier(&mut m, 31);
        assert_eq!(
            inspected(&mut m),
            ["api", "fix", "idle", "web"],
            "edits outside hooks are picked up"
        );
    }

    #[test]
    fn every_checkout_is_read_again_once_the_terminal_comes_back_from_a_program() {
        let mut m = two_live();
        assert_eq!(inspected(&mut m), ["api", "fix", "idle", "web"]);
        inspected_earlier(&mut m, 5);
        assert_eq!(inspected(&mut m), [""; 0], "nothing reported a change");
        terminal_returned(&mut m);
        assert_eq!(
            inspected(&mut m),
            ["api", "fix", "idle", "web"],
            "a program such as lazygit may have discarded files"
        );
        inspected_earlier(&mut m, 5);
        assert_eq!(inspected(&mut m), [""; 0], "once is enough");
    }

    #[test]
    fn selecting_an_agent_reads_its_checkout_again() {
        let mut m = two_live();
        m.set_cursor(Cursor::Entry(name("fix")));
        assert_eq!(inspected(&mut m), ["api", "fix", "idle", "web"]);
        m.set_cursor(Cursor::Entry(name("web")));
        assert_eq!(
            inspected(&mut m),
            [""; 0],
            "not straight after the last read"
        );
        inspected_earlier(&mut m, 5);
        assert_eq!(inspected(&mut m), ["web"]);
        assert_eq!(inspected(&mut m), [""; 0], "once per selection");
        m.set_cursor(Cursor::Entry(name("fix")));
        assert_eq!(inspected(&mut m), ["fix"]);
    }

    #[test]
    fn blocked_agents_come_before_finished_ones() {
        use agent_core::activity::State;
        let mut m = two_live();
        m.activities
            .get_or_insert_default()
            .insert(name("web"), reported(State::Done { summary: None }, 600));
        m.activities
            .get_or_insert_default()
            .insert(name("fix"), asking("rm?", 5));
        assert_eq!(
            m.needs_you(),
            [name("fix"), name("web")],
            "asking beats an older done"
        );
        assert_eq!(m.attention().title(), "◆1 ✓1 · agent");
    }

    #[test]
    fn an_agent_that_needs_you_stays_under_its_repo_in_the_agents_tab() {
        let mut m = two_live();
        update(&mut m, key(KeyCode::Char('[')));
        assert_eq!(m.view, View::Overview);
        let before = m.rows();
        update(
            &mut m,
            Msg::Activities(HashMap::from([(name("fix"), asking("rm?", 5))])),
        );
        assert_eq!(m.rows(), before, "no row moves when an agent needs you");
        assert!(
            m.rows().contains(&Row::Entry {
                name: name("fix"),
                place: crate::model::Placement::Nested,
            }),
            "{:?}",
            m.rows()
        );
    }

    #[test]
    fn the_selection_stays_on_an_agent_as_it_comes_to_need_you_and_stops() {
        use agent_core::activity::State;
        let mut m = two_live();
        update(&mut m, key(KeyCode::Char('[')));
        m.set_cursor(Cursor::Entry(name("fix")));
        update(
            &mut m,
            Msg::Activities(HashMap::from([(name("fix"), asking("rm?", 5))])),
        );
        assert_eq!(m.cursor(), Some(&Cursor::Entry(name("fix"))));
        assert_eq!(m.view, View::Overview);
        update(
            &mut m,
            Msg::Activities(HashMap::from([(name("fix"), reported(State::Idle, 0))])),
        );
        assert_eq!(m.cursor(), Some(&Cursor::Entry(name("fix"))));
        assert_eq!(m.view, View::Overview);
    }

    #[test]
    fn tab_cycles_needs_you_agents_repo_pinned_and_back() {
        use crate::model::Tab;
        let mut m = model(&["fix"]);
        m.view = View::Overview;
        update(&mut m, key(KeyCode::Char(']')));
        assert_eq!(m.view.tab(), Tab::Focus);
        update(&mut m, key(KeyCode::Char(']')));
        assert_eq!(m.view.tab(), Tab::Pinned);
        assert_eq!(
            m.cursor(),
            Some(&Cursor::Entry(name("fix"))),
            "the selected agent is pinned, so it stays selected"
        );
        update(&mut m, key(KeyCode::Char(']')));
        assert_eq!(m.view.tab(), Tab::NeedsYou);
        update(&mut m, key(KeyCode::Char(']')));
        assert_eq!(m.view.tab(), Tab::Overview);
        update(&mut m, key(KeyCode::Char('[')));
        assert_eq!(m.view.tab(), Tab::NeedsYou);
        update(&mut m, key(KeyCode::Char('[')));
        assert_eq!(m.view.tab(), Tab::Pinned);
        update(&mut m, key(KeyCode::Char('[')));
        assert_eq!(m.view.tab(), Tab::Focus);
        update(&mut m, key(KeyCode::Char('[')));
        assert_eq!(m.view.tab(), Tab::Overview);
    }

    #[test]
    fn a_new_model_starts_on_the_agents_tab() {
        let m = crate::fixtures::model("/");
        assert_eq!(m.view, View::Overview);
    }

    #[test]
    fn the_pinned_tab_lists_only_pins_whoever_needs_you() {
        let mut m = model(&["api"]);
        update(&mut m, key(KeyCode::Char(']')));
        let pin = Row::Entry {
            name: name("api"),
            place: crate::model::Placement::Pinned,
        };
        assert_eq!(m.rows(), vec![pin.clone()]);
        assert_eq!(
            m.cursor(),
            Some(&Cursor::Entry(name("api"))),
            "fix isn't listed here, so the first pin is selected"
        );
        update(
            &mut m,
            Msg::Activities(HashMap::from([(name("fix"), asking("rm?", 5))])),
        );
        assert_eq!(m.rows(), vec![pin]);
        assert_eq!(m.extent().rows, 1, "only the pins");
    }

    #[test]
    fn a_waiting_pin_stays_in_its_place_on_the_pinned_tab() {
        let mut m = model(&["fix"]);
        update(&mut m, key(KeyCode::Char(']')));
        update(
            &mut m,
            Msg::Activities(HashMap::from([(name("fix"), asking("rm?", 5))])),
        );
        assert_eq!(
            m.rows(),
            vec![Row::Entry {
                name: name("fix"),
                place: crate::model::Placement::Pinned,
            }]
        );
        assert_eq!(m.cursor(), Some(&Cursor::Entry(name("fix"))));
    }

    #[test]
    fn an_empty_pinned_tab_highlights_nothing_and_a_repo_pick_leaves_it() {
        let mut m = model(&[]);
        update(&mut m, key(KeyCode::Char(']')));
        assert_eq!(m.rows(), Vec::new());
        assert_eq!(m.cursor(), None, "no row to highlight");
        update(&mut m, key(KeyCode::Char('p')));
        assert!(matches!(m.overlay, Overlay::Picker(_)));
        for c in "api".chars() {
            update(&mut m, key(KeyCode::Char(c)));
        }
        update(&mut m, key(KeyCode::Enter));
        assert_eq!(m.view, View::Focus, "picking a repo leaves the pinned tab");
        assert_eq!(m.cursor(), Some(&Cursor::Entry(name("api"))));
    }

    #[test]
    fn the_pinned_tab_highlights_nothing_when_nothing_is_pinned_whoever_needs_you() {
        let mut m = model(&[]);
        update(
            &mut m,
            Msg::Activities(HashMap::from([(name("fix"), asking("rm?", 5))])),
        );
        m.set_cursor(Cursor::Entry(name("api")));
        update(&mut m, key(KeyCode::Char(']')));
        assert_eq!(m.view, View::Pinned);
        assert_eq!(m.cursor(), None);
    }

    /// What [0], [2] and [3] follow: the agent they show, the session in
    /// the pane and [3]'s files.
    fn following(m: &Model) -> (Option<String>, Option<String>, Vec<String>) {
        (
            m.selected_entry().map(|e| e.name().to_string()),
            m.pane.session().map(ToString::to_string),
            tree_labels(m),
        )
    }

    /// `fix` selected in the repo tab, shown in [0] with files in [3].
    fn showing_fix(pins: &[&str]) -> Model {
        let mut m = model(pins);
        m.changes_view = ChangesView::Flat;
        with_scopes(&mut m);
        m.set_cursor(Cursor::Entry(name("fix")));
        crate::fixtures::connect(&mut m, "fix", Mode::Nav);
        m
    }

    fn after_the_preview(m: &mut Model) {
        let due = m.clock.after(crate::model::PREVIEW_DEBOUNCE);
        tick_at(m, due);
    }

    #[test]
    fn an_empty_needs_you_tab_keeps_showing_the_agent_selected_before() {
        let mut m = showing_fix(&[]);
        let before = following(&m);
        assert_eq!(before.0.as_deref(), Some("fix"));
        assert_eq!(before.1.as_deref(), Some("fix"));
        assert!(!before.2.is_empty(), "[3] lists fix's files");
        update(&mut m, key(KeyCode::Char('[')));
        update(&mut m, key(KeyCode::Char('[')));
        after_the_preview(&mut m);
        assert_eq!(m.view.tab(), crate::model::Tab::NeedsYou);
        assert_eq!(m.rows(), Vec::new());
        assert_eq!(m.cursor(), None, "no row to highlight");
        assert_eq!(following(&m), before);
        update(&mut m, key(KeyCode::Char(']')));
        assert_eq!(m.cursor(), Some(&Cursor::Entry(name("fix"))));
    }

    #[test]
    fn an_empty_pinned_tab_keeps_showing_the_agent_selected_before() {
        let mut m = showing_fix(&[]);
        let before = following(&m);
        update(&mut m, key(KeyCode::Char(']')));
        after_the_preview(&mut m);
        assert_eq!(m.view, View::Pinned);
        assert_eq!(m.cursor(), None, "no row to highlight");
        assert_eq!(following(&m), before);
        let snapshot = m.snapshot().expect("loaded").clone();
        update(&mut m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
        assert_eq!(following(&m), before, "survives a refresh");
    }

    #[test]
    fn unpinning_the_last_pin_keeps_showing_it() {
        let mut m = showing_fix(&["fix"]);
        update(&mut m, key(KeyCode::Char(']')));
        assert_eq!(m.cursor(), Some(&Cursor::Entry(name("fix"))));
        let before = following(&m);
        update(
            &mut m,
            Msg::Snapshot(Ok((
                model(&[]).snapshot().expect("loaded").clone(),
                Vec::new(),
            ))),
        );
        after_the_preview(&mut m);
        assert_eq!(m.view, View::Pinned);
        assert_eq!(m.cursor(), None);
        assert_eq!(following(&m), before);
    }

    #[test]
    fn keys_act_on_the_agent_an_empty_tab_keeps_showing() {
        let mut m = showing_fix(&[]);
        update(&mut m, key(KeyCode::Char(']')));
        let effects = update(&mut m, key(KeyCode::Char('m')));
        assert!(matches!(
            effects.as_slice(),
            [Effect::Job(Job::Pin(pinned))] if pinned.as_str() == "fix"
        ));
        update(&mut m, key(KeyCode::Char('V')));
        assert!(m.marks().is_none(), "no card to put the mark on");
    }

    #[test]
    fn a_row_arriving_in_an_empty_needs_you_tab_waits_for_the_user_to_select_it() {
        let mut m = two_live();
        m.set_cursor(Cursor::Entry(name("web")));
        crate::fixtures::connect(&mut m, "web", Mode::Nav);
        update(&mut m, key(KeyCode::Char('[')));
        update(&mut m, key(KeyCode::Char('[')));
        let before = following(&m);
        assert_eq!(before.1.as_deref(), Some("web"));
        update(
            &mut m,
            Msg::Activities(HashMap::from([(name("fix"), asking("rm?", 5))])),
        );
        after_the_preview(&mut m);
        assert_eq!(inbox(&m), ["fix"]);
        assert_eq!(m.cursor(), None);
        assert_eq!(following(&m), before, "nothing moves on its own");
        update(&mut m, key(KeyCode::Char('j')));
        assert_eq!(m.cursor(), Some(&Cursor::Entry(name("fix"))));
        assert_eq!(
            m.selected_entry().map(|e| e.name().to_string()).as_deref(),
            Some("fix")
        );
    }

    #[test]
    fn selecting_an_agent_the_pinned_tab_lacks_moves_to_the_agents_tab() {
        let mut m = model(&["api"]);
        update(&mut m, key(KeyCode::Char(']')));
        m.set_cursor(Cursor::Entry(name("fix")));
        assert_eq!(m.view, View::Overview);
        assert_eq!(m.cursor(), Some(&Cursor::Entry(name("fix"))));
        assert!(m.items().contains(m.cursor().expect("selected")));
        let snapshot = m.snapshot().expect("loaded").clone();
        update(&mut m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
        assert_eq!(
            m.cursor(),
            Some(&Cursor::Entry(name("fix"))),
            "survives a refresh"
        );
    }

    #[test]
    fn an_unpinned_agent_being_seen_never_moves_the_user_off_the_pinned_tab() {
        use agent_core::activity::State;
        let mut m = model(&["api"]);
        update(
            &mut m,
            Msg::Activities(HashMap::from([(
                name("fix"),
                reported(State::Done { summary: None }, 30),
            )])),
        );
        update(&mut m, key(KeyCode::Char(']')));
        assert_eq!(m.view, View::Pinned);
        let hovered = m.cursor().cloned();
        update(
            &mut m,
            Msg::Activities(HashMap::from([(name("fix"), reported(State::Idle, 0))])),
        );
        tick(&mut m);
        assert_eq!(m.view, View::Pinned, "the tab is the user's to change");
        assert_eq!(m.cursor().cloned(), hovered, "and so is the cursor");
    }

    fn waiting_on_fix_and_web() -> Model {
        use agent_core::activity::State;
        let mut m = two_live();
        update(
            &mut m,
            Msg::Activities(HashMap::from([
                (name("fix"), asking("rm?", 5)),
                (name("web"), reported(State::Done { summary: None }, 600)),
            ])),
        );
        m
    }

    fn inbox(m: &Model) -> Vec<String> {
        m.rows()
            .iter()
            .map(|row| match row {
                Row::Entry {
                    name,
                    place: crate::model::Placement::Inbox,
                } => name.to_string(),
                other => panic!("not a Needs you row: {other:?}"),
            })
            .collect()
    }

    #[test]
    fn the_needs_you_tab_lists_who_needs_you_in_the_order_a_visits_them() {
        let mut m = waiting_on_fix_and_web();
        update(&mut m, key(KeyCode::Char('[')));
        update(&mut m, key(KeyCode::Char('[')));
        assert_eq!(m.view.tab(), crate::model::Tab::NeedsYou);
        assert_eq!(inbox(&m), ["fix", "web"]);
        assert_eq!(m.cursor(), Some(&Cursor::Entry(name("fix"))));
    }

    #[test]
    fn a_row_stays_put_in_the_needs_you_tab_when_its_agent_stops_needing_you() {
        use agent_core::activity::State;
        let mut m = waiting_on_fix_and_web();
        update(&mut m, key(KeyCode::Char('[')));
        update(&mut m, key(KeyCode::Char('[')));
        update(&mut m, key(KeyCode::Char('j')));
        assert_eq!(m.cursor(), Some(&Cursor::Entry(name("web"))));
        let mut seen = m.activities.clone().expect("reported");
        seen.insert(name("web"), reported(State::Idle, 0));
        seen.insert(name("fix"), reported(State::Idle, 0));
        update(&mut m, Msg::Activities(seen));
        tick(&mut m);
        assert_eq!(m.view.tab(), crate::model::Tab::NeedsYou);
        assert_eq!(inbox(&m), ["fix", "web"], "both keep their rows");
        assert_eq!(m.cursor(), Some(&Cursor::Entry(name("web"))));
        assert_eq!(m.needs_you(), Vec::<SessionName>::new());
    }

    #[test]
    fn an_agent_that_comes_to_need_you_in_the_needs_you_tab_is_added_at_the_bottom() {
        use agent_core::activity::State;
        let mut m = two_live();
        update(
            &mut m,
            Msg::Activities(HashMap::from([(
                name("web"),
                reported(State::Done { summary: None }, 600),
            )])),
        );
        update(&mut m, key(KeyCode::Char('[')));
        update(&mut m, key(KeyCode::Char('[')));
        assert_eq!(inbox(&m), ["web"]);
        let mut next = m.activities.clone().expect("reported");
        next.insert(name("fix"), asking("rm?", 5));
        update(&mut m, Msg::Activities(next));
        assert_eq!(
            inbox(&m),
            ["web", "fix"],
            "after the rows already there, though asking comes first in `a`'s order"
        );
        assert_eq!(
            m.cursor(),
            Some(&Cursor::Entry(name("web"))),
            "the cursor stays"
        );
    }

    #[test]
    fn leaving_the_needs_you_tab_and_coming_back_lists_it_afresh() {
        use agent_core::activity::State;
        let mut m = two_live();
        update(
            &mut m,
            Msg::Activities(HashMap::from([(
                name("web"),
                reported(State::Done { summary: None }, 600),
            )])),
        );
        update(&mut m, key(KeyCode::Char('[')));
        update(&mut m, key(KeyCode::Char('[')));
        let mut next = m.activities.clone().expect("reported");
        next.insert(name("fix"), asking("rm?", 5));
        update(&mut m, Msg::Activities(next.clone()));
        assert_eq!(inbox(&m), ["web", "fix"]);
        next.insert(name("web"), reported(State::Idle, 0));
        update(&mut m, Msg::Activities(next));
        assert_eq!(inbox(&m), ["web", "fix"]);
        update(&mut m, key(KeyCode::Char(']')));
        update(&mut m, key(KeyCode::Char('[')));
        assert_eq!(inbox(&m), ["fix"], "only who needs you now, in order");
    }

    #[test]
    fn a_lands_in_the_needs_you_tab_on_the_most_urgent_agent() {
        let mut m = waiting_on_fix_and_web();
        assert_eq!(m.view, View::Focus);
        update(&mut m, key(KeyCode::Char('a')));
        assert_eq!(m.view.tab(), crate::model::Tab::NeedsYou);
        assert_eq!(inbox(&m), ["fix", "web"]);
        assert_eq!(m.cursor(), Some(&Cursor::Entry(name("fix"))));
    }

    #[test]
    fn selecting_an_agent_the_needs_you_tab_lacks_moves_to_the_agents_tab() {
        let mut m = two_live();
        update(
            &mut m,
            Msg::Activities(HashMap::from([(name("fix"), asking("rm?", 5))])),
        );
        update(&mut m, key(KeyCode::Char('a')));
        assert_eq!(m.view.tab(), crate::model::Tab::NeedsYou);
        m.set_cursor(Cursor::Entry(name("web")));
        assert_eq!(m.view, View::Overview);
        assert_eq!(m.cursor(), Some(&Cursor::Entry(name("web"))));
    }

    #[test]
    fn a_full_tab_cycle_comes_back_to_the_agent_the_pinned_tab_lacked() {
        let mut m = model(&["api"]);
        assert_eq!(m.cursor(), Some(&Cursor::Entry(name("fix"))));
        update(&mut m, key(KeyCode::Char(']')));
        assert_eq!(m.cursor(), Some(&Cursor::Entry(name("api"))));
        update(&mut m, key(KeyCode::Char(']')));
        update(&mut m, key(KeyCode::Char(']')));
        update(&mut m, key(KeyCode::Char(']')));
        assert_eq!(m.view, View::Focus);
        assert_eq!(m.cursor(), Some(&Cursor::Entry(name("fix"))));

        update(&mut m, key(KeyCode::Char('[')));
        m.set_cursor(Cursor::Entry(name("api")));
        update(&mut m, key(KeyCode::Char(']')));
        update(&mut m, key(KeyCode::Char(']')));
        assert_eq!(
            m.cursor(),
            Some(&Cursor::Entry(name("api"))),
            "moving on the pinned tab is kept"
        );
    }

    #[test]
    fn the_pinned_tab_opens_on_its_first_pin() {
        let mut m = model(&["web"]);
        update(
            &mut m,
            Msg::Activities(HashMap::from([(name("fix"), asking("rm?", 5))])),
        );
        m.set_cursor(Cursor::Entry(name("idle")));
        update(&mut m, key(KeyCode::Char(']')));
        assert_eq!(m.view, View::Pinned);
        assert_eq!(m.cursor(), Some(&Cursor::Entry(name("web"))));
    }

    fn snapshot_with_tools(with_tools: bool) -> agent_core::model::Snapshot {
        let mut repos = vec![
            (
                root("/src/api"),
                RepoWorktrees {
                    main: wt("/src/api"),
                    linked: vec![wt("/w/api/fix"), wt("/w/api/idle")],
                },
            ),
            (
                root("/src/web"),
                RepoWorktrees {
                    main: wt("/src/web"),
                    linked: Vec::new(),
                },
            ),
        ];
        if with_tools {
            repos.push((
                root("/src/tools"),
                RepoWorktrees {
                    main: wt("/src/tools"),
                    linked: Vec::new(),
                },
            ));
        }
        let obs = Observation {
            sessions: agent_core::testing::standing(vec![SessionInfo {
                name: name("fix"),
                status: SessionStatus::Live {
                    cwd: Some("/w/api/fix".into()),
                },
                identity: Identity::Unidentified,
            }]),
            repos,
            ..Observation::default()
        };
        let pins = [name("api")];
        assemble(
            &obs,
            &Layout::new("/w".into()).expect("absolute"),
            &pins,
            agent_core::testing::NAME_LIMIT,
        )
        .0
    }

    #[test]
    fn a_displaced_agent_that_has_gone_does_not_drag_the_selection() {
        let mut m = crate::fixtures::model("/w/api/fix/src");
        m.view = crate::model::View::Focus;
        m.visibility = Visibility::All;
        update(
            &mut m,
            Msg::Snapshot(Ok((snapshot_with_tools(true), Vec::new()))),
        );
        update(
            &mut m,
            Msg::Activities(HashMap::from([(name("fix"), asking("rm?", 5))])),
        );
        m.set_cursor(Cursor::Entry(name("tools")));
        update(&mut m, key(KeyCode::Char(']')));
        let pin = Cursor::Entry(name("api"));
        assert_eq!(
            m.cursor(),
            Some(&pin),
            "tools isn't pinned, so the first pin"
        );
        update(
            &mut m,
            Msg::Snapshot(Ok((snapshot_with_tools(false), Vec::new()))),
        );
        assert_eq!(m.cursor(), Some(&pin));
        update(&mut m, key(KeyCode::Char(']')));
        update(&mut m, key(KeyCode::Char(']')));
        update(&mut m, key(KeyCode::Char(']')));
        assert_eq!(m.view, View::Focus);
        assert_eq!(m.cursor(), Some(&pin), "the gone agent is forgotten");
    }

    #[test]
    fn a_goes_to_the_most_urgent_agent_and_says_when_nothing_waits() {
        use agent_core::activity::State;
        let mut m = two_live();
        update(&mut m, key(KeyCode::Char('a')));
        assert!(
            m.status
                .as_ref()
                .is_some_and(|s| s.text == "Nothing needs you")
        );
        m.activities.get_or_insert_default().insert(
            name("web"),
            reported(
                State::Failed {
                    reason: "rate limit".into(),
                },
                30,
            ),
        );
        let effects = update(&mut m, key(KeyCode::Char('a')));
        assert_eq!(checked_sessions(&m, &effects), ["web"]);
        let effects = crate::fixtures::sighted(&mut m, &[]);
        assert!(
            matches!(effects.as_slice(), [Effect::Attach { name, .. }] if name.as_str() == "web")
        );
        assert_eq!(
            crate::fixtures::attach_landings(&m, &effects),
            [Landing::Preview]
        );
    }

    #[test]
    fn a_long_activity_finishing_elsewhere_rings_once() {
        use agent_core::activity::State;
        let mut m = two_live();
        m.activities.get_or_insert_default().insert(
            name("fix"),
            reported(State::Working { tools: Vec::new() }, 120),
        );
        let mut next = m.activities.clone().unwrap_or_default();
        next.insert(name("fix"), reported(State::Done { summary: None }, 0));
        update(&mut m, Msg::Activities(next.clone()));
        assert!(tick(&mut m).iter().any(|e| matches!(e, Effect::Bell)));
        update(&mut m, Msg::Activities(next));
        assert!(
            !tick(&mut m).iter().any(|e| matches!(e, Effect::Bell)),
            "already done"
        );
    }

    fn filtered(pins: &[&str]) -> Model {
        let mut m = model(pins);
        m.visibility = Visibility::Active;
        m.revalidate();
        m
    }

    fn listed(m: &Model) -> Vec<String> {
        m.rows()
            .iter()
            .map(|row| match row {
                Row::Entry { name, .. } => name.to_string(),
                Row::Repo { key, .. } => format!(
                    "repo {}",
                    key.root()
                        .map_or(String::new(), |r| r.path().display().to_string())
                ),
            })
            .collect()
    }

    #[test]
    fn only_checkouts_with_a_session_are_listed_until_dot_shows_the_rest() {
        let mut m = filtered(&[]);
        assert_eq!(
            listed(&m),
            ["fix"],
            "the exited main and the idle worktree are hidden"
        );
        assert_eq!(m.hidden(), 2, "api and idle: what `.` adds to this tab");
        update(&mut m, key(KeyCode::Char('j')));
        assert_eq!(
            selected(&m).as_deref(),
            Some("fix"),
            "nothing else to move to"
        );

        update(&mut m, key(KeyCode::Char('.')));
        assert_eq!(listed(&m), ["api", "fix", "idle"]);
        assert_eq!(m.hidden(), 0);
        update(&mut m, key(KeyCode::Char('.')));
        assert_eq!(listed(&m), ["fix"]);
    }

    #[test]
    fn the_selection_stays_listed_until_it_moves_on() {
        let mut m = filtered(&[]);
        m.set_cursor(Cursor::Entry(name("idle")));
        assert_eq!(listed(&m), ["fix", "idle"]);
        assert_eq!(m.hidden(), 1, "api; the selected idle is listed");
        update(&mut m, key(KeyCode::Char('j')));
        assert_eq!(selected(&m).as_deref(), Some("fix"));
        assert_eq!(
            listed(&m),
            ["fix"],
            "it goes once something else is selected"
        );
    }

    #[test]
    fn overview_drops_repos_with_nothing_listed_and_the_pinned_tab_keeps_every_pin() {
        let mut m = filtered(&["web"]);
        update(&mut m, key(KeyCode::Char('[')));
        assert_eq!(m.view, View::Overview);
        assert_eq!(listed(&m), ["repo /src/api", "fix"], "web has no session");
        m.show_view(crate::model::Tab::Pinned);
        assert_eq!(listed(&m), ["web"], "pins show whatever their state");
        assert_eq!(m.hidden(), 0, "the filter doesn't apply here");
    }

    /// Agents with `web`'s main checkout live beside an idle `demo`, and
    /// `api`'s idle beside a live `fix`.
    fn beside_hidden_checkouts() -> Model {
        web_and_api(vec![
            crate::fixtures::live("web", "/src/web"),
            crate::fixtures::live("fix", "/w/api/fix"),
        ])
    }

    fn web_and_api(sessions: Vec<agent_core::ports::SessionInfo>) -> Model {
        let observation = Observation {
            sessions: agent_core::testing::standing(sessions),
            repos: [("/src/web", "/w/web/demo"), ("/src/api", "/w/api/fix")]
                .map(|(main, linked)| {
                    (
                        RepoRoot::new(main.into()).expect("absolute"),
                        RepoWorktrees {
                            main: wt(main),
                            linked: vec![wt(linked)],
                        },
                    )
                })
                .into(),
            ..Observation::default()
        };
        let snapshot = assemble(
            &observation,
            &Layout::new("/w".into()).expect("absolute"),
            &[],
            agent_core::testing::NAME_LIMIT,
        )
        .0;
        let mut m = crate::fixtures::model("/elsewhere");
        m.view = View::Overview;
        m.visibility = Visibility::Active;
        crate::update::resized(&mut m, ratatui::layout::Rect::new(0, 0, 120, 40));
        update(&mut m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
        m.set_cursor(Cursor::Entry(name("web")));
        m
    }

    #[test]
    fn a_main_checkout_listed_alone_has_no_repo_row_until_dot_lists_the_rest() {
        let mut m = beside_hidden_checkouts();
        let folded = ["repo /src/api", "fix", "web"];
        assert_eq!(listed(&m), folded, "an agent alone keeps its repo row");
        assert_eq!(m.extent().rows, folded.len());
        update(&mut m, key(KeyCode::Char('.')));
        assert_eq!(
            listed(&m),
            [
                "repo /src/api",
                "api",
                "fix",
                "repo /src/web",
                "web",
                "demo"
            ]
        );
        update(&mut m, key(KeyCode::Char('.')));
        assert_eq!(listed(&m), folded);
    }

    #[test]
    fn a_repo_row_stays_while_the_cursor_is_on_it() {
        let mut m = beside_hidden_checkouts();
        update(&mut m, key(KeyCode::Char('.')));
        update(&mut m, key(KeyCode::Char('k')));
        let on = m.cursor().cloned();
        assert!(matches!(on, Some(Cursor::Repo(_))), "{on:?}");
        update(&mut m, key(KeyCode::Char('.')));
        assert_eq!(m.cursor(), on.as_ref());
        assert_eq!(listed(&m), ["repo /src/api", "fix", "repo /src/web", "web"]);
        update(&mut m, key(KeyCode::Char('j')));
        assert_eq!(selected(&m).as_deref(), Some("web"));
        assert_eq!(listed(&m), ["repo /src/api", "fix", "web"]);
    }

    #[test]
    fn repo_jumps_skip_repos_with_nothing_running() {
        let mut m = filtered(&[]);
        update(&mut m, key(KeyCode::Char('}')));
        assert_eq!(selected(&m).as_deref(), Some("fix"));
        update(&mut m, key(KeyCode::Char('.')));
        update(&mut m, key(KeyCode::Char('}')));
        assert_eq!(selected(&m).as_deref(), Some("web"));
    }

    #[test]
    fn switching_to_an_agent_the_pinned_tab_doesnt_list_goes_to_agents() {
        let mut m = filtered(&["web"]);
        m.view = View::Pinned;
        m.set_cursor(Cursor::Entry(name("web")));
        update(&mut m, key(KeyCode::Char(' ')));
        for c in "fix".chars() {
            update(&mut m, key(KeyCode::Char(c)));
        }
        update(&mut m, key(KeyCode::Enter));
        assert_ne!(m.view, View::Pinned);
    }

    #[test]
    fn the_switcher_still_finds_hidden_checkouts_and_selecting_one_lists_it() {
        let mut m = filtered(&[]);
        let found = switcher_names(&m, "web");
        assert_eq!(found, [name("web")]);
        assert!(switcher_names(&m, "idle").contains(&name("idle")));
        m.set_cursor(Cursor::Entry(name("web")));
        assert_eq!(selected(&m).as_deref(), Some("web"));
        assert_eq!(listed(&m), ["web"]);
    }

    fn delegating() -> Model {
        let mut m = crate::fixtures::fleet(10);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        m
    }

    fn reads(effects: Vec<Effect>) -> Vec<String> {
        effects
            .into_iter()
            .filter_map(|e| match e {
                Effect::ReadSubagent { id, workdir, .. } => {
                    Some(format!("{id:?} {}", workdir.display()))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn focusing_the_activity_puts_a_cursor_on_its_rows_and_reads_the_subagent_it_is_on() {
        let mut m = delegating();
        assert_eq!(m.subagent_rows().len(), 3);
        assert!(
            reads(tick(&mut m)).is_empty(),
            "nothing is read while [2] is unfocused"
        );

        update(&mut m, key(KeyCode::Char('2')));
        assert_eq!(m.row_at(), 0, "the activity row first");
        assert!(
            reads(tick(&mut m)).is_empty(),
            "the activity needs no transcript"
        );
        update(&mut m, key(KeyCode::Char('j')));
        assert_eq!(
            reads(tick(&mut m)),
            ["AgentId(\"s2\") /w/helpcentre0/obs-layout-4"],
            "the oldest first, as the tree lists them"
        );
        assert!(reads(tick(&mut m)).is_empty(), "once");

        update(&mut m, key(KeyCode::Char('j')));
        assert_eq!(m.row_at(), 2);
        assert_eq!(
            reads(tick(&mut m)).len(),
            1,
            "the newly selected one is read at once"
        );
        update(&mut m, key(KeyCode::Char('G')));
        assert_eq!(m.row_at(), 3);
        update(&mut m, key(KeyCode::Char('j')));
        assert_eq!(m.row_at(), 3, "stops at the end");
        update(&mut m, key(KeyCode::Char('g')));
        assert_eq!(m.row_at(), 0);
        update(&mut m, key(KeyCode::Char('k')));
        assert_eq!(m.row_at(), 0);
        assert_eq!(
            m.panel,
            Panel::activity(),
            "j moves the cursor, not a scroll"
        );
    }

    #[test]
    fn g_and_k_walk_the_commands_below_the_subagents_and_enter_opens_one_and_esc_returns_to_its_row()
     {
        let mut m = delegating();
        crate::fixtures::run_commands(
            &mut m,
            "obs-layout-4",
            &[
                crate::fixtures::listed("c1", "cargo test"),
                crate::fixtures::listed("c2", "bin/rails s"),
            ],
            Duration::from_mins(4),
        );
        update(&mut m, key(KeyCode::Char('2')));
        update(&mut m, key(KeyCode::Char('G')));
        assert_eq!(m.row_at(), 5, "the activity, three subagents, two commands");
        assert!(
            reads(tick(&mut m)).is_empty(),
            "a command has no transcript to read"
        );
        update(&mut m, key(KeyCode::Char('k')));
        assert!(matches!(
            m.hover(),
            Some(crate::document::Hover::Command(_, ref id)) if id.as_str() == "c1"
        ));
        update(&mut m, key(KeyCode::Enter));
        assert!(m.main_focused());
        assert!(matches!(
            m.hover(),
            Some(crate::document::Hover::Command(..))
        ));
        update(&mut m, key(KeyCode::Esc));
        assert!(!m.main_focused());
        assert_eq!(m.row_at(), 4, "back on the command it opened");
    }

    #[test]
    fn the_cursor_row_lives_in_the_panel_and_goes_when_the_panel_is_left_and_refocused() {
        let mut m = delegating();
        update(&mut m, key(KeyCode::Char('2')));
        assert_eq!(m.panel, Panel::activity());
        update(&mut m, key(KeyCode::Char('j')));
        let Panel::Agent {
            row: ActivityRow::Subagent { by, id },
            ..
        } = m.panel.clone()
        else {
            panic!("the cursor is on a subagent: {:?}", m.panel);
        };
        assert_eq!(by, name("obs-layout-4"));
        assert!(
            m.watched(&(by.clone(), id.clone()))
                .and_then(|w| w.held.as_ref())
                .is_some_and(|s| !s.is_finished()),
            "remembered as listed"
        );

        update(&mut m, key(KeyCode::Enter));
        assert!(m.main_focused());
        assert_eq!(
            m.panel.activity_row().and_then(|row| match row {
                ActivityRow::Subagent { id, .. } => Some(id.clone()),
                ActivityRow::Main | ActivityRow::Command { .. } => None,
            }),
            Some(id),
            "the cursor stays on its row while [0] has the keys"
        );

        update(&mut m, key(KeyCode::Esc));
        update(&mut m, key(KeyCode::Esc));
        assert_eq!(m.panel, Panel::Agents);
        assert_eq!(m.panel.activity_row(), None);
        update(&mut m, key(KeyCode::Char('2')));
        assert_eq!(
            m.panel,
            Panel::activity(),
            "refocusing starts on the activity"
        );
    }

    #[test]
    fn a_held_row_is_marked_finished_once_its_agent_stops_listing_it() {
        let mut m = delegating();
        update(&mut m, key(KeyCode::Char('2')));
        update(&mut m, key(KeyCode::Char('j')));
        let (agent, id) = m.subagent_selected().expect("a subagent is selected");
        let mut cleared = m.activities.clone().expect("reported");
        cleared
            .get_mut(&agent)
            .expect("has activity")
            .subagents
            .remove(&id);
        update(&mut m, Msg::Activities(cleared));
        let Some(ActivityRow::Subagent { by, id }) = m.panel.activity_row() else {
            panic!("the cursor stays on the row");
        };
        assert!(
            m.watched(&(by.clone(), id.clone()))
                .and_then(|w| w.held.as_ref())
                .is_some_and(agent_core::activity::Subagent::is_finished),
            "nothing will say it finished afterwards"
        );

        m.set_cursor(Cursor::Entry(name("auth-refresh-2")));
        assert_eq!(
            m.panel.activity_row(),
            None,
            "another selection drops the row"
        );
        assert_eq!(m.subagent_rows().len(), 0);
    }

    #[test]
    fn a_result_for_an_agent_that_was_never_asked_about_is_dropped() {
        let mut m = crate::fixtures::fleet(10);
        let facts = m.facts(&name("obs-layout-4")).expect("read").clone();
        let stranger = name("removed-agent");
        update(
            &mut m,
            Msg::Inspected {
                name: stranger.clone(),
                stacking: Stacking::default(),
                read: Ok(Inspected::of(facts)),
                created: Ok(Vec::new()),
            },
        );
        assert!(m.tracked(&stranger).is_none());
    }

    #[test]
    fn a_subagent_under_the_cursor_stays_listed_after_a_prompt_clears_it_until_the_cursor_leaves() {
        let mut m = delegating();
        update(&mut m, key(KeyCode::Char('2')));
        update(&mut m, key(KeyCode::Char('j')));
        let (agent, id) = m.subagent_selected().expect("a subagent is selected");
        assert_eq!(reads(tick(&mut m)).len(), 1);

        let mut cleared = m.activities.clone().expect("reported");
        cleared
            .get_mut(&agent)
            .expect("has activity")
            .subagents
            .remove(&id);
        update(&mut m, Msg::Activities(cleared));
        assert_eq!(m.subagent_rows().len(), 3, "the hovered row stays");
        assert_eq!(m.subagent_selected(), Some((agent.clone(), id.clone())));
        assert!(m.watched(&(agent.clone(), id.clone())).is_some());
        assert!(matches!(
            m.hover(),
            Some(crate::document::Hover::Subagent(_, ref held)) if *held == id
        ));

        update(&mut m, key(KeyCode::Char('j')));
        assert_eq!(m.subagent_rows().len(), 2, "gone once the cursor moved on");
        assert!(
            matches!(m.panel.activity_row(), Some(ActivityRow::Subagent { id: held, .. }) if *held != id)
        );
        assert!(m.watched(&(agent, id)).is_none());
    }

    #[test]
    fn a_subagent_is_read_again_soon_after_its_agent_reports_but_not_every_tick() {
        let mut m = delegating();
        update(&mut m, key(KeyCode::Char('2')));
        update(&mut m, key(KeyCode::Char('j')));
        assert_eq!(reads(tick(&mut m)).len(), 1);
        let (name, id) = m.subagent_selected().expect("a subagent is selected");

        let mut more = m.activities.clone().expect("reported");
        more.get_mut(&name).expect("has activity").events += 1;
        update(&mut m, Msg::Activities(more));
        assert!(
            reads(tick(&mut m)).is_empty(),
            "within the refresh interval"
        );
        for read in m
            .agents
            .values_mut()
            .flat_map(|t| t.subagents.values_mut())
            .filter_map(|w| w.watch.read.as_mut())
        {
            read.at -= LOG_REFRESH;
        }
        assert_eq!(reads(tick(&mut m)).len(), 1, "after it");

        let detail = agent_core::ports::Log {
            prompt: Some("do it".into()),
            ..crate::log::fixtures::detail(Vec::new())
        };
        update(
            &mut m,
            Msg::Subagent {
                name: name.clone(),
                id: id.clone(),
                detail: Ok(Some(detail.clone())),
            },
        );
        assert_eq!(
            m.watched(&(name.clone(), id.clone()))
                .and_then(|w| w.watch.log.as_ref()),
            Some(&Ok(Some(detail.clone())))
        );

        let mut gone = m.activities.clone().expect("reported");
        gone.get_mut(&name).expect("has activity").subagents.clear();
        update(&mut m, Msg::Activities(gone));
        update(&mut m, key(KeyCode::Char('g')));
        assert_eq!(m.watching(), 0);
        update(
            &mut m,
            Msg::Subagent {
                name,
                id,
                detail: Ok(Some(detail)),
            },
        );
        assert!(
            m.watching() == 0,
            "a late answer for an unwatched subagent is dropped"
        );
    }

    #[test]
    fn with_only_an_activity_there_is_one_row_and_zero_or_enter_open_its_document() {
        let mut m = crate::fixtures::fleet(10);
        m.set_cursor(Cursor::Entry(name("rate-limit-1")));
        update(&mut m, key(KeyCode::Char('2')));
        update(&mut m, key(KeyCode::Char('j')));
        assert_eq!(m.row_at(), 0, "nowhere to go");
        assert!(matches!(
            m.hover(),
            Some(crate::document::Hover::Activity(_))
        ));
        assert_eq!(reads(tick(&mut m)), [""; 0]);
        update(&mut m, key(KeyCode::Enter));
        assert!(m.main_focused());
    }

    #[test]
    fn j_and_k_in_the_activity_pick_what_zero_opens() {
        let mut m = delegating();
        update(&mut m, key(KeyCode::Char('2')));
        assert!(matches!(
            m.hover(),
            Some(crate::document::Hover::Activity(_))
        ));
        update(&mut m, key(KeyCode::Char('j')));
        assert!(matches!(
            m.hover(),
            Some(crate::document::Hover::Subagent(..))
        ));
        update(&mut m, key(KeyCode::Char('J')));
        assert_eq!(m.docs.scroll, 2, "J scrolls [0] from [2] too");
        update(&mut m, key(KeyCode::Char('0')));
        assert!(m.main_focused());
        update(&mut m, key(KeyCode::Esc));
        assert!(matches!(m.panel, Panel::Agent { .. }), "back to [2]");
    }

    #[test]
    fn an_agent_with_no_report_has_no_activity_to_focus() {
        let mut m = crate::fixtures::fleet(10);
        m.set_cursor(Cursor::Entry(name("payroll-fix-11")));
        let live_without_report = m
            .selected_entry()
            .is_some_and(|e| m.activity(e.name()).is_none());
        if live_without_report {
            update(&mut m, key(KeyCode::Char('2')));
            assert_eq!(m.panel, Panel::Agents);
            assert!(
                m.status
                    .as_ref()
                    .is_some_and(|s| s.text.contains("no activity recorded"))
            );
        }
    }

    fn diff_reads(effects: Vec<Effect>) -> Vec<String> {
        effects
            .into_iter()
            .filter_map(|e| match e {
                Effect::ReadDocument {
                    key: Key::Diff(key),
                    checkout,
                    ..
                } => Some(format!(
                    "{} {}",
                    key.change.path.display(),
                    checkout.path().display()
                )),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_diff_under_the_changes_cursor_is_read_once_the_cursor_rests_and_scrolls_with_j_k_and_ctrl_d()
     {
        let mut m = crate::fixtures::fleet(10);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        assert_eq!(diff_reads(tick(&mut m)), [""; 0], "[3] isn't focused");
        update(&mut m, key(KeyCode::Char('3')));
        assert_eq!(crate::fixtures::on_changes_row(&m), Some(0));
        assert_eq!(
            diff_reads(tick(&mut m)),
            [""; 0],
            "the cursor hasn't rested"
        );
        let almost = m
            .clock
            .after(crate::document::REST.saturating_sub(Duration::from_millis(1)));
        assert_eq!(diff_reads(tick_at(&mut m, almost)), [""; 0], "not quite");
        let rested = m.clock.after(Duration::from_millis(1));
        assert_eq!(
            diff_reads(tick_at(&mut m, rested)),
            ["src/triage/flow.ts /w/helpcentre0/obs-layout-4"]
        );
        assert_eq!(diff_reads(tick(&mut m)), [""; 0], "asked once");

        paged(&mut m, 10);
        update(&mut m, key(KeyCode::Char('J')));
        assert_eq!(m.docs.scroll, 2);
        update(&mut m, key(KeyCode::Char('K')));
        update(&mut m, key(KeyCode::Char('K')));
        assert_eq!(m.docs.scroll, 0);
        update(&mut m, key_with(KeyCode::Char('d'), KeyModifiers::CONTROL));
        assert_eq!(m.docs.scroll, 5, "half a page of [0], not of the list");
        assert_eq!(crate::fixtures::on_changes_row(&m), Some(0));
        update(&mut m, key_with(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(m.docs.scroll, 0);

        update(&mut m, key(KeyCode::Char('j')));
        m.settle();
        assert_eq!(m.docs.scroll, 0, "another file starts at the top");
    }

    #[test]
    fn j_and_k_keep_moving_the_list_and_scroll_nothing_from_the_list() {
        let mut m = crate::fixtures::fleet(10);
        paged(&mut m, 10);
        update(&mut m, key(KeyCode::Char('J')));
        assert_eq!(m.docs.scroll, 0, "the terminal doesn't scroll from NAV");
    }

    #[test]
    fn a_session_whose_worktree_is_gone_asks_for_no_document() {
        let mut m = on_changes("obs-layout-4");
        let observation = agent_core::discover::Observation {
            sessions: agent_core::testing::standing(vec![crate::fixtures::live(
                "obs-layout-4",
                "/w/helpcentre0/obs-layout-4",
            )]),
            repos: Vec::new(),
            ..Observation::default()
        };
        let layout = agent_core::paths::Layout::new("/w".into()).expect("absolute");
        let (snapshot, _) = agent_core::discover::assemble(
            &observation,
            &layout,
            &[],
            agent_core::testing::NAME_LIMIT,
        );
        update(&mut m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
        let entry = m.selected_entry().expect("still listed");
        assert!(matches!(
            entry.kind(),
            agent_core::model::EntryKind::Orphan { .. }
        ));
        assert!(m.facts(entry.name()).is_some(), "facts read before it went");
        let rested = m.clock.after(crate::document::REST);
        assert_eq!(diff_reads(tick_at(&mut m, rested)), [""; 0]);
    }

    fn on_changes(name_of: &str) -> Model {
        let mut m = crate::fixtures::fleet(10);
        m.set_cursor(Cursor::Entry(name(name_of)));
        update(&mut m, key(KeyCode::Char('3')));
        paged(&mut m, 10);
        m
    }

    fn edits(effects: &[Effect]) -> usize {
        effects
            .iter()
            .filter(|e| matches!(e, Effect::Edit(_)))
            .count()
    }

    #[test]
    fn enter_in_changes_focuses_the_document_and_escape_goes_back_one_level_at_a_time() {
        let mut m = on_changes("obs-layout-4");
        assert!(!m.main_focused());
        let effects = update(&mut m, key(KeyCode::Enter));
        assert_eq!(edits(&effects), 0, "enter no longer opens the editor");
        assert!(m.main_focused());

        update(&mut m, key(KeyCode::Char('j')));
        update(&mut m, key(KeyCode::Char('j')));
        assert_eq!(
            m.docs.scroll, 2,
            "j scrolls the document, not the file list"
        );
        assert!(matches!(m.panel.list(), Listed::Changes));
        update(&mut m, key(KeyCode::Char('G')));
        assert_eq!(m.docs.scroll, usize::MAX);
        update(&mut m, key(KeyCode::Char('g')));
        assert_eq!(m.docs.scroll, 0);
        update(&mut m, key(KeyCode::PageDown));
        assert_eq!(m.docs.scroll, 10, "a page of [0]");

        update(&mut m, key(KeyCode::Esc));
        assert!(!m.main_focused());
        assert_eq!(crate::fixtures::on_changes_row(&m), Some(0), "back to [3]");
        update(&mut m, key(KeyCode::Char('j')));
        assert_eq!(
            crate::fixtures::on_changes_row(&m),
            Some(1),
            "j moves the files again"
        );
        update(&mut m, key(KeyCode::Esc));
        assert_eq!(m.panel, Panel::Agents, "then to [1]");
    }

    #[test]
    fn zero_focuses_the_document_from_changes_and_one_gives_the_terminal_back() {
        let mut m = on_changes("obs-layout-4");
        update(&mut m, key(KeyCode::Char('0')));
        assert!(m.main_focused());
        update(&mut m, key(KeyCode::Char('0')));
        assert!(m.main_focused(), "nothing more to focus");
        update(&mut m, key(KeyCode::Char('1')));
        assert!(!m.main_focused());
        assert_eq!(m.panel, Panel::Agents);
        assert!(m.terminal_visible());

        let mut m = on_changes("obs-layout-4");
        update(&mut m, key(KeyCode::Enter));
        update(&mut m, key(KeyCode::Char('3')));
        assert!(!m.main_focused(), "choosing a panel leaves the document");
        assert!(matches!(m.panel, Panel::Changes));
    }

    #[test]
    fn e_still_opens_the_file_from_changes_and_from_its_document() {
        let mut m = on_changes("obs-layout-4");
        assert_eq!(edits(&update(&mut m, key(KeyCode::Char('e')))), 1);
        update(&mut m, key(KeyCode::Enter));
        assert_eq!(edits(&update(&mut m, key(KeyCode::Char('e')))), 1);
    }

    #[test]
    fn i_types_to_the_selected_agent_from_anywhere_and_keeps_the_place_it_left() {
        let mut m = on_changes("obs-layout-4");
        update(&mut m, key(KeyCode::Enter));
        let effects = update(&mut m, key(KeyCode::Char('i')));
        assert_eq!(checked_sessions(&m, &effects), ["obs-layout-4"]);
        let effects = crate::fixtures::sighted(&mut m, &[]);
        assert_eq!(
            crate::fixtures::attach_landings(&m, &effects),
            [Landing::Enter {
                from: crate::model::Seat::Document
            }],
            "i goes to AGENT on the selected agent"
        );
        assert!(
            m.main_focused(),
            "and the diff is where escape from AGENT returns to"
        );

        let mut m = crate::fixtures::fleet(10);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        let effects = update(&mut m, key(KeyCode::Char('0')));
        assert_eq!(checked_sessions(&m, &effects), ["obs-layout-4"]);
        let effects = crate::fixtures::sighted(&mut m, &[]);
        assert!(
            effects.iter().any(|e| matches!(e, Effect::Attach { .. })),
            "0 in [1] is AGENT"
        );
    }

    #[test]
    fn an_agents_terminal_counts_as_in_the_pane_only_while_it_shows() {
        let mut m = crate::fixtures::fleet(10);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        m.pane = Pane::Connecting {
            name: name("obs-layout-4"),
            ticket: m.ticket(),
            landing: Landing::Preview,
        };
        assert_eq!(m.visible_session(), Some(&name("obs-layout-4")));
        update(&mut m, key(KeyCode::Char('3')));
        assert_eq!(m.visible_session(), None, "its diff is on screen instead");
    }

    #[test]
    fn the_branches_tab_reads_the_branch_and_drills_into_files() {
        let mut m = crate::fixtures::fleet(10);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        update(&mut m, key(KeyCode::Char('3')));
        assert!(matches!(m.hover(), Some(crate::document::Hover::Diff(_))));
        update(&mut m, key(KeyCode::Char(']')));
        assert_eq!(m.place().tab(), ChangesTab::Branches);
        assert!(matches!(m.hover(), Some(crate::document::Hover::Branch(_))));
        assert_eq!(
            tick(&mut m)
                .iter()
                .filter(|e| matches!(e, Effect::ReadDocument { .. }))
                .count(),
            0
        );
        let rested = m.clock.after(crate::document::REST);
        let asked: Vec<_> = tick_at(&mut m, rested)
            .into_iter()
            .filter(|e| {
                matches!(
                    e,
                    Effect::ReadDocument {
                        key: Key::Branch(_),
                        ..
                    }
                )
            })
            .collect();
        assert_eq!(asked.len(), 1, "the branch log is read like a diff");

        update(&mut m, key(KeyCode::Enter));
        assert!(
            m.place().drill().is_some(),
            "Enter drills into branch files"
        );
        assert!(matches!(m.hover(), Some(crate::document::Hover::Diff(_))));
        update(&mut m, key(KeyCode::Char('G')));
        assert_eq!(
            crate::fixtures::on_changes_row(&m),
            Some(m.change_rows() - 1)
        );
    }

    fn stacked_branch_fixture() -> Model {
        use agent_core::names::{BranchName, PullRequest};
        use agent_core::ports::{
            BranchPullRequest, Change, Lines, Maturity, PullRequestHead, PullRequestState,
            TrackedState,
        };
        let mut m = crate::fixtures::fleet(10);
        let agent = name("obs-layout-4");
        m.set_cursor(Cursor::Entry(agent.clone()));
        let root = m
            .selected()
            .and_then(|(r, _)| r.key().root().cloned())
            .expect("repo root");
        let base_br: BranchName = "feature".parse().expect("valid");
        let child_br: BranchName = "feature-child".parse().expect("valid");
        let refs = crate::fixtures::refs(["feature", "feature-child"]);
        crate::fixtures::set_refs(&mut m, &root, refs);
        let make_pr = |number, branch: &BranchName, base: &str| BranchPullRequest {
            pr: PullRequest {
                owner: "acme".into(),
                repo: "api".into(),
                number,
            },
            head: PullRequestHead {
                branch: branch.clone(),
                cross_repository: false,
            },
            head_sha: agent_core::testing::sha("a1"),
            base: Some(base.parse().expect("valid")),
            state: PullRequestState::Open(Maturity::Ready),
            checks: None,
            review: None,
            title: format!("PR {number}"),
            url: crate::fixtures::link(&format!("https://github.com/acme/api/pull/{number}")),
            stack: None,
        };
        crate::fixtures::answer_pulls(
            &mut m,
            &root,
            [base_br.clone(), child_br.clone()],
            vec![
                make_pr(41, &base_br, "main"),
                make_pr(42, &child_br, "feature"),
            ],
        );
        crate::fixtures::read_range(
            &mut m,
            &agent,
            DiffRange::Branch(BranchRange {
                base: BranchBase::from(&local_branch("feature", "a1")),
                head: "feature-child".parse().expect("valid"),
            }),
            vec![Change::tracked(
                "src/child.rs",
                Lines::Counted {
                    added: 5,
                    removed: 1,
                },
                TrackedState::Committed,
            )],
        );
        m
    }

    #[test]
    fn a_failed_read_keeps_the_branches_that_were_known() {
        let mut m = stacked_branch_fixture();
        let agent = name("obs-layout-4");
        let root = m
            .selected()
            .and_then(|(r, _)| r.key().root().cloned())
            .expect("repo root");
        let made: BranchName = "made-here".parse().expect("valid");
        m.track(&agent).inspection = Some(Inspection {
            events: None,
            unreported: crate::model::Unreported::default(),
            at: m.clock.mono(),
            stacking: crate::model::Stacking::default(),
        });
        let failed = || Cause::message("git timed out".into());
        for created in [Ok(vec![made.clone()]), Err(failed())] {
            update(
                &mut m,
                Msg::Inspected {
                    name: agent.clone(),
                    stacking: Stacking::default(),
                    read: Ok(Inspected::of(crate::fixtures::unchanged())),
                    created,
                },
            );
        }
        assert_eq!(m.track(&agent).created_branches, [made]);

        let known = m.repo_refs(&root).cloned().expect("refs");
        assert!(asks_for_refs_with_a_snapshot(&mut m, &root));
        update(
            &mut m,
            Msg::RepoRefs {
                repo: root.clone(),
                result: Err(failed()),
            },
        );
        assert_eq!(m.repo_refs(&root), Some(&known));
    }

    /// Whether a tick after another snapshot asks for the refs of `root`.
    fn asks_for_refs_with_a_snapshot(m: &mut Model, root: &RepoRoot) -> bool {
        let again = m.snapshot().cloned().expect("snapshot");
        update(m, Msg::Snapshot(Ok((again, Vec::new()))));
        asks_for_refs(m, root)
    }

    fn asks_for_refs(m: &mut Model, root: &RepoRoot) -> bool {
        let effects = tick_at(m, m.clock);
        let asks = |e: &&Effect| matches!(e, Effect::ReadRepoRefs(repo) if repo == root);
        effects.iter().filter(asks).count() == 1
    }

    #[test]
    fn a_branch_fetched_later_is_found_and_its_diff_can_be_opened() {
        let (mut m, root) = unfetched_parent_fixture();
        assert!(m.hovered_document().is_none());
        update(&mut m, key(KeyCode::Enter));
        assert!(m.place().drill().is_none());

        assert!(asks_for_refs_with_a_snapshot(&mut m, &root));
        let refs = m.repo_refs(&root).expect("refs");
        let fetched = remote_branch("elsewhere", "b2");
        let result = Ok(edited_refs(refs, |b| b.on_origin.push(fetched)));
        let repo = root.clone();
        update(&mut m, Msg::RepoRefs { repo, result });
        assert!(m.hovered_document().is_some());
        let effects = update(&mut m, key(KeyCode::Enter));
        assert!(
            effects.iter().any(|e| matches!(
                e,
                Effect::ReadRangeChanges { range, .. }
                    if range.to_string() == "origin/elsewhere..feature-child"
            )),
            "its files are read"
        );
        assert!(m.place().drill().is_some());
    }

    #[test]
    fn a_range_is_read_again_once_the_tip_of_its_head_its_base_or_the_trunk_moves() {
        let mut m = stacked_branch_fixture();
        let root = m
            .selected()
            .and_then(|(r, _)| r.key().root().cloned())
            .expect("repo root");
        m.show_tab(ChangesTab::Branches);
        m.enter_changes();
        crate::fixtures::point_at_branch(&mut m, "feature-child");
        let files_asked = |m: &mut Model| {
            let mut effects = tick_at(m, m.clock).into_iter();
            effects.find_map(|e| match e {
                Effect::ReadRangeChanges { range, tips, .. } => Some((range, tips)),
                _ => None,
            })
        };
        let mut refs = m.repo_refs(&root).cloned().expect("refs");
        for moved in 0..3 {
            let log = m.hovered_document().expect("a log").0;
            update(&mut m, key(KeyCode::Enter));
            let diff = m.hovered_document().expect("a diff").0;
            assert_eq!(files_asked(&mut m), None, "{moved}: nothing moved");
            refs = edited_refs(&refs, |b| match moved {
                0 => b.local[0] = local_branch("feature", "b2"),
                1 => b.local[1] = local_branch("feature-child", "b2"),
                _ => b.on_origin[0] = remote_branch("main", "c3"),
            });
            crate::fixtures::set_refs(&mut m, &root, refs.clone());
            let (range, tips) = files_asked(&mut m).expect("asked again");
            assert_ne!(m.hovered_document().expect("a diff").0, diff, "{moved}");
            update(&mut m, key(KeyCode::Esc));
            assert_ne!(m.hovered_document().expect("a log").0, log, "{moved}");
            let files = vec![crate::fixtures::modified("src/child.rs")];
            let answer = Msg::RangeChanges {
                name: name("obs-layout-4"),
                range: range.clone(),
                tips,
                result: Ok(crate::fixtures::range_files(range, files)),
            };
            update(&mut m, answer);
        }
    }

    #[test]
    fn refs_are_asked_for_once_a_snapshot_and_not_while_an_ask_is_unanswered() {
        let mut m = stacked_branch_fixture();
        let root = m
            .selected()
            .and_then(|(r, _)| r.key().root().cloned())
            .expect("repo root");
        let known = m.repo_refs(&root).cloned().expect("refs");
        assert!(!asks_for_refs(&mut m, &root), "read since the snapshot");
        assert!(asks_for_refs_with_a_snapshot(&mut m, &root));
        assert!(!asks_for_refs_with_a_snapshot(&mut m, &root), "unanswered");
        assert_eq!(m.repo_refs(&root), Some(&known), "kept meanwhile");
        let load = m.repo_refs.get_mut(&root).expect("asked");
        assert_eq!(load.answered(Ok(known)), None, "nothing changed");
        assert!(asks_for_refs(&mut m, &root), "a snapshot came meanwhile");
    }

    /// A repo with an agent beside one that has only its main checkout, which
    /// has `head` checked out.
    fn beside_a_repo_with_no_agent(head: &str, sessions: Vec<SessionInfo>) -> (Model, RepoRoot) {
        let web = crate::fixtures::on_branch("/src/web", head);
        let mut m = crate::fixtures::model("/elsewhere");
        let snapshot = snapshot_with_web(web, sessions, &[]);
        update(&mut m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
        m.set_cursor(Cursor::Entry(name("fix")));
        (m, root("/src/web"))
    }

    #[test]
    fn the_refs_of_a_repo_with_no_agent_are_read_again_only_once_it_is_selected() {
        let (mut m, web) = beside_a_repo_with_no_agent("main", Vec::new());
        let api = RepoRoot::new("/src/api".into()).expect("absolute");
        assert!(asks_for_refs(&mut m, &web), "its trunk isn't known");
        crate::fixtures::read_refs(&mut m);
        assert!(!asks_for_refs_with_a_snapshot(&mut m, &web));
        m.set_cursor(Cursor::Entry(name("web")));
        assert!(asks_for_refs(&mut m, &web), "with no newer snapshot");
        crate::fixtures::read_refs(&mut m);
        assert!(
            asks_for_refs_with_a_snapshot(&mut m, &api),
            "it has an agent"
        );
    }

    #[test]
    fn the_refs_of_a_repo_with_no_agent_are_read_again_while_a_branch_is_checked_out_there() {
        let (mut m, web) = beside_a_repo_with_no_agent("feature", Vec::new());
        crate::fixtures::read_refs(&mut m);
        assert!(asks_for_refs_with_a_snapshot(&mut m, &web));
    }

    #[test]
    fn the_refs_of_a_repo_with_a_session_on_its_trunk_are_read_again() {
        let session = crate::fixtures::live("web", "/src/web");
        let (mut m, web) = beside_a_repo_with_no_agent("main", vec![session]);
        crate::fixtures::read_refs(&mut m);
        assert!(asks_for_refs_with_a_snapshot(&mut m, &web));
    }

    #[test]
    fn checks_with_a_page_that_failed_are_asked_for_again_and_capped_ones_arent() {
        use agent_core::ports::{Checks, Partial, Rest};

        let why = || "timed out".to_string();
        for (rest, again) in [
            (Rest::None, false),
            (Rest::capped(9), false),
            (
                Rest::Failed {
                    unread: 9,
                    why: why(),
                },
                true,
            ),
            (
                Rest::Failed {
                    unread: 0,
                    why: why(),
                },
                true,
            ),
        ] {
            let mut m = stacked_branch_fixture();
            m.show_tab(ChangesTab::Branches);
            m.enter_changes();
            crate::fixtures::point_at_branch(&mut m, "feature-child");
            m.settle();
            let pr = m.selected_branch_pr().expect("a pull request").pr.clone();
            let threads = Partial {
                read: Vec::new(),
                malformed: 0,
                rest: rest.clone(),
            };
            let checks = PullChecks {
                checks: Checks::default(),
                threads,
            };
            crate::fixtures::read_checks(&mut m, &pr, checks);
            let early = m.clock.after(PULL_CHECKS_ERROR_TTL / 2);
            m.clock = early;
            assert!(request_pull_checks(&mut m).is_empty(), "{rest:?}");
            m.clock = m.clock.after(PULL_CHECKS_ERROR_TTL);
            assert_eq!(!request_pull_checks(&mut m).is_empty(), again, "{rest:?}");
        }
    }

    /// `feature-child` under the cursor in [3], which has just got there.
    fn on_child() -> (Model, RepoRoot, PullRequest) {
        let mut m = stacked_branch_fixture();
        let (repo, _) = m.selected().expect("selected");
        let root = repo.key().root().expect("repo root").clone();
        m.show_tab(ChangesTab::Branches);
        m.enter_changes();
        crate::fixtures::point_at_branch(&mut m, "feature-child");
        m.settle();
        let pr = m.selected_branch_pr().expect("a pull request").pr.clone();
        (m, root, pr)
    }

    type Asked = (PullRequest, ListedAs);

    fn checks_asked(m: &mut Model, after: Duration) -> Vec<Asked> {
        let at = m.clock.after(after);
        let asked = tick_at(m, at).into_iter().filter_map(|e| match e {
            Effect::ReadPullChecks { pr, listed, .. } => Some((pr, listed)),
            _ => None,
        });
        asked.collect()
    }

    fn answer_checks(m: &mut Model, (pr, listed): Asked, result: Result<PullChecks, Cause>) {
        update(m, Msg::PullChecks { pr, listed, result });
    }

    #[test]
    fn checks_that_finished_are_asked_for_again_only_while_they_are_on_screen() {
        let (mut m, _, pr) = on_child();
        let zero = Duration::ZERO;
        let asked = checks_asked(&mut m, crate::document::REST).remove(0);
        answer_checks(&mut m, asked, Ok(checks_of(CheckState::Passing)));
        let early = PULL_CHECKS_TTL.saturating_sub(Duration::from_millis(1));
        assert_eq!(checks_asked(&mut m, early), []);

        update(&mut m, key(KeyCode::Char('1')));
        assert_eq!(checks_asked(&mut m, PULL_CHECKS_TTL), [], "not on screen");
        update(&mut m, key(KeyCode::Char('3')));
        assert_eq!(checks_asked(&mut m, zero), [], "only just there");
        let again = checks_asked(&mut m, crate::document::REST);
        assert!(matches!(&again[..], [(asked, _)] if *asked == pr));
        let last = m.pull_checks.get(&pr).and_then(ChecksLoad::read);
        assert_eq!(last, Some(&checks_of(CheckState::Passing)), "shown still");
        assert_eq!(checks_asked(&mut m, PULL_CHECKS_TTL), [], "asked once");
    }

    #[test]
    fn checks_of_a_branch_the_cursor_passed_are_never_asked_for() {
        let (mut m, _, pr) = on_child();
        let passing = crate::document::REST.saturating_sub(Duration::from_millis(1));
        crate::fixtures::point_at_branch(&mut m, "feature");
        assert_eq!(checks_asked(&mut m, Duration::ZERO), []);
        assert_eq!(checks_asked(&mut m, passing), []);
        crate::fixtures::point_at_branch(&mut m, "feature-child");
        assert_eq!(checks_asked(&mut m, passing), []);
        let asked = checks_asked(&mut m, crate::document::REST);
        let asked: Vec<_> = asked.into_iter().map(|(pr, _)| pr).collect();
        assert_eq!(asked, [pr]);
    }

    /// The whole stack `s1` to `s4` shown, which the cursor just got to, and
    /// `alone` beside it.
    fn on_stack_of_four() -> Model {
        use agent_core::ports::{Maturity, PullRequestState};

        let (mut m, root, _) = on_child();
        let names = ["s1", "s2", "s3", "s4", "alone"];
        crate::fixtures::set_refs(&mut m, &root, crate::fixtures::refs(names));
        let agent = name("obs-layout-4");
        m.track(&agent).created_branches = names
            .map(|b| b.parse::<BranchName>().expect("valid"))
            .into();
        let onto = ["main", "s1", "s2", "s3", "main"];
        let open = PullRequestState::Open(Maturity::Ready);
        let pull = |((number, branch), base): ((u64, &str), &str)| {
            make_test_pr(number, branch.parse().expect("valid"), base, open)
        };
        answer_pulls(
            &mut m,
            &root,
            (1..).zip(names).zip(onto).map(pull).collect(),
        );
        m.settle();
        crate::fixtures::point_at_branch(&mut m, "s4");
        update(&mut m, key(KeyCode::Char('S')));
        assert!(matches!(m.hover(), Some(Hover::WholeStack(_))));
        m
    }

    fn numbers(asked: &[Asked]) -> Vec<u64> {
        asked.iter().map(|(pr, _)| pr.number).collect()
    }

    #[test]
    fn checks_never_read_are_asked_for_before_those_due_again() {
        let mut m = on_stack_of_four();
        let failed = || Err(Cause::message("gh timed out".into()));
        let mut asked = checks_asked(&mut m, Duration::ZERO);
        asked.extend(checks_asked(&mut m, crate::document::REST));
        for next in [[3, 4], [1, 2], [3, 4]] {
            m.clock = m.clock.after(PULL_CHECKS_ERROR_TTL);
            for ask in asked.split_off(0) {
                answer_checks(&mut m, ask, failed());
            }
            asked = checks_asked(&mut m, PULL_CHECKS_ERROR_TTL);
            assert_eq!(numbers(&asked), next);
        }
    }

    #[test]
    fn checks_on_screen_are_asked_for_some_at_a_time_and_before_what_the_cursor_left() {
        let mut m = on_stack_of_four();
        let mut waits = checks_asked(&mut m, Duration::ZERO);
        waits.extend(checks_asked(&mut m, crate::document::REST));
        assert_eq!(numbers(&waits), [1, 2]);

        crate::fixtures::point_at_branch(&mut m, "alone");
        waits.extend(checks_asked(&mut m, Duration::ZERO));
        waits.extend(checks_asked(&mut m, crate::document::REST));
        let failed = || Err(Cause::message("gh timed out".into()));
        answer_checks(&mut m, waits.remove(0), failed());
        let next = checks_asked(&mut m, Duration::ZERO);
        assert_eq!(numbers(&next), [5], "what the cursor is on is next");
    }

    fn checks_of(state: CheckState) -> PullChecks {
        PullChecks {
            checks: agent_core::ports::Checks::Listed {
                read: vec![agent_core::ports::PullCheck {
                    name: "unit-tests".into(),
                    state,
                    url: None,
                    summary: None,
                }],
                left_out: 0,
            },
            threads: agent_core::ports::Partial::default(),
        }
    }

    fn list_again(
        m: &mut Model,
        root: &RepoRoot,
        change: impl Fn(&mut BranchPullRequest),
    ) -> Vec<Effect> {
        let mut found = m.pulls.all_for_repo(root).to_vec();
        found.iter_mut().for_each(change);
        answer_pulls(m, root, found)
    }

    fn answer_pulls(m: &mut Model, root: &RepoRoot, pulls: Vec<BranchPullRequest>) -> Vec<Effect> {
        let branches: Vec<_> = pulls.iter().map(|p| p.head.branch.clone()).collect();
        crate::fixtures::answer_pulls(m, root, branches, pulls)
    }

    #[test]
    fn checks_off_screen_count_until_it_is_listed_as_something_else_or_they_were_running() {
        use crate::pulls::{Reason, reasons};
        use agent_core::ports::ChecksRollup;

        let same: fn(&mut BranchPullRequest) = |_| {};
        for (what, state, change, count) in [
            ("nothing", CheckState::Passing, same, true),
            (
                "the rollup",
                CheckState::Passing,
                |pr| pr.checks = Some(ChecksRollup::Failing),
                false,
            ),
            (
                "the head",
                CheckState::Passing,
                |pr| pr.head_sha = agent_core::testing::sha("b2"),
                false,
            ),
            ("nothing", CheckState::Pending, same, false),
        ] {
            let mut m = stacked_branch_fixture();
            let (repo, _) = m.selected().expect("selected");
            let root = repo.key().root().expect("repo root").clone();
            let pr = m.pulls.all_for_repo(&root)[0].pr.clone();
            crate::fixtures::read_checks(&mut m, &pr, checks_of(state));
            list_again(&mut m, &root, change);
            let listed = &m.pulls.all_for_repo(&root)[0];
            let counted = reasons(listed, m.pull_checks.get(&pr));
            let counted = counted.iter().any(|reason| {
                matches!(reason, Reason::Passing(Some(_)) | Reason::Running(Some(_)))
            });
            assert_eq!(counted, count, "{what} changed, {state:?}");
        }
    }

    #[test]
    fn checks_of_an_older_head_never_count_while_or_after_they_are_read_again() {
        use crate::pulls::{Reason, reasons};
        use agent_core::ports::ChecksRollup;

        let (mut m, root, pr) = on_child();
        let before = checks_asked(&mut m, crate::document::REST).remove(0);
        answer_checks(&mut m, before, Ok(checks_of(CheckState::Passing)));
        list_again(&mut m, &root, |pr| {
            pr.head_sha = agent_core::testing::sha("b2");
            pr.checks = Some(ChecksRollup::Failing);
        });
        let says = |m: &Model| {
            let (_, listed) = m.pulls.find(&pr).expect("listed");
            reasons(listed, m.pull_checks.get(&pr))
        };
        let load = |m: &Model| m.pull_checks.get(&pr).cloned();
        let Some(ChecksLoad::Asking { ask, .. }) = load(&m) else {
            panic!("asked again");
        };
        assert_eq!(says(&m), [Reason::Failing(None)], "while asking");
        let failed = Err(Cause::message("gh timed out".into()));
        answer_checks(&mut m, (pr.clone(), ask), failed);
        assert!(matches!(load(&m), Some(ChecksLoad::Failed { .. })));
        assert_eq!(says(&m), [Reason::Failing(None)], "after it failed");

        let again = checks_asked(&mut m, PULL_CHECKS_ERROR_TTL).remove(0);
        answer_checks(&mut m, again, Ok(checks_of(CheckState::Failing)));
        let count = NonZeroUsize::new(1);
        assert_eq!(says(&m), [Reason::Failing(count)]);
        assert_eq!(checks_asked(&mut m, PULL_CHECKS_TTL).len(), 1);
        assert_eq!(says(&m), [Reason::Failing(count)], "of the same head");
    }

    #[test]
    fn checks_read_of_what_a_pull_request_was_are_read_again() {
        let (mut m, root, pr) = on_child();
        let before = checks_asked(&mut m, crate::document::REST).remove(0);
        list_again(&mut m, &root, |pr| {
            pr.head_sha = agent_core::testing::sha("b2");
        });
        assert_eq!(checks_asked(&mut m, Duration::ZERO), [], "one at a time");
        answer_checks(&mut m, before.clone(), Ok(checks_of(CheckState::Failing)));
        let after = checks_asked(&mut m, Duration::ZERO).remove(0);
        assert_ne!(after, before);
        answer_checks(&mut m, before, Ok(checks_of(CheckState::Failing)));
        answer_checks(&mut m, after, Ok(checks_of(CheckState::Passing)));
        let read = m.pull_checks.get(&pr).and_then(ChecksLoad::read);
        assert_eq!(read, Some(&checks_of(CheckState::Passing)));
        assert_eq!(checks_asked(&mut m, Duration::ZERO), []);

        let asks = list_again(&mut m, &root, |pr| {
            pr.head_sha = agent_core::testing::sha("c3");
        });
        let at_once = |e: &Effect| matches!(e, Effect::ReadPullChecks { .. });
        assert!(asks.iter().any(at_once), "before a frame is drawn");
    }

    #[test]
    fn checks_that_were_read_stay_when_reading_them_again_fails() {
        let (mut m, _, pr) = on_child();
        let failed = || Err(Cause::message("gh timed out".into()));
        for result in [Ok(checks_of(CheckState::Failing)), failed(), failed()] {
            let asked = checks_asked(&mut m, PULL_CHECKS_TTL).remove(0);
            answer_checks(&mut m, asked, result);
            let read = m.pull_checks.get(&pr).and_then(ChecksLoad::read);
            assert_eq!(read, Some(&checks_of(CheckState::Failing)));
        }
    }

    #[test]
    fn only_an_open_pull_request_is_asked_for_its_checks() {
        use crate::branches::BranchSpot;
        use agent_core::ports::{HeadSince, Maturity, PullRequestState};
        for (state, asked) in [
            (PullRequestState::Open(Maturity::Draft), true),
            (PullRequestState::Merged(HeadSince::Unmoved), false),
            (PullRequestState::Closed(HeadSince::Unmoved), false),
        ] {
            let mut m = stacked_branch_fixture();
            m.show_tab(ChangesTab::Branches);
            m.enter_changes();
            let (repo, _) = m.selected().expect("selected");
            let root = repo.key().root().expect("repo root").clone();
            list_again(&mut m, &root, |pr| pr.state = state);
            let child: BranchName = "feature-child".parse().expect("valid");
            let agent = m.track(&name("obs-layout-4"));
            agent.created_branches = vec![child.clone()];
            agent.branch_spot = Some(BranchSpot::Branch(child));
            m.settle();
            m.clock = m.clock.after(crate::document::REST);
            assert_eq!(!request_pull_checks(&mut m).is_empty(), asked, "{state:?}");
        }
    }

    #[test]
    fn checks_asked_for_again_stay_shown_and_the_cursor_stays_on_its_check() {
        use agent_core::ports::ChecksRollup;

        let (mut m, root, pr) = on_child();
        let page = m.hovered_document().expect("its page").0;
        let rested = m.clock.after(crate::document::REST);
        let _ = tick_at(&mut m, rested);
        let log = crate::document::Doc::Branch(agent_core::ports::BranchLog::default());
        m.docs.loaded(&page, Ok(log), m.clock.mono());
        crate::fixtures::read_checks(&mut m, &pr, checks_of(CheckState::Pending));
        let on_check = |m: &mut Model| {
            let backend = ratatui::backend::TestBackend::new(120, 40);
            let mut terminal = ratatui::Terminal::new(backend).expect("terminal");
            crate::view::paint(&mut terminal, m, &[]).expect("draws");
            let line = m.docs.lines().get(m.diff_view.cursor);
            line.is_some_and(|l| matches!(l.kind, crate::review::LineKind::Check { .. }))
        };
        resized(&mut m, ratatui::layout::Rect::new(0, 0, 120, 40));
        on_check(&mut m);
        m.focus_document();
        m.diff_view.cursor = 1;
        assert!(on_check(&mut m));

        let asks = |effects: Vec<Effect>| {
            let mut asks = effects.iter();
            asks.any(|e| matches!(e, Effect::ReadPullChecks { .. }))
        };
        let was_asked = checks_asked(&mut m, PULL_CHECKS_PENDING_TTL).remove(0);
        assert!(on_check(&mut m), "stale");

        let relisted = |pr: &mut BranchPullRequest| pr.checks = Some(ChecksRollup::Passing);
        assert!(!asks(list_again(&mut m, &root, relisted)), "still asking");
        answer_checks(&mut m, was_asked, Ok(checks_of(CheckState::Pending)));
        let now = m.clock;
        assert!(asks(tick_at(&mut m, now)));
        assert!(on_check(&mut m), "listed as something else");
    }

    #[test]
    fn branches_that_cant_be_read_are_said_once_and_again_after_they_were_read() {
        let mut m = stacked_branch_fixture();
        let root = m
            .selected()
            .and_then(|(r, _)| r.key().root().cloned())
            .expect("repo root");
        let known = m.repo_refs(&root).cloned().expect("refs");
        let answered = |m: &mut Model, result: Result<RepoRefs, Cause>| {
            m.status = None;
            let repo = root.clone();
            update(m, Msg::RepoRefs { repo, result });
            m.status.as_ref().map(|s| s.text.clone())
        };
        let ask_again = |m: &mut Model| {
            assert!(asks_for_refs_with_a_snapshot(m, &root), "asked once");
            assert_eq!(m.repo_refs(&root), Some(&known), "kept while asked again");
        };
        let failed = || Err(Cause::message("git timed out".into()));
        let said = format!("reading the branches of {}: git timed out", root.name());

        ask_again(&mut m);
        assert_eq!(answered(&mut m, failed()), Some(said.clone()));
        ask_again(&mut m);
        assert_eq!(answered(&mut m, failed()), None);
        ask_again(&mut m);
        assert_eq!(answered(&mut m, Ok(known.clone())), None);
        ask_again(&mut m);
        assert_eq!(answered(&mut m, failed()), Some(said));
    }

    /// `auth` has `top` checked out, a stack of `low`, `mid` and `top`.
    fn on_a_stack() -> (Model, RepoRoot) {
        let mut m = crate::fixtures::on_branches();
        checks_out(&mut m, "top");
        let root = root("/src/api");
        let refs = crate::fixtures::refs(["low", "mid", "top"]);
        crate::fixtures::set_refs(&mut m, &root, refs);
        pulls_are(&mut m, &root, "mid", false);
        (m, root)
    }

    fn checks_out(m: &mut Model, branch: &str) {
        let snapshot = crate::fixtures::branches_with_auth_on(branch);
        update(m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
    }

    /// The pull request of `top` is onto `base`, and whether that of `mid`
    /// was `closed` and its branch deleted.
    fn pulls_are(m: &mut Model, repo: &RepoRoot, base: &str, closed: bool) {
        use agent_core::ports::{HeadSince, Maturity, PullRequestState};
        let open = PullRequestState::Open(Maturity::Ready);
        let mid = if closed {
            PullRequestState::Closed(HeadSince::Gone)
        } else {
            open
        };
        let pulls = [
            (1, "low", "main", open),
            (2, "mid", "low", mid),
            (3, "top", base, open),
        ]
        .map(|(number, head, base, state)| {
            make_test_pr(number, head.parse().expect("valid"), base, state)
        });
        answer_pulls(m, repo, pulls.into());
    }

    fn asks_facts_with(m: &mut Model) -> Option<crate::model::Stacking> {
        tick(m).into_iter().find_map(|e| match e {
            Effect::Inspect { name, stacking, .. } if name.as_str() == "auth" => Some(stacking),
            _ => None,
        })
    }

    fn ranges(stacking: &crate::model::Stacking) -> Vec<String> {
        let bases = stacking.bases.iter();
        bases
            .map(|(head, base)| format!("{base}..{head}"))
            .collect()
    }

    /// Answers with facts of `branch` against `base`, and says what the
    /// facts are against then.
    fn facts_read(
        m: &mut Model,
        stacking: &crate::model::Stacking,
        branch: &str,
        base: BranchBase,
    ) -> String {
        let compared = agent_core::ports::Compared::Branch {
            branch: branch.parse().expect("valid"),
            base,
        };
        let facts = agent_core::ports::WorktreeFacts::unchanged(compared);
        update(
            m,
            Msg::Inspected {
                name: name("auth"),
                stacking: stacking.clone(),
                read: Ok(Inspected::of(facts)),
                created: Ok(Vec::new()),
            },
        );
        let facts = m.facts(&crate::fixtures::name("auth")).expect("read");
        let compared = &facts.compared;
        let base = compared.base().expect("compared");
        format!("{}..{base}", compared.head())
    }

    #[test]
    fn facts_are_first_asked_for_with_what_every_branch_is_stacked_on_and_once() {
        let (mut m, _) = on_a_stack();
        let asked = asks_facts_with(&mut m).expect("asked");
        assert_eq!(ranges(&asked), ["low..mid", "mid..top"]);
        let used = facts_read(&mut m, &asked, "top", crate::fixtures::origin_main());
        assert_eq!(used, "top..origin/main", "mid went before git was read");
        assert_eq!(asks_facts_with(&mut m), None);
    }

    #[test]
    fn facts_are_asked_for_again_when_what_a_branch_is_stacked_on_changes() {
        for (base, closed, expected) in [
            ("low", false, &["low..mid", "low..top"][..]),
            ("main", false, &[]),
            ("mid", true, &["low..mid", "low..top"]),
        ] {
            let (mut m, root) = on_a_stack();
            let before = asks_facts_with(&mut m).expect("asked");
            let mid = || BranchBase::from(&local_branch("mid", "a1"));
            facts_read(&mut m, &before, "top", mid());
            pulls_are(&mut m, &root, base, closed);
            let asked = asks_facts_with(&mut m).expect("asked again at once");
            assert_eq!(ranges(&asked), expected, "{base}");
            let old = facts_read(&mut m, &before, "top", crate::fixtures::origin_main());
            assert_eq!(old, "top..mid", "an answer to the older ask is dropped");
            let low = BranchBase::from(&local_branch("low", "a1"));
            assert_eq!(facts_read(&mut m, &asked, "top", low), "top..low");
            assert_eq!(asks_facts_with(&mut m), None);
        }
    }

    #[test]
    fn an_older_ask_that_failed_leaves_the_facts_that_were_read() {
        let (mut m, root) = on_a_stack();
        let before = asks_facts_with(&mut m).expect("asked");
        let mid = BranchBase::from(&local_branch("mid", "a1"));
        facts_read(&mut m, &before, "top", mid);
        pulls_are(&mut m, &root, "low", false);
        asks_facts_with(&mut m).expect("asked again");
        update(
            &mut m,
            Msg::Inspected {
                name: name("auth"),
                stacking: before,
                read: Err(Cause::message("git timed out".into())),
                created: Ok(Vec::new()),
            },
        );
        assert!(m.facts_trouble(&name("auth")).is_none());
    }

    #[test]
    fn a_page_is_about_the_branch_its_commits_are_of_until_a_snapshot_says_another_is_checked_out()
    {
        let (mut m, _) = on_a_stack();
        m.set_cursor(Cursor::Entry(name("auth")));
        m.show_tab(ChangesTab::Branches);
        m.enter_changes();
        let asked = asks_facts_with(&mut m).expect("asked");
        let low = BranchBase::from(&local_branch("low", "a1"));
        facts_read(&mut m, &asked, "mid", low);
        m.settle();
        let page = m.hovered_document().expect("its page").0;
        let rested = m.clock.after(crate::document::REST);
        let _ = tick_at(&mut m, rested);
        let log = crate::document::Doc::Branch(agent_core::ports::BranchLog::default());
        m.docs.loaded(&page, Ok(log), m.clock.mono());
        resized(&mut m, ratatui::layout::Rect::new(0, 0, 140, 40));
        let backend = ratatui::backend::TestBackend::new(140, 40);
        let mut terminal = ratatui::Terminal::new(backend).expect("terminal");
        crate::view::paint(&mut terminal, &mut m, &[]).expect("draws");
        let shown = terminal.backend().to_string();
        assert!(shown.contains("mid vs low"), "{shown}");
        assert!(shown.contains("/pull/2"), "{shown}");
        assert!(!shown.contains("/pull/3"), "{shown}");
        let asked = hovered_pulls(&m).map(|(_, pulls)| pulls[0].0.number);
        assert_eq!(asked, Some(2));
    }

    #[test]
    fn a_branch_checked_out_while_git_was_read_is_read_against_its_own_base() {
        let (mut m, _) = on_a_stack();
        let asked = asks_facts_with(&mut m).expect("asked");
        let low = || BranchBase::from(&local_branch("low", "a1"));
        assert_eq!(facts_read(&mut m, &asked, "mid", low()), "mid..low");
        assert_eq!(asks_facts_with(&mut m), None, "no snapshot says so yet");
        checks_out(&mut m, "mid");
        let again = asks_facts_with(&mut m).expect("asked at once");
        assert_eq!(facts_read(&mut m, &again, "mid", low()), "mid..low");
        assert_eq!(asks_facts_with(&mut m), None);
    }

    #[test]
    fn why_the_branches_an_agent_made_cant_be_read_is_said_once() {
        let mut m = stacked_branch_fixture();
        let agent = name("obs-layout-4");
        m.track(&agent).inspection = Some(Inspection {
            events: None,
            unreported: crate::model::Unreported::default(),
            at: m.clock.mono(),
            stacking: crate::model::Stacking::default(),
        });
        let failed = || Cause::message("git timed out".into());
        let answered = |m: &mut Model, read: Result<Inspected, Cause>| {
            m.status = None;
            update(
                m,
                Msg::Inspected {
                    name: agent.clone(),
                    stacking: Stacking::default(),
                    read,
                    created: Err(failed()),
                },
            );
            m.status.as_ref().map(|s| s.text.clone())
        };
        let facts = || Ok(Inspected::of(crate::fixtures::unchanged()));
        assert_eq!(answered(&mut m, Err(failed())), None, "[3] says it");
        assert_eq!(
            answered(&mut m, facts()).as_deref(),
            Some("reading the branches made by obs-layout-4: git timed out")
        );
        assert_eq!(answered(&mut m, facts()), None);
    }

    /// On a branch whose pull request is onto `elsewhere`, which isn't fetched.
    fn unfetched_parent_fixture() -> (Model, RepoRoot) {
        let mut m = stacked_branch_fixture();
        let agent = name("obs-layout-4");
        let root = m
            .selected()
            .and_then(|(r, _)| r.key().root().cloned())
            .expect("repo root");
        let child: BranchName = "feature-child".parse().expect("valid");
        let open = agent_core::ports::PullRequestState::Open(agent_core::ports::Maturity::Ready);
        let pull = make_test_pr(42, child.clone(), "elsewhere", open);
        answer_pulls(&mut m, &root, vec![pull]);
        m.track(&agent).created_branches = vec![child.clone()];
        m.show_tab(ChangesTab::Branches);
        m.enter_changes();
        crate::fixtures::point_at_branch(&mut m, "feature-child");
        (m, root)
    }

    #[test]
    fn a_branch_whose_parent_isnt_fetched_says_which_and_reads_nothing() {
        let (mut m, _) = unfetched_parent_fixture();
        assert!(m.hovered_document().is_none());
        let area = ratatui::layout::Rect::new(0, 0, 120, 40);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).expect("terminal");
        resized(&mut m, area);
        crate::view::paint(&mut terminal, &mut m, &[]).expect("draws");
        let shown = format!("{:?}", terminal.backend().buffer());
        assert!(shown.contains("elsewhere isn't fetched"), "{shown}");
        update(&mut m, key(KeyCode::Enter));
        assert_eq!(
            m.status.as_ref().map(|s| s.text.as_str()),
            Some("elsewhere not fetched")
        );
    }

    #[test]
    fn a_comment_on_a_commit_is_sent_with_the_whole_sha() {
        let commit = commit("abc1234", "Fix");
        let whole = commit.sha.to_string();
        let line = crate::fixtures::line_info("a.rs", "+x", 1);
        let mut m = crate::fixtures::fleet(10);
        let agent = name("auth-refresh-2");
        let rev = Some(DiffRange::Commit(commit.sha).into());
        add_comment(&mut m, &agent, &[line], "No.", rev);
        let draft = m.draft(&agent);
        assert_eq!(draft[0].label(), "a.rs@abc1234:1");
        let sent = crate::review::review_message("", draft);
        assert!(sent.contains(&format!("a.rs@{whole}:1")), "{sent}");
    }

    #[test]
    fn refs_that_were_never_read_are_asked_for_again_with_the_next_snapshot() {
        let mut m = stacked_branch_fixture();
        let root = m
            .selected()
            .and_then(|(r, _)| r.key().root().cloned())
            .expect("repo root");
        m.repo_refs.clear();
        assert!(asks_for_refs(&mut m, &root));
        on_repo_refs(&mut m, &root, Err(Cause::message("git timed out".into())));
        assert!(!asks_for_refs(&mut m, &root), "not on every tick");
        assert!(asks_for_refs_with_a_snapshot(&mut m, &root));
    }

    #[test]
    fn a_link_that_could_not_be_opened_says_why() {
        let mut m = crate::fixtures::fleet(1);
        let link = crate::fixtures::link("https://github.com/acme/api/pull/41");
        update(
            &mut m,
            Msg::LinkOpened {
                link: link.clone(),
                result: Ok(()),
            },
        );
        assert!(m.status.is_none());
        update(
            &mut m,
            Msg::LinkOpened {
                link,
                result: Err(Cause::message("no browser".into())),
            },
        );
        assert_eq!(
            m.status.as_ref().map(|s| s.text.as_str()),
            Some("opening https://github.com/acme/api/pull/41: no browser")
        );
    }

    #[test]
    fn a_branch_with_nothing_to_compare_with_says_so_and_reads_nothing() {
        let mut m = stacked_branch_fixture();
        let agent = name("obs-layout-4");
        let root = m
            .selected()
            .and_then(|(r, _)| r.key().root().cloned())
            .expect("repo root");
        let refs = edited_refs(&crate::fixtures::refs(["loose"]), |b| b.on_origin.clear());
        crate::fixtures::set_refs(&mut m, &root, refs);
        m.track(&agent).facts = None;
        m.track(&agent).created_branches = vec!["loose".parse().expect("valid")];
        m.show_tab(ChangesTab::Branches);
        m.enter_changes();
        crate::fixtures::point_at_branch(&mut m, "loose");
        assert!(matches!(
            m.hover(),
            Some(crate::document::Hover::Unbased(_, branch, Unbased::NoBase)) if branch.as_str() == "loose"
        ));
        assert!(m.hovered_document().is_none());

        let area = ratatui::layout::Rect::new(0, 0, 120, 40);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).expect("terminal");
        resized(&mut m, area);
        crate::view::paint(&mut terminal, &mut m, &[]).expect("draws");
        let shown = format!("{:?}", terminal.backend().buffer());
        assert!(shown.contains("nothing to compare with"), "{shown}");

        update(&mut m, key(KeyCode::Enter));
        assert!(m.place().drill().is_none());
        assert_eq!(
            m.status.as_ref().map(|s| s.text.as_str()),
            Some("loose has no base to compare with")
        );
    }

    #[test]
    fn non_head_range_changes_and_review_rev_and_enter_never_opens_url() {
        let mut m = stacked_branch_fixture();

        // On HEAD branch document: Enter on Link must NOT emit OpenUrl; explicit `o` does.
        m.size = ratatui::layout::Rect::new(0, 0, 120, 40);
        m.show_tab(ChangesTab::Branches);
        update(&mut m, key(KeyCode::Char('3')));
        assert!(matches!(m.hover(), Some(crate::document::Hover::Branch(_))));
        let branch_key = m.hovered_document().expect("branch doc").0;
        let rested = m.clock.after(crate::document::REST);
        let _ = tick_at(&mut m, rested);
        m.docs.loaded(
            &branch_key,
            Ok(crate::document::Doc::Branch(agent_core::ports::BranchLog {
                base: None,
                commits: vec![commit("abc1234", "Fix")],
                uncommitted: Vec::new(),
            })),
            m.clock.mono(),
        );
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).expect("terminal");
        resized(&mut m, ratatui::layout::Rect::new(0, 0, 120, 40));
        crate::view::paint(&mut terminal, &mut m, &[]).expect("draws");
        // `0` focuses [0] Branch Inspector.
        update(&mut m, key(KeyCode::Char('0')));
        assert!(m.main_focused());
        assert_eq!(
            m.docs.lines().first().map(|l| &l.kind),
            Some(&crate::review::LineKind::Link(crate::fixtures::link(
                "https://github.com/acme/api/pull/41"
            )))
        );
        let on_enter = update(&mut m, key(KeyCode::Enter));
        assert!(
            on_enter.iter().all(|e| !matches!(e, Effect::OpenUrl(_))),
            "Enter on PR link must not open browser"
        );
        let on_o = update(&mut m, key(KeyCode::Char('o')));
        assert!(
            on_o.iter().any(
                |e| matches!(e, Effect::OpenUrl(u) if u.as_str() == "https://github.com/acme/api/pull/41")
            ),
            "o opens PR in browser"
        );

        // Esc back to [3] Branches, move to the branch on top of it, and Enter drills into its files.
        update(&mut m, key(KeyCode::Esc));
        assert!(!m.main_focused());
        crate::fixtures::point_at_branch(&mut m, "feature-child");
        assert!(!m.branch_is_head());
        update(&mut m, key(KeyCode::Enter));
        assert!(matches!(
            m.place().drill(),
            Some(drill @ ChangesDrill::Range { .. }) if m.drill_label(drill) == "feature-child"
        ));
        assert_eq!(crate::fixtures::on_changes_row(&m), Some(0));
        assert!(matches!(
            m.hover(),
            Some(crate::document::Hover::Diff(k))
                if k.change.path == std::path::Path::new("src/child.rs")
        ));
        assert_eq!(
            commit_rev(&m),
            Some(crate::review::Rev::Branch(
                "feature-child".parse().expect("valid")
            ))
        );
        let sit = crate::keymap::Situation::of(&m);
        let hints = crate::keymap::footer(&sit, &crate::keymap::Spelling::default());
        assert!(hints.iter().all(|hint| hint.keys != "e"), "it says why not");
        let on_e = update(&mut m, key(KeyCode::Char('e')));
        assert!(on_e.into_iter().all(|e| !matches!(e, Effect::Edit(_))));
        assert_eq!(
            m.status.as_ref().map(|s| s.text.as_str()),
            Some("check out feature-child to edit its files")
        );

        // Esc pops drill back to Branches on the same row.
        update(&mut m, key(KeyCode::Esc));
        assert!(m.place().drill().is_none());
        assert_eq!(crate::fixtures::on_changes_row(&m), Some(1));
    }

    #[test]
    fn commit_drill_previews_commit_file_diff_and_refuses_missing_file_on_e() {
        use agent_core::ports::{Change, Lines, TrackedState};
        let mut m = stacked_branch_fixture();
        let agent = name("obs-layout-4");
        m.show_tab(ChangesTab::Commits);
        update(&mut m, key(KeyCode::Char('3')));
        let commits = [("b8f2928", "Add OAuth login"), ("1111111", "Initial setup")];
        crate::fixtures::read_commits(&mut m, commits.map(|(sha, of)| commit(sha, of)).into());
        m.settle();
        update(&mut m, key(KeyCode::Char('j')));
        assert_eq!(crate::fixtures::on_changes_row(&m), Some(1));
        crate::fixtures::read_range(
            &mut m,
            &agent,
            DiffRange::Commit(sha("1111111")),
            vec![Change::tracked(
                "src/deleted.rs",
                Lines::Counted {
                    added: 3,
                    removed: 0,
                },
                TrackedState::Unstaged(agent_core::ports::Edit::Deleted),
            )],
        );
        update(&mut m, key(KeyCode::Enter));
        assert!(matches!(
            m.place().drill(),
            Some(ChangesDrill::Commit { commit: of, .. }) if of.sha == sha("1111111")
        ));
        assert!(matches!(
            m.hover(),
            Some(crate::document::Hover::Diff(k))
                if k.of.range() == Some(&DiffRange::Commit(sha("1111111")))
                    && k.change.path == std::path::Path::new("src/deleted.rs")
        ));
        // `e` refuses because src/deleted.rs is marked deleted.
        let on_e = update(&mut m, key(KeyCode::Char('e')));
        assert!(on_e.into_iter().all(|e| !matches!(e, Effect::Edit(_))));
        assert_eq!(
            m.status.as_ref().map(|s| s.text.as_str()),
            Some("src/deleted.rs is not in the working tree")
        );
        // Esc pops back to Commits at row 1.
        update(&mut m, key(KeyCode::Esc));
        assert!(m.place().drill().is_none());
        assert_eq!(crate::fixtures::on_changes_row(&m), Some(1));
    }

    #[test]
    fn the_branches_open_pull_requests_are_onto_are_asked_about_down_to_the_trunk() {
        use agent_core::ports::{Maturity, PullRequestState};

        let mut m = stacked_branch_fixture();
        let root = m
            .selected()
            .and_then(|(r, _)| r.key().root().cloned())
            .expect("repo root");
        crate::fixtures::set_refs(
            &mut m,
            &root,
            crate::fixtures::refs(["errors", "old", "late", "early"]),
        );
        let br = |name: &str| name.parse::<BranchName>().expect("valid");
        let open = PullRequestState::Open(Maturity::Ready);
        let mut asked = |found: Vec<_>| {
            crate::fixtures::hear_pulls(&mut m, &root, found);
            let asks = list_pull_requests(&mut m, Duration::MAX / 4);
            asks.into_iter().find_map(|effect| match effect {
                Effect::ListPullRequests(ask) if ask.repo == root => Some(ask.branches),
                _ => None,
            })
        };
        asked(Vec::new());
        let mut found = vec![
            make_test_pr(37, br("errors"), "types", open),
            make_test_pr(5, br("old"), "older", crate::fixtures::MERGED),
            make_test_pr(45, br("late"), "early", open),
            make_test_pr(44, br("early"), "store", crate::fixtures::MERGED),
        ];
        let first = asked(found.clone()).expect("types is news");
        assert!(first.contains(&br("types")));
        assert!(!first.contains(&br("older")), "nothing open is on it");
        assert!(first.contains(&br("store")), "an open one is on early");
        found.push(make_test_pr(
            35,
            br("types"),
            "api",
            crate::fixtures::MERGED,
        ));
        let second = asked(found.clone()).expect("so is api");
        assert!(second.contains(&br("api")));
        found.push(make_test_pr(30, br("api"), "main", crate::fixtures::MERGED));
        assert_eq!(asked(found), None);
    }

    #[test]
    fn branches_listed_in_another_order_are_no_news() {
        let mut m = stacked_branch_fixture();
        let root = m
            .selected()
            .and_then(|(r, _)| r.key().root().cloned())
            .expect("repo root");
        let mut names: Vec<String> = (10..80).map(|i| format!("b-{i}")).collect();
        let mut asked = |names: &[String]| {
            let refs = crate::fixtures::refs(names.iter().map(String::as_str));
            crate::fixtures::set_refs(&mut m, &root, refs);
            let asks = list_pull_requests(&mut m, Duration::MAX / 4);
            crate::fixtures::hear_pulls(&mut m, &root, Vec::new());
            asks.iter()
                .any(|e| matches!(e, Effect::ListPullRequests(ask) if ask.repo == root))
        };
        assert!(asked(&names));
        names.reverse();
        assert!(!asked(&names));
    }

    #[test]
    fn forge_disabled_emits_no_pull_or_check_requests() {
        let mut m = stacked_branch_fixture();
        m.pulls.set_enabled(false);
        assert!(list_pull_requests(&mut m, Duration::ZERO).is_empty());
        m.show_tab(ChangesTab::Branches);
        update(&mut m, key(KeyCode::Char('3')));
        assert!(request_pull_checks(&mut m).is_empty());
        assert!(m.selected_branch_pr().is_none());
    }

    fn make_test_pr(
        number: u64,
        branch: agent_core::names::BranchName,
        base: &str,
        state: agent_core::ports::PullRequestState,
    ) -> agent_core::ports::BranchPullRequest {
        agent_core::ports::BranchPullRequest {
            pr: agent_core::names::PullRequest {
                owner: "acme".into(),
                repo: "api".into(),
                number,
            },
            head: agent_core::ports::PullRequestHead {
                branch,
                cross_repository: false,
            },
            head_sha: agent_core::testing::sha("a1"),
            base: Some(base.parse().expect("valid")),
            state,
            checks: None,
            review: None,
            title: format!("PR {number}"),
            url: crate::fixtures::link(&format!("https://github.com/acme/api/pull/{number}")),
            stack: None,
        }
    }

    fn branch_inspector_with_checks_and_threads() -> (Model, SessionName) {
        use agent_core::names::BranchName;
        use agent_core::ports::{
            CheckState, Checks, Maturity, Partial, PullCheck, PullChecks, PullRequestState,
            ReviewThread,
        };

        let mut m = stacked_branch_fixture();
        let agent = name("obs-layout-4");
        let root = m
            .selected()
            .and_then(|(r, _)| r.key().root().cloned())
            .expect("repo root");
        let parent_br: BranchName = "parent-base".parse().expect("valid");
        let feature_br: BranchName = "feature".parse().expect("valid");
        let refs = crate::fixtures::refs(["parent-base", "feature"]);
        crate::fixtures::set_refs(&mut m, &root, refs);
        let pr41_obj = make_test_pr(
            41,
            feature_br.clone(),
            "parent-base",
            PullRequestState::Open(Maturity::Ready),
        );
        let pr41 = pr41_obj.pr.clone();
        crate::fixtures::answer_pulls(
            &mut m,
            &root,
            [parent_br.clone(), feature_br],
            vec![
                make_test_pr(40, parent_br, "main", crate::fixtures::MERGED),
                pr41_obj,
            ],
        );
        crate::fixtures::read_checks(
            &mut m,
            &pr41,
            PullChecks {
                checks: Checks::Listed {
                    left_out: 0,
                    read: vec![PullCheck {
                        name: "unit-tests".into(),
                        state: CheckState::Failing,
                        url: Some(crate::fixtures::link("https://ci.example/runs/41")),
                        summary: Some("2 failed".into()),
                    }],
                },
                threads: Partial::whole(vec![ReviewThread {
                    path: Some(PathBuf::from("src/auth.rs")),
                    line: Some(12),
                    author: "alice".into(),
                    body: "Handle expired tokens".into(),
                    url: Some(crate::fixtures::link(
                        "https://github.com/acme/api/pull/41#discussion_r1",
                    )),
                    resolved: false,
                }]),
            },
        );
        m.size = ratatui::layout::Rect::new(0, 0, 120, 40);
        m.show_tab(ChangesTab::Branches);
        update(&mut m, key(KeyCode::Char('3')));
        let branch_key = m.hovered_document().expect("branch doc").0;
        let rested = m.clock.after(crate::document::REST);
        let _ = tick_at(&mut m, rested);
        m.docs.loaded(
            &branch_key,
            Ok(crate::document::Doc::Branch(agent_core::ports::BranchLog {
                base: None,
                commits: vec![commit("abc1234", "Fix")],
                uncommitted: Vec::new(),
            })),
            m.clock.mono(),
        );
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).expect("terminal");
        resized(&mut m, ratatui::layout::Rect::new(0, 0, 120, 40));
        crate::view::paint(&mut terminal, &mut m, &[]).expect("draws");
        m.focus_document();
        m.refresh_reply();
        (m, agent)
    }

    #[test]
    fn a_branchs_checks_and_threads_are_quoted_opened_and_copied() {
        use crate::model::{Overlay, Recipient};
        use crate::track::Compose;

        let (mut m, agent) = branch_inspector_with_checks_and_threads();
        let find_row = |m: &Model, pred: fn(&crate::review::LineKind) -> bool| {
            m.docs
                .lines()
                .iter()
                .position(|l| pred(&l.kind))
                .expect("expected row")
        };
        let check_idx = find_row(&m, |k| matches!(k, crate::review::LineKind::Check { .. }));
        let thread_idx = find_row(&m, |k| matches!(k, crate::review::LineKind::Thread { .. }));
        let compose_quote = |m: &Model| match m.tracked(&agent).and_then(|t| t.compose.as_ref()) {
            Some(Compose::Editing(content)) => content.quote().map(|q| q.as_str().to_string()),
            _ => None,
        };

        let cases = [
            (
                check_idx,
                "CI `unit-tests` (fail): 2 failed",
                "https://ci.example/runs/41",
                "https://ci.example/runs/41",
            ),
            (
                thread_idx,
                "Review (src/auth.rs:12) @alice: Handle expired tokens",
                "https://github.com/acme/api/pull/41#discussion_r1",
                "https://github.com/acme/api/pull/41#discussion_r1",
            ),
        ];
        for (idx, expected_quote, expected_copy, expected_url) in cases {
            m.diff_view.cursor = idx;
            m.refresh_reply();
            assert_eq!(
                crate::keymap::Situation::of(&m).reply,
                crate::keymap::Quoting::Yes
            );
            let on_enter = update(&mut m, key(KeyCode::Enter));
            assert!(on_enter.iter().all(|e| !matches!(e, Effect::OpenUrl(_))));
            let on_open = update(&mut m, key(KeyCode::Char('o')));
            assert!(
                on_open
                    .iter()
                    .any(|e| matches!(e, Effect::OpenUrl(u) if u.as_str() == expected_url))
            );
            let on_copy = update(&mut m, key(KeyCode::Char('y')));
            assert!(
                on_copy
                    .iter()
                    .any(|e| matches!(e, Effect::Copy(t) if t == expected_copy))
            );
            let _ = update(&mut m, key(KeyCode::Char('s')));
            assert!(matches!(
                &m.overlay,
                Overlay::Talk(Recipient::Agent(to)) if *to == agent
            ));
            assert_eq!(compose_quote(&m).as_deref(), Some(expected_quote));
            m.overlay = Overlay::None;
        }
    }

    #[test]
    fn plus_and_underscore_switch_the_screen_mode_and_the_panels_keep_the_keys() {
        let mut m = crate::fixtures::fleet(10);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        update(&mut m, key(KeyCode::Char('3')));
        update(&mut m, key(KeyCode::Char('+')));
        assert_eq!(m.screen, Screen::Full);
        assert!(matches!(m.panel, Panel::Changes), "the focus stays");
        update(&mut m, key(KeyCode::Char('j')));
        assert_eq!(crate::fixtures::on_changes_row(&m), Some(1));
        update(&mut m, key(KeyCode::Char('_')));
        assert_eq!(m.screen, Screen::Split);
    }

    fn set_state(m: &mut Model, agent: &str, state: agent_core::activity::State, events: u64) {
        let mut activity = reported(state, 5);
        activity.events = events;
        m.activities
            .get_or_insert_default()
            .insert(name(agent), activity);
    }

    fn working() -> agent_core::activity::State {
        agent_core::activity::State::Working { tools: Vec::new() }
    }

    fn done() -> agent_core::activity::State {
        agent_core::activity::State::Done { summary: None }
    }

    fn replies(effects: &[Effect]) -> Vec<String> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Job(Job::Reply { prompt, .. }) => Some(prompt.as_str().to_string()),
                _ => None,
            })
            .collect()
    }

    fn talk_to(m: &mut Model, agent: &str, text: &str) -> Vec<Effect> {
        m.set_cursor(Cursor::Entry(name(agent)));
        update(m, key(KeyCode::Char('s')));
        assert!(matches!(m.overlay, Overlay::Talk(_)), "the box opens");
        type_text(m, text);
        update(m, key(KeyCode::Enter))
    }

    fn worker_says(m: &mut Model, effects: &[Effect], result: Result<(), SendError>) {
        let (to, ticket) = effects
            .iter()
            .find_map(|e| match e {
                Effect::Job(Job::Reply { to, ticket, .. }) => Some((to.clone(), *ticket)),
                _ => None,
            })
            .expect("a message went to the worker");
        update(m, Msg::Sent { to, ticket, result });
    }

    fn delivered(m: &mut Model, agent: &str) {
        let Some(Compose::Sending { ticket, .. }) =
            m.tracked(&name(agent)).and_then(|t| t.compose.as_ref())
        else {
            panic!("a message is with the worker");
        };
        let ticket = *ticket;
        update(
            m,
            Msg::Sent {
                to: name(agent),
                ticket,
                result: Ok(()),
            },
        );
    }

    fn composing(m: &Model, agent: &str) -> Option<(Option<String>, String)> {
        match m.tracked(&name(agent))?.compose.as_ref()? {
            Compose::Editing(content) => Some((
                content.quote().map(|q| q.as_str().to_string()),
                content.text().as_str().to_string(),
            )),
            Compose::Sending { .. } => None,
        }
    }

    #[test]
    fn t_opens_the_message_box_from_every_panel_whatever_the_agent_is_doing() {
        let mut m = crate::fixtures::fleet(10);
        m.set_cursor(Cursor::Entry(name("auth-refresh-2")));
        set_state(&mut m, "auth-refresh-2", working(), 1);
        for panel in [None, Some('2'), Some('3')] {
            if let Some(panel) = panel {
                update(&mut m, key(KeyCode::Char(panel)));
            }
            update(&mut m, key(KeyCode::Char('s')));
            assert!(
                matches!(&m.overlay, Overlay::Talk(Recipient::Agent(to)) if to.as_str() == "auth-refresh-2"),
                "{:?}",
                m.panel
            );
            update(&mut m, key(KeyCode::Esc));
        }
        update(&mut m, key(KeyCode::Char('z')));
        assert!(matches!(m.overlay, Overlay::None), "z is free");
    }

    #[test]
    fn t_refuses_agents_that_report_nothing_or_are_not_running() {
        let mut m = two_live();
        m.set_cursor(Cursor::Entry(name("fix")));
        update(&mut m, key(KeyCode::Char('s')));
        assert!(matches!(m.overlay, Overlay::None));
        assert!(
            m.status
                .as_ref()
                .is_some_and(|s| s.text.contains("hasn't reported through hooks")),
            "says why"
        );
        let mut m = model(&[]);
        m.set_cursor(Cursor::Entry(name("api")));
        update(&mut m, key(KeyCode::Char('s')));
        assert!(matches!(m.overlay, Overlay::None), "exited");
    }

    #[test]
    fn a_message_to_a_finished_agent_is_sent_now() {
        let mut m = crate::fixtures::fleet(10);
        set_state(&mut m, "auth-refresh-2", done(), 1);
        let effects = talk_to(&mut m, "auth-refresh-2", "rebase");
        assert_eq!(replies(&effects), ["rebase"]);
        assert!(matches!(m.overlay, Overlay::None));
    }

    #[test]
    fn a_message_to_a_working_agent_is_typed_at_once() {
        let mut m = crate::fixtures::fleet(10);
        set_state(&mut m, "auth-refresh-2", working(), 1);
        let effects = talk_to(&mut m, "auth-refresh-2", "rebase");
        assert_eq!(replies(&effects), ["rebase"], "the harness queues it");
    }

    #[test]
    fn a_message_to_a_delegating_agent_is_typed_at_once() {
        let mut m = crate::fixtures::fleet(10);
        set_state(
            &mut m,
            "auth-refresh-2",
            agent_core::activity::State::Delegating,
            1,
        );
        assert_eq!(
            replies(&talk_to(&mut m, "auth-refresh-2", "rebase")),
            ["rebase"]
        );
    }

    #[test]
    fn a_message_to_an_asking_agent_is_refused_and_keeps_its_text_in_the_box() {
        let mut m = crate::fixtures::fleet(10);
        crate::fixtures::ask(&mut m, AGENT);
        let effects = talk_to(&mut m, AGENT, "rebase");
        assert_eq!(replies(&effects), Vec::<String>::new(), "a prompt is open");
        assert!(matches!(m.overlay, Overlay::Talk(_)), "the box stays open");
        assert_eq!(composing(&m, AGENT), Some((None, "rebase".into())));
        assert_eq!(status(&m), format!("{AGENT} is asking · attach to answer"));
    }

    #[test]
    fn a_refused_message_is_not_sent_later_when_the_question_is_answered() {
        let mut m = crate::fixtures::fleet(10);
        crate::fixtures::ask(&mut m, AGENT);
        talk_to(&mut m, AGENT, "rebase");
        update(&mut m, key(KeyCode::Esc));
        let mut answered = reported(working(), 0);
        answered.events = 2;
        let effects = update(
            &mut m,
            Msg::Activities(HashMap::from([(name(AGENT), answered)])),
        );
        assert_eq!(replies(&effects), Vec::<String>::new());
        assert_eq!(replies(&tick(&mut m)), Vec::<String>::new());
    }

    #[test]
    fn enter_in_the_box_again_sends_once_the_question_is_answered() {
        let mut m = crate::fixtures::fleet(10);
        crate::fixtures::ask(&mut m, AGENT);
        talk_to(&mut m, AGENT, "rebase");
        let mut answered = reported(working(), 0);
        answered.events = 2;
        update(
            &mut m,
            Msg::Activities(HashMap::from([(name(AGENT), answered)])),
        );
        assert_eq!(replies(&update(&mut m, key(KeyCode::Enter))), ["rebase"]);
        assert!(matches!(m.overlay, Overlay::None));
    }

    #[test]
    fn a_message_goes_at_once_while_a_tool_has_just_started() {
        let mut m = crate::fixtures::fleet(10);
        let mut activity = reported(working(), 5);
        activity.state = State::Working {
            tools: vec![agent_core::activity::Tool {
                id: agent_core::activity::ToolId::new("t1"),
                name: "Bash".into(),
                target: None,
                since: m.clock.wall(),
            }],
        };
        m.activities
            .get_or_insert_default()
            .insert(name(AGENT), activity);
        assert_eq!(replies(&talk_to(&mut m, AGENT, "rebase")), ["rebase"]);
    }

    #[test]
    fn messages_in_a_row_each_go_at_once_commands_included() {
        let mut m = crate::fixtures::fleet(10);
        set_state(&mut m, AGENT, working(), 1);
        for text in ["first", "/model", "second"] {
            assert_eq!(replies(&talk_to(&mut m, AGENT, text)), [text]);
            delivered(&mut m, AGENT);
        }
    }

    fn status(m: &Model) -> String {
        m.status
            .as_ref()
            .map(|s| s.text.clone())
            .unwrap_or_default()
    }

    #[test]
    fn enter_in_the_box_always_says_what_happened() {
        let mut m = crate::fixtures::fleet(10);
        set_state(&mut m, AGENT, working(), 1);
        let effects = talk_to(&mut m, AGENT, "rebase");
        worker_says(&mut m, &effects, Ok(()));
        assert_eq!(status(&m), format!("sent to {AGENT}"));
        assert_eq!(
            composing(&m, AGENT),
            None,
            "nothing is kept once it is typed"
        );

        let mut m = crate::fixtures::fleet(10);
        crate::fixtures::ask(&mut m, AGENT);
        talk_to(&mut m, AGENT, "rebase");
        assert_eq!(status(&m), format!("{AGENT} is asking · attach to answer"));

        let mut m = crate::fixtures::fleet(10);
        set_state(&mut m, AGENT, done(), 1);
        let effects = talk_to(&mut m, AGENT, "");
        assert!(effects.is_empty());
        assert!(matches!(m.overlay, Overlay::Talk(_)), "the box stays");
        assert!(status(&m).contains("type something"));
    }

    #[test]
    fn pasted_text_lands_in_the_message_box() {
        let mut m = crate::fixtures::fleet(10);
        set_state(&mut m, AGENT, done(), 1);
        m.set_cursor(Cursor::Entry(name(AGENT)));
        update(&mut m, key(KeyCode::Char('s')));
        update(&mut m, Msg::Paste("rebase\r\nonto main".into()));
        let effects = update(&mut m, key(KeyCode::Enter));
        assert_eq!(replies(&effects), ["rebase\nonto main"]);
    }

    #[test]
    fn a_booting_record_is_refused_within_the_quiet_time() {
        let mut m = crate::fixtures::fleet(10);
        let mut a = reported(done(), 1);
        a.session = crate::fixtures::launched(Duration::from_secs(1));
        report(&mut m, a);
        assert_eq!(
            replies(&talk_to(&mut m, AGENT, "rebase")),
            Vec::<String>::new()
        );
        assert_eq!(replies(&tick(&mut m)), Vec::<String>::new());
    }

    #[test]
    fn a_launched_agent_shows_as_starting_until_it_reports_or_the_launch_is_given_up_on() {
        use crate::model::AgentStatus;
        use agent_core::activity::{Launched, MainEvent, Reported};
        let status_of = |m: &Model| {
            let (_, entry) = m
                .snapshot()
                .and_then(|s| s.entry(&name(AGENT)))
                .expect("listed");
            m.status(entry)
        };
        let mut m = crate::fixtures::fleet(10);
        let mut launched = Activity::next(
            None,
            Reported::main(MainEvent::Launched(Launched::Marked)),
            m.clock.wall() - Duration::from_secs(1),
        );
        launched.events = 1;
        report(&mut m, launched);
        assert!(
            matches!(status_of(&m), AgentStatus::Starting { .. }),
            "{:?}",
            status_of(&m)
        );

        let expired = m.clock.after(agent_core::activity::LAUNCH_GRACE);
        tick_at(&mut m, expired);
        assert_eq!(
            status_of(&m),
            AgentStatus::Idle,
            "a launch that reported nothing isn't working"
        );
    }

    #[test]
    fn the_card_and_the_send_refusal_agree_on_a_session_that_just_reported_starting() {
        use crate::model::AgentStatus;
        let mut m = crate::fixtures::fleet(10);
        let mut booted = reported(State::Idle, 1);
        booted.session = crate::fixtures::booting();
        booted.heard = m.clock.wall();
        report(&mut m, booted);
        let (_, entry) = m
            .snapshot()
            .and_then(|s| s.entry(&name(AGENT)))
            .expect("listed");
        assert!(matches!(m.status(entry), AgentStatus::Starting { .. }));
        assert_eq!(
            m.hold(&name(AGENT)),
            Some(agent_core::activity::Hold::Booting)
        );

        let quiet = m.clock.after(agent_core::activity::BOOT_QUIET);
        tick_at(&mut m, quiet);
        let (_, entry) = m
            .snapshot()
            .and_then(|s| s.entry(&name(AGENT)))
            .expect("listed");
        assert_eq!(m.status(entry), AgentStatus::Idle);
        assert_eq!(m.hold(&name(AGENT)), None);
    }

    #[test]
    fn an_agent_delegating_to_subagents_that_all_went_quiet_says_so_not_handing_back() {
        use crate::model::{AgentStatus, Doing};
        use agent_core::activity::{Launch, Subagent};
        let mut m = crate::fixtures::fleet(10);
        let mut a = reported(State::Delegating, 700);
        a.subagents.insert(
            AgentId::new("s"),
            Subagent::running(
                "general-purpose",
                None,
                Launch::Background,
                m.clock.wall() - Duration::from_secs(600),
            ),
        );
        report(&mut m, a);
        let (_, entry) = m
            .snapshot()
            .and_then(|s| s.entry(&name(AGENT)))
            .expect("listed");
        let AgentStatus::Working { doing, .. } = m.status(entry) else {
            panic!("working");
        };
        assert!(matches!(doing, Doing::Lost(n) if n.get() == 1), "{doing:?}");
    }

    #[test]
    fn a_failed_send_keeps_the_text_for_the_next_s_and_says_why_as_an_error() {
        let mut m = crate::fixtures::fleet(10);
        set_state(&mut m, AGENT, done(), 1);
        let effects = talk_to(&mut m, AGENT, "rebase onto main");
        worker_says(
            &mut m,
            &effects,
            Err(SendError::Failed(Cause::message("no pty".into()))),
        );
        assert!(
            matches!(m.overlay, Overlay::None),
            "nothing reopens on its own"
        );
        assert_eq!(
            composing(&m, AGENT),
            Some((None, "rebase onto main".into()))
        );
        let said = m.status.as_ref().expect("a status");
        assert_eq!(said.kind, StatusKind::Error);
        assert!(said.text.contains("no pty") && said.text.contains("s to edit"));
        update(&mut m, key(KeyCode::Char('s')));
        assert_eq!(talk_of(&m), Some((None, "rebase onto main")));
    }

    #[test]
    fn a_refusal_from_the_worker_opens_nothing_and_is_an_info_not_an_error() {
        let mut m = crate::fixtures::fleet(10);
        set_state(&mut m, AGENT, done(), 1);
        let effects = talk_to(&mut m, AGENT, "rebase");
        assert!(matches!(m.overlay, Overlay::None));
        worker_says(&mut m, &effects, Err(SendError::Held(Hold::Asking)));
        assert!(matches!(m.overlay, Overlay::None));
        let said = m.status.as_ref().expect("a status");
        assert_eq!(said.kind, StatusKind::Info);
        assert_eq!(
            said.text,
            format!("{AGENT} is asking · not sent, s to edit")
        );
        assert_eq!(composing(&m, AGENT), Some((None, "rebase".into())));
    }

    #[test]
    fn a_refusal_while_another_overlay_is_open_leaves_it_and_keeps_the_text_for_the_next_s() {
        let mut m = crate::fixtures::fleet(10);
        set_state(&mut m, AGENT, done(), 1);
        let effects = talk_to(&mut m, AGENT, "rebase");
        m.overlay = Overlay::Help(HelpState::default());
        worker_says(&mut m, &effects, Err(SendError::Held(Hold::Asking)));
        assert!(matches!(m.overlay, Overlay::Help(_)), "left alone");
        update(&mut m, key(KeyCode::Esc));
        m.set_cursor(Cursor::Entry(name(AGENT)));
        update(&mut m, key(KeyCode::Char('s')));
        assert_eq!(talk_of(&m), Some((None, "rebase")));
    }

    #[test]
    fn s_while_a_message_is_with_the_worker_shows_it_sending_and_a_stale_answer_is_ignored() {
        let mut m = crate::fixtures::fleet(10);
        set_state(&mut m, AGENT, working(), 1);
        let first = talk_to(&mut m, AGENT, "one");
        update(&mut m, key(KeyCode::Char('s')));
        assert!(
            matches!(m.overlay, Overlay::Talk(_)),
            "the box shows it sending"
        );
        update(&mut m, key(KeyCode::Char('x')));
        assert!(
            matches!(m.tracked(&name(AGENT)).and_then(|t| t.compose.as_ref()), Some(Compose::Sending { content, .. }) if content.text().as_str() == "one"),
            "typing changes nothing while it is with the worker"
        );

        let other = m.ticket();
        update(
            &mut m,
            Msg::Sent {
                to: name(AGENT),
                ticket: other,
                result: Err(SendError::Held(Hold::Asking)),
            },
        );
        assert!(matches!(
            m.tracked(&name(AGENT)).and_then(|t| t.compose.as_ref()),
            Some(Compose::Sending { .. })
        ));
        worker_says(&mut m, &first, Ok(()));
        update(&mut m, key(KeyCode::Esc));

        assert_eq!(replies(&talk_to(&mut m, AGENT, "two")), ["two"]);
    }

    #[test]
    fn ctrl_u_cannot_cancel_a_message_that_may_still_be_typed_and_its_answer_closes_the_box() {
        let mut m = crate::fixtures::fleet(10);
        set_state(&mut m, AGENT, working(), 1);
        m.track(&name(AGENT)).draft = vec![drafted("a.rs", "+x")];
        let effects = talk_to(&mut m, AGENT, "one");
        update(&mut m, key(KeyCode::Char('s')));
        update(&mut m, key_with(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(status(&m), "sending · can't cancel");
        assert!(matches!(m.overlay, Overlay::Talk(_)), "still showing it");
        assert!(matches!(
            m.tracked(&name(AGENT)).and_then(|t| t.compose.as_ref()),
            Some(Compose::Sending { comments, .. }) if comments.len() == 1
        ));
        worker_says(&mut m, &effects, Ok(()));
        assert!(matches!(m.overlay, Overlay::None), "it was typed");
        assert_eq!(m.drafted(), 0);
    }

    fn open_box(m: &mut Model) {
        set_state(m, AGENT, working(), 1);
        m.set_cursor(Cursor::Entry(name(AGENT)));
        update(m, key(KeyCode::Char('s')));
    }

    #[test]
    fn alt_enter_ctrl_j_and_shift_enter_add_a_line_and_plain_enter_sends() {
        for (code, modifiers) in [
            (KeyCode::Enter, KeyModifiers::ALT),
            (KeyCode::Char('j'), KeyModifiers::CONTROL),
            (KeyCode::Enter, KeyModifiers::SHIFT),
        ] {
            let mut m = crate::fixtures::fleet(10);
            open_box(&mut m);
            type_text(&mut m, "one");
            assert!(
                update(&mut m, key_with(code, modifiers)).is_empty(),
                "{code:?}"
            );
            type_text(&mut m, "two");
            assert_eq!(
                talk_of(&m),
                Some((None, "one\ntwo")),
                "{code:?} {modifiers:?}"
            );
            assert!(matches!(m.overlay, Overlay::Talk(_)), "still writing");
            let sent = update(&mut m, key(KeyCode::Enter));
            assert_eq!(replies(&sent), ["one\ntwo"], "{code:?} {modifiers:?}");
        }
    }

    #[test]
    fn a_message_of_several_lines_is_sent_with_its_newlines() {
        let mut m = crate::fixtures::fleet(10);
        open_box(&mut m);
        update(&mut m, Msg::Paste("a\r\nb\rc".into()));
        update(&mut m, key_with(KeyCode::Enter, KeyModifiers::ALT));
        type_text(&mut m, "d");
        assert_eq!(
            replies(&update(&mut m, key(KeyCode::Enter))),
            ["a\nb\nc\nd"]
        );
    }

    #[test]
    fn the_caret_moves_through_the_message_and_typing_and_backspace_act_at_it() {
        let mut m = crate::fixtures::fleet(10);
        open_box(&mut m);
        type_text(&mut m, "ac");
        update(&mut m, key(KeyCode::Left));
        type_text(&mut m, "b");
        assert_eq!(talk_of(&m), Some((None, "abc")));
        update(&mut m, key(KeyCode::Right));
        update(&mut m, key(KeyCode::Right));
        update(&mut m, key(KeyCode::Left));
        update(&mut m, key(KeyCode::Backspace));
        assert_eq!(talk_of(&m), Some((None, "ac")));
        update(&mut m, Msg::Paste("X\nY".into()));
        assert_eq!(talk_of(&m), Some((None, "aX\nYc")));
    }

    #[test]
    fn backspace_at_the_start_of_a_line_joins_it_to_the_one_above() {
        let mut m = crate::fixtures::fleet(10);
        open_box(&mut m);
        type_text(&mut m, "one");
        update(&mut m, key_with(KeyCode::Enter, KeyModifiers::ALT));
        type_text(&mut m, "two");
        for _ in 0..3 {
            update(&mut m, key(KeyCode::Left));
        }
        update(&mut m, key(KeyCode::Backspace));
        assert_eq!(talk_of(&m), Some((None, "onetwo")));
    }

    #[test]
    fn up_and_down_move_the_caret_between_wrapped_rows_of_the_box() {
        let mut m = crate::fixtures::fleet(10);
        m.size = ratatui::layout::Rect::new(0, 0, 40, 30);
        open_box(&mut m);
        assert_eq!(
            crate::view::talk_room(m.size).map(|room| room.columns),
            crate::typed::Columns::new(30)
        );
        let first = "a".repeat(29);
        type_text(&mut m, &format!("{first} bcd"));
        update(&mut m, key(KeyCode::Up));
        type_text(&mut m, "X");
        assert_eq!(
            talk_of(&m),
            Some((None, format!("aaaX{} bcd", &first[3..]).as_str()))
        );
        update(&mut m, key(KeyCode::Down));
        type_text(&mut m, "Y");
        assert_eq!(
            talk_of(&m),
            Some((None, format!("aaaX{} bcdY", &first[3..]).as_str()))
        );
    }

    #[test]
    fn up_inside_the_rows_in_view_moves_the_caret_and_scrolls_only_at_the_edge() {
        let mut m = crate::fixtures::fleet(10);
        m.size = ratatui::layout::Rect::new(0, 0, 100, 24);
        open_box(&mut m);
        let lines: Vec<String> = (1..=20).map(|n| n.to_string()).collect();
        update(&mut m, Msg::Paste(lines.join("\n")));
        let top = |m: &Model| match m.tracked(&name(AGENT)).and_then(|t| t.compose.as_ref()) {
            Some(Compose::Editing(content)) => content.text().top(),
            _ => panic!("the box is open"),
        };
        assert_eq!(top(&m), 8, "twelve rows end at the caret's row");
        for _ in 0..11 {
            update(&mut m, key(KeyCode::Up));
        }
        assert_eq!(top(&m), 8, "the caret moved inside the rows in view");
        update(&mut m, key(KeyCode::Up));
        assert_eq!(top(&m), 7, "it scrolled when the caret left them");
    }

    #[test]
    fn home_end_delete_and_word_keys_edit_the_line_at_the_caret() {
        let mut m = crate::fixtures::fleet(10);
        open_box(&mut m);
        type_text(&mut m, "one two three");
        update(&mut m, key_with(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(talk_of(&m), Some((None, "one two ")));
        update(&mut m, key_with(KeyCode::Backspace, KeyModifiers::ALT));
        assert_eq!(talk_of(&m), Some((None, "one ")));
        update(&mut m, key_with(KeyCode::Backspace, KeyModifiers::CONTROL));
        assert_eq!(talk_of(&m), Some((None, "")));
        type_text(&mut m, "abc");
        update(&mut m, key(KeyCode::Home));
        update(&mut m, key(KeyCode::Delete));
        assert_eq!(talk_of(&m), Some((None, "bc")));
        update(&mut m, key(KeyCode::End));
        type_text(&mut m, "d");
        update(&mut m, key_with(KeyCode::Char('a'), KeyModifiers::CONTROL));
        type_text(&mut m, "^");
        update(&mut m, key(KeyCode::End));
        type_text(&mut m, "$");
        assert_eq!(talk_of(&m), Some((None, "^bcd$")));
    }

    #[test]
    fn a_box_with_no_room_yet_still_takes_text_and_ignores_the_row_keys() {
        let mut m = crate::fixtures::fleet(10);
        open_box(&mut m);
        m.size = ratatui::layout::Rect::default();
        type_text(&mut m, "ab");
        update(&mut m, key(KeyCode::Up));
        update(&mut m, key(KeyCode::Down));
        type_text(&mut m, "c");
        assert_eq!(talk_of(&m), Some((None, "abc")));
    }

    #[test]
    fn the_comment_box_edits_at_the_caret_with_the_same_keys() {
        let mut m = crate::fixtures::fleet(10);
        m.overlay = Overlay::Comment(CommentDraft {
            to: name(AGENT),
            lines: Vec::new(),
            text: Message::default(),
            rev: None,
        });
        for c in "ad".chars() {
            update(&mut m, key(KeyCode::Char(c)));
        }
        update(&mut m, key(KeyCode::Left));
        update(&mut m, key(KeyCode::Char('b')));
        update(&mut m, key(KeyCode::Char('c')));
        update(&mut m, key(KeyCode::Right));
        update(&mut m, key_with(KeyCode::Backspace, KeyModifiers::CONTROL));
        assert!(
            matches!(&m.overlay, Overlay::Comment(CommentDraft { text, .. }) if text.as_str() == ""),
        );
    }

    #[test]
    fn ctrl_u_clears_the_whole_multi_line_message() {
        let mut m = crate::fixtures::fleet(10);
        open_box(&mut m);
        type_text(&mut m, "one");
        update(&mut m, key_with(KeyCode::Enter, KeyModifiers::ALT));
        update(&mut m, key_with(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(talk_of(&m), Some((None, "")));
    }

    #[test]
    fn quitting_asks_about_a_message_being_written_or_sent_not_about_an_empty_box() {
        let mut m = crate::fixtures::fleet(10);
        set_state(&mut m, AGENT, working(), 1);
        m.set_cursor(Cursor::Entry(name(AGENT)));
        update(&mut m, key(KeyCode::Char('s')));
        update(&mut m, key(KeyCode::Esc));
        assert!(matches!(
            update(&mut m, key(KeyCode::Char('q'))).as_slice(),
            [Effect::Quit]
        ));
        talk_to(&mut m, AGENT, "one");
        update(&mut m, key(KeyCode::Char('q')));
        assert!(matches!(
            m.overlay,
            Overlay::Confirm(Confirm::Quit(Unsent {
                comments: 0,
                messages: 1,
                restarts: 0
            }))
        ));
        update(&mut m, key(KeyCode::Esc));
        delivered(&mut m, AGENT);
        m.set_cursor(Cursor::Entry(name(AGENT)));
        update(&mut m, key(KeyCode::Char('s')));
        type_text(&mut m, "half");
        update(&mut m, key(KeyCode::Esc));
        update(&mut m, key(KeyCode::Char('q')));
        assert!(matches!(
            m.overlay,
            Overlay::Confirm(Confirm::Quit(Unsent { messages: 1, .. }))
        ));
    }

    #[test]
    fn an_agent_that_goes_takes_its_box_and_says_what_it_dropped_without_a_phantom_record() {
        let mut m = crate::fixtures::fleet(10);
        let gone = name("removed-agent");
        m.track(&gone).compose = Some(Compose::Editing(Content::Written {
            quote: None,
            text: "unsent".into(),
        }));
        m.overlay = Overlay::Talk(Recipient::Agent(gone.clone()));
        m.track(&gone).listed();
        forget_gone(&mut m);
        assert!(matches!(m.overlay, Overlay::None));
        assert!(m.tracked(&gone).is_none());
        assert_eq!(
            status(&m),
            "removed-agent is gone · dropped the message for it"
        );

        update(&mut m, Msg::Paste("late".into()));
        m.overlay = Overlay::Talk(Recipient::Agent(gone.clone()));
        update(&mut m, key(KeyCode::Char('x')));
        update(&mut m, Msg::Paste("late".into()));
        assert!(m.tracked(&gone).is_none(), "no record is made for it");
    }

    #[test]
    fn esc_keeps_what_was_typed_for_the_next_s_and_ctrl_u_clears_it() {
        let mut m = crate::fixtures::fleet(10);
        set_state(&mut m, AGENT, working(), 1);
        m.set_cursor(Cursor::Entry(name(AGENT)));
        update(&mut m, key(KeyCode::Char('s')));
        type_text(&mut m, "half a thou");
        update(&mut m, key(KeyCode::Esc));
        assert!(matches!(m.overlay, Overlay::None));
        update(&mut m, key(KeyCode::Char('s')));
        assert_eq!(talk_of(&m), Some((None, "half a thou")));
        update(&mut m, key_with(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(talk_of(&m), Some((None, "")));
        update(&mut m, key(KeyCode::Esc));
        assert_eq!(
            composing(&m, AGENT),
            None,
            "an empty box leaves nothing behind"
        );
    }

    fn drafted(path: &str, text: &str) -> crate::review::Comment {
        let line = crate::fixtures::line_info(path, text, 1);
        crate::review::Comment::on(&[&line], None, "Fix.").expect("a comment")
    }

    #[test]
    fn a_review_of_a_crlf_file_is_sent_clean_and_a_control_character_gets_its_own_message() {
        let mut m = crate::fixtures::fleet(10);
        let agent = "auth-refresh-2";
        set_state(&mut m, agent, done(), 1);
        m.track(&name(agent)).draft = vec![drafted("a.rs", "+let x = 1;\r")];
        let effects = talk_to(&mut m, agent, "");
        assert_eq!(replies(&effects).len(), 1);
        assert!(!replies(&effects)[0].contains('\r'));

        talk_to(&mut m, "obs-layout-4", "a\x1b[201~b");
        assert!(matches!(m.overlay, Overlay::Talk(_)));
        assert!(
            m.status
                .as_ref()
                .is_some_and(|s| s.text.contains("control character")),
            "{:?}",
            m.status.as_ref().map(|s| &s.text)
        );
        update(&mut m, key_with(KeyCode::Char('u'), KeyModifiers::CONTROL));
        update(&mut m, key(KeyCode::Esc));
        talk_to(&mut m, "obs-layout-4", "  ");
        assert!(
            m.status
                .as_ref()
                .is_some_and(|s| s.text.contains("type something first"))
        );
    }

    #[test]
    fn a_dismissed_empty_comment_leaves_no_draft_behind() {
        let mut m = crate::fixtures::fleet(10);
        let agent = name("auth-refresh-2");
        let line = crate::fixtures::line_info("a.rs", "+x", 1);
        add_comment(&mut m, &agent, &[line], "", None);
        assert_eq!(m.drafted(), 0);
    }

    #[test]
    fn a_comment_with_a_control_character_is_refused_and_keeps_its_box() {
        let mut m = crate::fixtures::fleet(10);
        let agent = name("auth-refresh-2");
        let line = crate::fixtures::line_info("a.rs", "+x", 1);
        add_comment(
            &mut m,
            &agent,
            &[line],
            "a\x1bb",
            Some(crate::review::Rev::Commit(sha("abc1234"))),
        );
        assert_eq!(m.drafted(), 0);
        assert!(
            matches!(&m.overlay, Overlay::Comment(CommentDraft { text, rev, .. })
                if text.as_str() == "a\x1bb" && *rev == Some(crate::review::Rev::Commit(sha("abc1234")))),
            "the box stays with its commit"
        );
        assert!(
            m.status
                .as_ref()
                .is_some_and(|s| s.text.contains("control character"))
        );
    }

    #[test]
    fn everything_known_about_an_agent_goes_with_it() {
        let mut m = crate::fixtures::fleet(10);
        let kept = name("auth-refresh-2");
        let gone = name("removed-agent");
        let facts = m.facts(&name("obs-layout-4")).expect("read").clone();
        for who in [&kept, &gone] {
            m.set_test_facts(who, Ok(facts.clone()));
            let now = m.clock;
            let tracked = m.track(who);
            let closed = HashSet::from(["src".into()]);
            tracked.collapsed.insert(TreeSource::Uncommitted, closed);
            tracked.draft = vec![drafted("a.rs", "+x")];
            tracked.inspection = Some(Inspection {
                events: None,
                unreported: crate::model::Unreported::default(),
                at: now.mono(),
                stacking: crate::model::Stacking::default(),
            });
            tracked.company = crate::fixtures::in_nvim();
            tracked.launched(now.wall());
            tracked.listed();
            m.set_log(
                (who.clone(), AgentId::new("s1")),
                Ok(Some(crate::log::fixtures::detail(Vec::new()))),
            );
        }
        forget_gone(&mut m);
        assert!(m.tracked(&kept).is_some());
        assert!(m.watched(&(kept.clone(), AgentId::new("s1"))).is_some());
        assert!(m.tracked(&gone).is_none(), "nothing about it is kept");
        assert!(m.agents.keys().all(|name| *name != gone));
        assert_eq!(*m.company(&gone), Company::Alone, "its windows go too");
        assert_eq!(*m.company(&kept), crate::fixtures::in_nvim());
    }

    #[test]
    fn a_launch_is_kept_until_its_session_has_been_listed_once() {
        let mut m = crate::fixtures::fleet(10);
        let slow = name("slow-checkout");
        let launched = m.clock.wall();
        m.track(&slow).launched(launched);
        forget_gone(&mut m);
        assert_eq!(
            m.tracked(&slow).map(|t| t.seen),
            Some(Seen::Pending {
                launched_at: launched
            }),
            "a snapshot without it yet keeps the launch"
        );

        m.track(&slow).listed();
        forget_gone(&mut m);
        assert!(m.tracked(&slow).is_none(), "gone once it has been listed");
    }

    #[test]
    fn a_launch_that_never_shows_up_is_dropped_after_a_while_and_says_what_it_took() {
        let mut m = crate::fixtures::fleet(10);
        let late = name("never-starts");
        let quiet = name("quiet-never-starts");
        let long_ago = m.clock.wall() - crate::track::PENDING_LAUNCH_FOR * 2;
        for who in [&late, &quiet] {
            m.track(who).launched(long_ago);
        }
        m.track(&late).draft = vec![drafted("a.rs", "+x")];
        forget_gone(&mut m);
        assert!(m.tracked(&late).is_none() && m.tracked(&quiet).is_none());
        assert!(
            status(&m).contains("never-starts never started")
                && status(&m).contains("dropped 1 drafted"),
            "{}",
            status(&m)
        );
        assert_eq!(m.drafted(), 0);
    }

    #[test]
    fn epochs_never_repeat_for_an_agent_removed_and_recreated() {
        let mut m = crate::fixtures::fleet(10);
        let facts = m.facts(&name("obs-layout-4")).expect("read").clone();
        let again = name("removed-agent");
        m.set_test_facts(&again, Ok(facts.clone()));
        let epoch = |m: &Model| {
            m.tracked(&again)
                .and_then(|t| t.facts.as_ref()?.last())
                .expect("read")
                .epoch
        };
        let first = epoch(&m);
        m.track(&again).listed();
        forget_gone(&mut m);
        assert!(m.tracked(&again).is_none());
        m.set_test_facts(&again, Ok(facts));
        assert!(epoch(&m) > first);
    }

    #[test]
    fn a_review_that_fails_to_send_gives_its_comments_back_and_one_that_sends_does_not() {
        let mut m = crate::fixtures::fleet(10);
        set_state(&mut m, AGENT, done(), 1);
        m.track(&name(AGENT)).draft = vec![drafted("a.rs", "+x")];
        let effects = talk_to(&mut m, AGENT, "");
        assert_eq!(m.drafted(), 0, "with the worker, so not in the draft");
        m.track(&name(AGENT)).draft = vec![drafted("b.rs", "+y")];
        worker_says(
            &mut m,
            &effects,
            Err(SendError::Failed(Cause::message("no pty".into()))),
        );
        let paths: Vec<_> = m
            .draft(&name(AGENT))
            .iter()
            .map(|c| c.path.to_string_lossy().into_owned())
            .collect();
        assert_eq!(paths, ["a.rs", "b.rs"], "back ahead of newer comments");

        for tracked in m.agents.values_mut() {
            tracked.draft.clear();
        }
        m.overlay = Overlay::None;
        m.track(&name(AGENT)).draft = vec![drafted("a.rs", "+x")];
        let effects = talk_to(&mut m, AGENT, "");
        worker_says(&mut m, &effects, Ok(()));
        assert_eq!(m.drafted(), 0, "delivered comments stay gone");
    }

    const AGENT: &str = "auth-refresh-2";

    fn report(m: &mut Model, mut activity: Activity) -> Vec<Effect> {
        activity.events = m.activity(&name(AGENT)).map_or(0, |a| a.events) + 1;
        update(m, Msg::Activities(HashMap::from([(name(AGENT), activity)])))
    }

    #[test]
    fn a_fresh_session_start_gets_quiet_time_for_a_startup_dialog() {
        let mut m = crate::fixtures::fleet(10);
        let mut booted = reported(done(), 1);
        booted.session = crate::fixtures::booting();
        report(&mut m, booted);
        assert_eq!(
            replies(&talk_to(&mut m, AGENT, "rebase")),
            Vec::<String>::new()
        );
        assert_eq!(m.hold(&name(AGENT)), Some(Hold::Booting));
        assert_eq!(
            status(&m),
            format!("{AGENT} is still booting · try again in a moment")
        );
        assert_eq!(composing(&m, AGENT), Some((None, "rebase".into())));
        let mut quiet = reported(done(), 6);
        quiet.session = crate::fixtures::booting();
        report(&mut m, quiet);
        assert_eq!(replies(&update(&mut m, key(KeyCode::Enter))), ["rebase"]);
    }

    #[test]
    fn q_with_drafted_comments_asks_before_quitting() {
        let mut m = crate::fixtures::fleet(10);
        assert!(matches!(
            update(&mut m, key(KeyCode::Char('q'))).as_slice(),
            [Effect::Quit]
        ));
        m.track(&name(AGENT)).draft = vec![drafted("a.rs", "+x")];
        assert!(update(&mut m, key(KeyCode::Char('q'))).is_empty());
        assert!(matches!(
            m.overlay,
            Overlay::Confirm(Confirm::Quit(Unsent {
                comments: 1,
                messages: 0,
                restarts: 0
            }))
        ));
        update(&mut m, key(KeyCode::Esc));
        assert!(matches!(m.overlay, Overlay::None));
        update(&mut m, key(KeyCode::Char('q')));
        assert!(matches!(
            update(&mut m, key(KeyCode::Char('y'))).as_slice(),
            [Effect::Quit]
        ));
    }

    #[test]
    fn v_opens_and_closes_the_peek_and_it_counts_as_the_terminal_being_visible() {
        let mut m = crate::fixtures::fleet(10);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        update(&mut m, key(KeyCode::Char('2')));
        assert!(!m.terminal_visible(), "[2] shows a document");
        update(&mut m, key(KeyCode::Char('v')));
        assert!(m.peeking());
        assert!(m.terminal_visible());
        update(&mut m, key(KeyCode::Char('v')));
        assert!(!m.peeking());
        update(&mut m, key(KeyCode::Char('v')));
        update(&mut m, key(KeyCode::Esc));
        assert!(!m.peeking());
        assert_eq!(m.panel, Panel::activity(), "Esc closed only the peek");
    }

    #[test]
    fn keys_do_not_reach_the_terminal_while_peeking() {
        let mut m = crate::fixtures::fleet(10);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        update(&mut m, key(KeyCode::Char('v')));
        let before = selected(&m);
        for c in ['j', 'k', 'x', 'q', 'd', 'n', 'G', 'p'] {
            let effects = update(&mut m, key(KeyCode::Char(c)));
            assert!(effects.is_empty(), "{c}");
        }
        assert!(m.peeking());
        assert!(matches!(m.focus(), Focus::Nav(_)));
        assert!(matches!(m.overlay, Overlay::None));
        assert_eq!(selected(&m), before);
    }

    #[test]
    fn t_in_the_peek_opens_the_box_and_the_peek_stays_behind_it() {
        let mut m = crate::fixtures::fleet(10);
        set_state(&mut m, "obs-layout-4", done(), 1);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        update(&mut m, key(KeyCode::Char('v')));
        update(&mut m, key(KeyCode::Char('s')));
        assert!(matches!(m.overlay, Overlay::Talk(_)));
        type_text(&mut m, "hi");
        let effects = update(&mut m, key(KeyCode::Enter));
        assert_eq!(replies(&effects), ["hi"]);
        assert!(m.peeking(), "back to the peek");
    }

    #[test]
    fn s_in_a_peek_over_a_log_sends_without_quoting_the_entry() {
        let (mut m, who) = reading_the_story();
        update(&mut m, key(KeyCode::Char('g')));
        assert!(m.reply.is_some(), "in [0] it quotes");
        update(&mut m, key(KeyCode::Char('v')));
        assert!(m.peek.is_some(), "the peek of {who} opens");
        assert!(m.reply.is_none());
        update(&mut m, key(KeyCode::Char('s')));
        assert_eq!(talk_of(&m), Some((None, "")));
    }

    #[test]
    fn i_and_enter_in_the_peek_enter_the_agent() {
        for code in [KeyCode::Char('i'), KeyCode::Enter] {
            let mut m = crate::fixtures::fleet(10);
            m.set_cursor(Cursor::Entry(name("obs-layout-4")));
            update(&mut m, key(KeyCode::Char('v')));
            let effects = update(&mut m, key(code));
            assert_eq!(checked_sessions(&m, &effects), ["obs-layout-4"], "{code:?}");
            let effects = crate::fixtures::sighted(&mut m, &[]);
            assert_eq!(
                crate::fixtures::attach_landings(&m, &effects),
                [Landing::Enter {
                    from: crate::model::Seat::Agents
                }],
                "{code:?}"
            );
            assert!(!m.peeking());
        }
    }

    #[test]
    fn e_on_a_subagent_row_opens_its_transcript_and_on_the_activity_row_the_checkout() {
        let mut m = delegating();
        update(&mut m, key(KeyCode::Char('2')));
        let effects = update(&mut m, key(KeyCode::Char('e')));
        assert!(
            matches!(effects.as_slice(), [Effect::Edit(Open::Checkout(_))]),
            "the activity row"
        );

        update(&mut m, key(KeyCode::Char('j')));
        let key_of = m.subagent_selected().expect("a subagent is selected");
        let effects = update(&mut m, key(KeyCode::Char('e')));
        assert!(edits(&effects) == 0, "not read yet");

        m.set_log(
            key_of,
            Ok(Some(agent_core::ports::Log {
                transcript: TranscriptRef::new("/p/s/subagents/agent-a1.jsonl"),
                ..crate::log::fixtures::detail(Vec::new())
            })),
        );
        let effects = update(&mut m, key(KeyCode::Char('e')));
        assert!(
            matches!(effects.as_slice(), [Effect::Edit(Open::File { root, file })]
                if root.ends_with("obs-layout-4")
                    && file == std::path::Path::new("/p/s/subagents/agent-a1.jsonl")),
        );
    }

    fn with_log(m: &mut Model, finished: bool) -> (SessionName, AgentId) {
        use crate::log::fixtures::{bash, detail, said};
        use agent_core::ports::{CallState, Summary};
        let (name, id) = m.subagent_selected().expect("a subagent is selected");
        let ok = || CallState::Done {
            summary: Summary::NoOutput,
            took: None,
        };
        let mut d = detail(vec![
            said("one"),
            bash("ls", ok()),
            said("two"),
            bash("pwd", ok()),
        ]);
        if finished {
            d.outcome = agent_core::ports::Outcome::Finished { report: None };
        }
        m.set_log((name.clone(), id.clone()), Ok(Some(d)));
        (name, id)
    }

    /// [0] focused on the log of the delegating agent's first subagent.
    fn reading_a_subagent(finished: bool) -> (Model, (SessionName, AgentId)) {
        let mut m = delegating();
        update(&mut m, key(KeyCode::Char('2')));
        update(&mut m, key(KeyCode::Char('j')));
        let subagent = with_log(&mut m, finished);
        update(&mut m, key(KeyCode::Char('0')));
        (m, subagent)
    }

    #[test]
    fn the_log_cursor_moves_by_entry_folds_and_opens_the_transcript_at_it() {
        let mut m = delegating();
        update(&mut m, key(KeyCode::Char('2')));
        update(&mut m, key(KeyCode::Char('j')));
        let key_ = with_log(&mut m, true);
        update(&mut m, key(KeyCode::Char('0')));
        let nav = |m: &Model| {
            m.watched(&key_)
                .map(|w| w.watch.nav.clone())
                .unwrap_or_default()
        };

        update(&mut m, key(KeyCode::Char('j')));
        assert_eq!(
            nav(&m).cursor,
            Some(EntryKey::Log(0)),
            "a finished log starts at the prompt, so one step is its first entry"
        );
        update(&mut m, key(KeyCode::Char('j')));
        update(&mut m, key(KeyCode::Enter));
        assert!(nav(&m).is_open(&EntryKey::Log(1)));
        update(&mut m, key(KeyCode::Enter));
        assert!(!nav(&m).is_open(&EntryKey::Log(1)));
        update(&mut m, key(KeyCode::Char('=')));
        assert!(nav(&m).is_open(&EntryKey::Log(3)));
        update(&mut m, key(KeyCode::Char('-')));
        assert!(!nav(&m).is_open(&EntryKey::Log(3)));
        update(&mut m, key(KeyCode::Char('G')));
        assert_eq!(nav(&m).cursor, Some(EntryKey::Log(3)));
        update(&mut m, key(KeyCode::Char('j')));
        assert_eq!(
            nav(&m).cursor,
            Some(EntryKey::Log(3)),
            "stops at the last entry"
        );
        update(&mut m, key(KeyCode::Char('g')));
        assert_eq!(nav(&m).cursor, Some(EntryKey::Prompt));

        update(&mut m, key(KeyCode::Char('j')));
        update(&mut m, key(KeyCode::Char('j')));
        let effects = update(&mut m, key(KeyCode::Char('e')));
        assert!(
            matches!(effects.as_slice(), [Effect::Edit(Open::Transcript { text, line, .. })]
                if text.lines().nth(line.get() - 1) == Some("### Bash ls")),
            "e opens the rendered transcript at the cursor's entry"
        );
        update(&mut m, key(KeyCode::Esc));
        assert!(matches!(m.panel, Panel::Agent { .. }));
    }

    #[test]
    fn a_running_log_follows_on_its_last_entry_and_pauses_when_the_cursor_moves_up() {
        let (mut m, _) = reading_a_subagent(false);
        update(&mut m, key(KeyCode::Char('k')));
        assert!(m.docs.paused() || !m.docs.following());
        update(&mut m, key(KeyCode::Char('G')));
        update(&mut m, key(KeyCode::Char('j')));
        assert_eq!(
            m.agents
                .values()
                .flat_map(|t| t.subagents.values())
                .next()
                .and_then(|w| w.watch.nav.cursor.clone()),
            Some(EntryKey::Log(3))
        );
    }

    #[test]
    fn comments_on_diff_lines_make_a_draft_that_s_sends_as_one_review() {
        use crate::review::Comment;
        let mut m = delegating();
        let name = m.selected_entry().expect("selected").name().clone();
        let line = |text: &str, new: usize| crate::fixtures::line_info("a.rs", text, new);
        let lines = vec![line("+let x = 3;", 4)];
        add_comment(&mut m, &name, &lines, "Use the limit.", None);
        add_comment(&mut m, &name, &[line("+more", 9)], "Why?", None);
        assert_eq!(m.draft(&name).len(), 2);

        add_comment(&mut m, &name, &lines, "Use the configured limit.", None);
        assert_eq!(
            m.draft(&name).len(),
            2,
            "the same line replaces its comment"
        );
        assert_eq!(m.draft(&name)[0].text, "Use the configured limit.");

        add_comment(&mut m, &name, &[line("+more", 9)], "", None);
        assert_eq!(
            m.draft(&name).len(),
            1,
            "empty text on a commented line deletes it"
        );

        update(&mut m, key(KeyCode::Char('s')));
        assert!(matches!(m.overlay, Overlay::Talk(_)));
        update(&mut m, key(KeyCode::Char('o')));
        let effects = update(&mut m, key(KeyCode::Enter));
        assert!(m.drafted() == 0, "the draft clears once it is typed");
        let sent = &replies(&effects)[0];
        assert!(sent.starts_with("Review comments."), "{sent}");
        assert!(
            sent.contains("\n\no\n\na.rs:4\n> +let x = 3;\nUse the configured limit."),
            "{sent}"
        );
        let _ = Comment::on(&[&line("+x", 1)], None, "");
    }

    #[test]
    fn y_in_a_subagent_log_copies_the_entry_under_the_cursor() {
        let (mut m, _) = reading_a_subagent(true);
        update(&mut m, key(KeyCode::Char('j')));
        let effects = update(&mut m, key(KeyCode::Char('y')));
        assert!(matches!(effects.as_slice(), [Effect::Copy(text)] if text == "one"));
    }

    #[test]
    fn y_on_the_activity_copies_the_agents_message() {
        let mut m = crate::fixtures::fleet(10);
        m.set_cursor(Cursor::Entry(name("auth-refresh-2")));
        update(&mut m, key(KeyCode::Char('2')));
        update(&mut m, key(KeyCode::Char('0')));
        let effects = update(&mut m, key(KeyCode::Char('y')));
        assert!(
            matches!(effects.as_slice(), [Effect::Copy(text)] if text.contains("token refresh")),
            "the message is copied"
        );
    }

    fn at_work() -> Model {
        let mut m = crate::fixtures::fleet(10);
        m.set_cursor(Cursor::Entry(name("payroll-fix-3")));
        m
    }

    fn activity_reads(effects: Vec<Effect>) -> Vec<String> {
        effects
            .into_iter()
            .filter_map(|e| match e {
                Effect::ReadActivity { name, workdir } => {
                    Some(format!("{name} {}", workdir.display()))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_activity_is_asked_for_through_an_effect_only_while_it_is_shown_and_when_it_may_have_moved()
     {
        let mut m = at_work();
        assert!(
            activity_reads(tick(&mut m)).is_empty(),
            "[0] shows the terminal, which needs no transcript"
        );

        update(&mut m, key(KeyCode::Char('2')));
        assert_eq!(
            activity_reads(tick(&mut m)),
            ["payroll-fix-3 /w/helpcentre0/payroll-fix-3"],
            "the agent and its checkout, for the worker"
        );
        assert!(activity_reads(tick(&mut m)).is_empty(), "once");

        let again = |m: &mut Model, back: Duration| {
            m.track(&name("payroll-fix-3"))
                .activity_view
                .watch
                .read
                .as_mut()
                .expect("read")
                .at -= back;
            activity_reads(tick(m)).len()
        };
        assert_eq!(again(&mut m, LOG_REFRESH), 0, "nothing was reported");
        assert_eq!(
            again(&mut m, LOG_SLOW_REFRESH),
            1,
            "a working agent's transcript is read again whatever its hooks say"
        );

        m.activities
            .as_mut()
            .and_then(|a| a.get_mut(&name("payroll-fix-3")))
            .expect("reports")
            .events += 1;
        assert_eq!(again(&mut m, LOG_REFRESH), 1, "soon after it reports");
        assert_eq!(
            activity_reads(tick(&mut m)).len() + again(&mut m, Duration::ZERO),
            0,
            "not before the interval"
        );
    }

    #[test]
    fn a_finished_activity_is_read_again_only_when_its_agent_reports_something() {
        let mut m = crate::fixtures::fleet(10);
        m.set_cursor(Cursor::Entry(name("auth-refresh-2")));
        update(&mut m, key(KeyCode::Char('2')));
        assert_eq!(activity_reads(tick(&mut m)).len(), 1);
        let who = name("auth-refresh-2");
        m.track(&who)
            .activity_view
            .watch
            .read
            .as_mut()
            .expect("read")
            .at -= LOG_SLOW_REFRESH * 3;
        assert!(
            activity_reads(tick(&mut m)).is_empty(),
            "its transcript can still grow, but only a report says so"
        );
    }

    #[test]
    fn an_answer_replaces_the_activity_and_a_new_activity_starts_the_cursor_over() {
        let mut m = at_work();
        let who = name("payroll-fix-3");
        let detail = |mark: &str| {
            let mut detail =
                crate::log::fixtures::activity_of(vec![crate::log::fixtures::said("one")]);
            detail.mark = Some(agent_core::ports::ActivityMark::new(mark));
            detail
        };
        update(
            &mut m,
            Msg::Activity {
                name: who.clone(),
                detail: Ok(Some(detail("p1"))),
            },
        );
        m.track(&who).activity_view.watch.nav.cursor = Some(EntryKey::Log(1));
        update(
            &mut m,
            Msg::Activity {
                name: who.clone(),
                detail: Ok(Some(detail("p1"))),
            },
        );
        assert_eq!(
            m.track(&who).activity_view.watch.nav.cursor,
            Some(EntryKey::Log(1)),
            "the same activity, grown"
        );
        update(
            &mut m,
            Msg::Activity {
                name: who.clone(),
                detail: Ok(Some(detail("p2"))),
            },
        );
        assert_eq!(
            m.track(&who).activity_view.watch.nav.cursor,
            None,
            "a new prompt"
        );
        update(
            &mut m,
            Msg::Activity {
                name: who.clone(),
                detail: Err(Cause::message("denied".into())),
            },
        );
        assert!(m.activity_detail(&who).is_none());
        update(
            &mut m,
            Msg::Activity {
                name: name("nobody"),
                detail: Ok(None),
            },
        );
        assert!(
            m.tracked(&name("nobody")).is_none(),
            "an unknown agent is dropped"
        );
    }

    fn story() -> Vec<agent_core::ports::LogEntry> {
        use crate::log::fixtures::{bash, said};
        use agent_core::ports::{CallState, Summary};
        let ok = || CallState::Done {
            summary: Summary::NoOutput,
            took: None,
        };
        vec![
            said("one"),
            bash("ls", ok()),
            said("two"),
            bash("pwd", ok()),
            said("three"),
            bash("cargo test", CallState::Running),
        ]
    }

    #[test]
    fn the_activity_log_has_the_entry_cursor_folds_follow_and_copy_a_subagent_log_has() {
        let mut m = at_work();
        let who = reading(&mut m, crate::log::fixtures::activity_of(story()));
        let nav = |m: &Model| {
            m.nav(&LogKey::Activity(who.clone()))
                .cloned()
                .unwrap_or_default()
        };

        update(&mut m, key(KeyCode::Char('k')));
        assert_eq!(
            nav(&m).cursor,
            Some(EntryKey::Log(4)),
            "a working activity starts on its last entry: prompt, two folded phases, then three said and one call"
        );
        let paused = !m.docs.following();
        assert!(paused, "up pauses the follow");
        update(&mut m, key(KeyCode::Char('g')));
        assert_eq!(nav(&m).cursor, Some(EntryKey::Prompt));
        update(&mut m, key(KeyCode::Char('j')));
        update(&mut m, key(KeyCode::Enter));
        assert!(
            nav(&m).is_open(&EntryKey::Log(0)),
            "⏎ opens the folded phase"
        );
        update(&mut m, key(KeyCode::Enter));
        assert!(!nav(&m).is_open(&EntryKey::Log(0)));
        update(&mut m, key(KeyCode::Char('=')));
        assert!(nav(&m).is_open(&EntryKey::Log(2)));
        update(&mut m, key(KeyCode::Char('-')));
        assert!(!nav(&m).is_open(&EntryKey::Log(2)));
        update(&mut m, key(KeyCode::Char('G')));
        update(&mut m, key(KeyCode::Char('j')));
        assert_eq!(
            nav(&m).cursor,
            Some(EntryKey::Log(5)),
            "stops at the last entry"
        );

        update(&mut m, key(KeyCode::Char('g')));
        update(&mut m, key(KeyCode::Char('j')));
        let effects = update(&mut m, key(KeyCode::Char('y')));
        assert!(
            matches!(effects.as_slice(), [Effect::Copy(text)] if text.contains("input")),
            "y copies the phase's entry"
        );
    }

    fn cursor_of(m: &Model, key: &LogKey) -> Option<EntryKey> {
        m.nav(key).and_then(|nav| nav.cursor.clone())
    }

    /// [0] focused on `activity`, the working agent's current one.
    fn reading(m: &mut Model, activity: agent_core::ports::ActivityDetail) -> SessionName {
        let who = name("payroll-fix-3");
        m.set_activity(&who, Ok(Some(activity)));
        update(m, key(KeyCode::Char('2')));
        update(m, key(KeyCode::Char('0')));
        who
    }

    /// An agent at work with `story()` as its activity, [0] focused on it.
    fn reading_the_story() -> (Model, SessionName) {
        let mut m = at_work();
        let who = reading(&mut m, crate::log::fixtures::activity_of(story()));
        (m, who)
    }

    /// The cursor after each of `keys`.
    fn after_each(m: &mut Model, log: &LogKey, keys: &str) -> Vec<Option<EntryKey>> {
        keys.chars()
            .map(|c| {
                update(m, key(KeyCode::Char(c)));
                cursor_of(m, log)
            })
            .collect()
    }

    #[test]
    fn brackets_move_the_activity_cursor_to_the_first_entry_of_the_previous_or_next_phase() {
        let (mut m, who) = reading_the_story();
        let log = LogKey::Activity(who);
        update(&mut m, key(KeyCode::Char('g')));
        assert_eq!(
            after_each(&mut m, &log, "]]]]"),
            [
                Some(EntryKey::Log(0)),
                Some(EntryKey::Log(2)),
                Some(EntryKey::Log(4)),
                Some(EntryKey::Log(4)),
            ],
            "two folded phases, then the open one from its first message, and the end stays put"
        );
        update(&mut m, key(KeyCode::Char('G')));
        assert_eq!(cursor_of(&m, &log), Some(EntryKey::Log(5)));
        assert_eq!(
            after_each(&mut m, &log, "[[[["),
            [
                Some(EntryKey::Log(4)),
                Some(EntryKey::Log(2)),
                Some(EntryKey::Log(0)),
                Some(EntryKey::Log(0)),
            ],
            "back from inside a phase goes to its start, and the first phase stays put"
        );
        update(&mut m, key(KeyCode::Char('g')));
        assert_eq!(after_each(&mut m, &log, "["), [Some(EntryKey::Prompt)]);
    }

    #[test]
    fn brackets_on_a_running_log_start_from_its_end_when_the_cursor_was_never_moved() {
        let (mut m, who) = reading_the_story();
        let log = LogKey::Activity(who);
        assert_eq!(cursor_of(&m, &log), None);
        assert_eq!(after_each(&mut m, &log, "]"), [None], "already at the end");
        assert_eq!(
            after_each(&mut m, &log, "["),
            [Some(EntryKey::Log(4))],
            "the end is inside the open phase, so back goes to its start"
        );
    }

    #[test]
    fn jumping_to_a_phase_that_is_the_last_entry_of_a_running_log_scrolls_to_its_end() {
        use crate::log::fixtures::{activity_of, bash, said};
        use agent_core::ports::{CallState, Summary};
        let mut m = at_work();
        let who = name("payroll-fix-3");
        let ok = CallState::Done {
            summary: Summary::NoOutput,
            took: None,
        };
        m.set_activity(
            &who,
            Ok(Some(activity_of(vec![
                said("one"),
                bash("ls", ok),
                said("two"),
            ]))),
        );
        update(&mut m, key(KeyCode::Char('2')));
        update(&mut m, key(KeyCode::Char('0')));
        update(&mut m, key(KeyCode::Char('g')));
        update(&mut m, key(KeyCode::Char(']')));
        assert_ne!(m.docs.scroll, usize::MAX, "not on the last entry yet");
        update(&mut m, key(KeyCode::Char(']')));
        assert_eq!(
            cursor_of(&m, &LogKey::Activity(who)),
            Some(EntryKey::Log(2))
        );
        assert_eq!(
            m.docs.scroll,
            usize::MAX,
            "scrolled to the end, which follows it"
        );
    }

    #[test]
    fn brackets_move_a_subagent_logs_cursor_between_its_messages() {
        let (mut m, subagent) = reading_a_subagent(true);
        let subagent = LogKey::Subagent(subagent);
        update(&mut m, key(KeyCode::Char('g')));
        assert_eq!(
            after_each(&mut m, &subagent, "]]]["),
            [
                Some(EntryKey::Log(0)),
                Some(EntryKey::Log(2)),
                Some(EntryKey::Log(2)),
                Some(EntryKey::Log(0)),
            ]
        );
    }

    #[test]
    fn a_running_activity_with_nothing_in_it_ignores_the_entry_keys_instead_of_panicking() {
        let mut m = at_work();
        let mut empty = crate::log::fixtures::activity_of(Vec::new());
        empty.log.prompt = None;
        reading(&mut m, empty);
        for c in ['j', ']', 'y', 's'] {
            update(&mut m, key(KeyCode::Char(c)));
        }
        assert!(m.hover().is_some(), "still alive");
    }

    fn talk_of(m: &Model) -> Option<(Option<&str>, &str)> {
        let Overlay::Talk(Recipient::Agent(to)) = &m.overlay else {
            return None;
        };
        match m.tracked(to)?.compose.as_ref()? {
            Compose::Editing(content) => Some((
                content.quote().map(crate::log::Quote::as_str),
                content.text().as_str(),
            )),
            Compose::Sending { .. } => None,
        }
    }

    #[test]
    fn s_on_an_activity_entry_opens_the_box_quoting_it_and_elsewhere_opens_it_without() {
        let (mut m, _) = reading_the_story();
        update(&mut m, key(KeyCode::Esc));
        update(&mut m, key(KeyCode::Char('s')));
        assert_eq!(
            talk_of(&m),
            Some((None, "")),
            "from the list, nothing is quoted"
        );
        update(&mut m, key(KeyCode::Esc));
        update(&mut m, key(KeyCode::Char('0')));

        update(&mut m, key(KeyCode::Char('g')));
        update(&mut m, key(KeyCode::Char('s')));
        assert_eq!(
            talk_of(&m),
            Some((Some("Fix the statusline."), "")),
            "the prompt"
        );
        update(&mut m, key(KeyCode::Esc));

        update(&mut m, key(KeyCode::Char(']')));
        update(&mut m, key(KeyCode::Char('s')));
        assert_eq!(
            talk_of(&m),
            Some((Some("one"), "")),
            "a folded phase quotes what it said"
        );
        update(&mut m, key(KeyCode::Esc));

        update(&mut m, key(KeyCode::Char('G')));
        update(&mut m, key(KeyCode::Char('s')));
        assert_eq!(
            talk_of(&m),
            Some((Some("Bash cargo test"), "")),
            "a call quotes its summary"
        );
    }

    #[test]
    fn s_on_a_subagent_log_entry_quotes_it_naming_the_subagent_without_control_characters() {
        let mut m = delegating();
        update(&mut m, key(KeyCode::Char('2')));
        update(&mut m, key(KeyCode::Char('j')));
        let (who, id) = m.subagent_selected().expect("a subagent");
        m.set_log(
            (who, id),
            Ok(Some(crate::log::fixtures::detail(vec![
                crate::log::fixtures::said("\u{1b}[2Jwiped\nsecond"),
            ]))),
        );
        update(&mut m, key(KeyCode::Char('0')));
        update(&mut m, key(KeyCode::Char('g')));
        update(&mut m, key(KeyCode::Char('j')));
        update(&mut m, key(KeyCode::Char('s')));
        let (quote, text) = talk_of(&m).expect("the box");
        assert!(
            quote.is_some_and(|q| q.starts_with("(subagent") && q.ends_with(") wiped")),
            "{quote:?}"
        );
        assert_eq!(text, "");
    }

    #[test]
    fn s_on_a_subagent_log_whose_row_has_no_description_quotes_it_as_a_bare_subagent() {
        let mut m = delegating();
        update(&mut m, key(KeyCode::Char('2')));
        update(&mut m, key(KeyCode::Char('j')));
        let (who, id) = m.subagent_selected().expect("a subagent");
        m.activities
            .as_mut()
            .and_then(|a| a.get_mut(&who))
            .and_then(|a| a.subagents.get_mut(&id))
            .expect("the subagent")
            .description = None;
        m.set_log(
            (who, id),
            Ok(Some(crate::log::fixtures::detail(vec![
                crate::log::fixtures::said("hello"),
            ]))),
        );
        update(&mut m, key(KeyCode::Char('0')));
        update(&mut m, key(KeyCode::Char('g')));
        update(&mut m, key(KeyCode::Char('j')));
        update(&mut m, key(KeyCode::Char('s')));
        assert_eq!(talk_of(&m), Some((Some("(subagent) hello"), "")));
    }

    fn type_text_and_send(m: &mut Model, text: &str) -> String {
        for c in text.chars() {
            update(m, key(KeyCode::Char(c)));
        }
        let effects = update(m, key(KeyCode::Enter));
        replies(&effects).pop().expect("a message went out")
    }

    #[test]
    fn the_quote_goes_before_the_message_and_only_with_one() {
        let (mut m, _) = reading_the_story();
        update(&mut m, key(KeyCode::Char('g')));
        update(&mut m, key(KeyCode::Char(']')));
        update(&mut m, key(KeyCode::Char('s')));
        assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
        assert!(
            matches!(talk_of(&m), Some((Some(_), ""))),
            "enter with nothing typed keeps the box, quote and all"
        );
        assert_eq!(type_text_and_send(&mut m, "why?"), "> one\n\nwhy?");
    }

    #[test]
    fn backspace_on_empty_text_drops_the_quote_and_ctrl_u_keeps_it() {
        let (mut m, _) = reading_the_story();
        update(&mut m, key(KeyCode::Char('g')));
        update(&mut m, key(KeyCode::Char('s')));
        update(&mut m, key(KeyCode::Char('a')));
        update(&mut m, key_with(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(talk_of(&m), Some((Some("Fix the statusline."), "")));
        update(&mut m, key(KeyCode::Backspace));
        assert_eq!(talk_of(&m), Some((None, "")));
    }

    #[test]
    fn a_quote_goes_before_what_you_type_and_review_comments_after_and_is_not_sent_alone() {
        let (mut m, who) = reading_the_story();
        let line = crate::fixtures::line_info("a.rs", "+let x = 3;", 4);
        add_comment(&mut m, &who, &[line], "Use the limit.", None);
        update(&mut m, key(KeyCode::Char('g')));
        update(&mut m, key(KeyCode::Char(']')));
        update(&mut m, key(KeyCode::Char('s')));
        assert_eq!(talk_of(&m), Some((Some("one"), "")));
        assert_eq!(m.draft(&who).len(), 1, "opening the box keeps the draft");
        let sent = type_text_and_send(&mut m, "why?");
        assert!(sent.starts_with("Review comments."), "{sent}");
        assert!(
            sent.contains("> one\n\nwhy?\n\na.rs:4\n> +let x = 3;\nUse the limit."),
            "{sent}"
        );
        assert_eq!(m.drafted(), 0);
        delivered(&mut m, "payroll-fix-3");

        let line = crate::fixtures::line_info("a.rs", "+let y = 4;", 9);
        add_comment(&mut m, &who, &[line], "Why?", None);
        update(&mut m, key(KeyCode::Char('s')));
        let sent = replies(&update(&mut m, key(KeyCode::Enter))).remove(0);
        assert!(
            !sent.contains("> one"),
            "no text typed, no quote sent: {sent}"
        );
    }

    #[test]
    fn y_on_an_activity_with_no_log_still_copies_the_agents_message() {
        let mut m = crate::fixtures::fleet(10);
        m.set_cursor(Cursor::Entry(name("auth-refresh-2")));
        update(&mut m, key(KeyCode::Char('2')));
        m.set_activity(&name("auth-refresh-2"), Ok(None));
        update(&mut m, key(KeyCode::Char('0')));
        let effects = update(&mut m, key(KeyCode::Char('y')));
        assert!(
            matches!(effects.as_slice(), [Effect::Copy(text)] if text.contains("token refresh"))
        );
    }

    #[test]
    fn the_activity_counts_as_seen_after_a_few_steady_seconds_in_front_of_the_user() {
        let mut m = at_work();
        let who = name("payroll-fix-3");
        let base = m.clock;
        let moved = |secs| base.after(Duration::from_secs(secs));
        let now = moved(0);
        tick_at(&mut m, now);
        assert_eq!(
            m.track(&who).activity_view.looked.seen,
            None,
            "not on screen"
        );

        update(&mut m, key(KeyCode::Char('2')));
        let start = moved(1);
        tick_at(&mut m, start);
        let almost = moved(3);
        tick_at(&mut m, almost);
        assert_eq!(m.track(&who).activity_view.looked.seen, None, "only 2s");
        let steady = moved(5);
        tick_at(&mut m, steady);
        assert_eq!(m.track(&who).activity_view.looked.seen, Some(steady.wall()));

        update(&mut m, key(KeyCode::Esc));
        let later = moved(60);
        tick_at(&mut m, later);
        assert_eq!(
            m.track(&who).activity_view.looked.seen,
            Some(steady.wall()),
            "frozen when it left the screen"
        );
        assert_eq!(m.track(&who).activity_view.looked.since, None);
    }

    #[test]
    fn reading_a_finished_activity_acknowledges_it_as_the_marker_clears() {
        let mut m = crate::fixtures::fleet(10);
        let who = name("auth-refresh-2");
        m.set_cursor(Cursor::Entry(who.clone()));
        update(&mut m, key(KeyCode::Char('2')));
        let base = m.clock;
        let acknowledged = |effects: Vec<Effect>| {
            effects
                .iter()
                .any(|e| matches!(e, Effect::Job(Job::Acknowledge(n)) if *n == who))
        };
        let at = |secs| base.after(Duration::from_secs(secs));
        assert!(!acknowledged(tick_at(&mut m, at(0))));
        assert!(!acknowledged(tick_at(&mut m, at(2))), "not yet 3s");
        let effects = tick_at(&mut m, at(4));
        assert!(acknowledged(effects), "the same dwell time as the marker");
        assert_eq!(m.track(&who).activity_view.looked.seen, Some(at(4).wall()));
        assert!(!acknowledged(tick_at(&mut m, at(6))), "once per report");
    }

    /// The session the pane waits on when `effects` asked for a look.
    fn checked_sessions(m: &Model, effects: &[Effect]) -> Vec<String> {
        let asked = effects
            .iter()
            .any(|e| matches!(e, Effect::CheckElsewhere(_)));
        match &m.pane {
            Pane::Checking { name, .. } if asked => vec![name.to_string()],
            _ => Vec::new(),
        }
    }

    #[test]
    fn a_peeked_terminal_is_what_is_seen_over_the_activity_behind_it_whatever_the_agents_order() {
        for _ in 0..8 {
            let mut m = crate::fixtures::fleet(10);
            m.set_cursor(Cursor::Entry(name("auth-refresh-2")));
            update(&mut m, key(KeyCode::Char('2')));
            crate::fixtures::connect(&mut m, "obs-layout-4", Mode::Nav);
            m.peek = Some(Peek::Pane);
            let base = m.clock;
            let at = |secs| base.after(Duration::from_secs(secs));
            tick_at(&mut m, at(0));
            tick_at(&mut m, at(5));
            let seen = |m: &mut Model, who: &str| m.track(&name(who)).activity_view.looked.seen;
            assert_eq!(seen(&mut m, "obs-layout-4"), Some(at(5).wall()), "the pane");
            assert_eq!(seen(&mut m, "auth-refresh-2"), None, "covered by the peek");
        }
    }

    #[test]
    fn a_watched_float_is_what_is_seen_even_when_the_pane_is_on_another_agent() {
        let mut m = crate::fixtures::fleet(10);
        m.set_cursor(Cursor::Entry(name("auth-refresh-2")));
        update(&mut m, key(KeyCode::Char('2')));
        crate::fixtures::connect(&mut m, "obs-layout-4", Mode::Nav);
        crate::fixtures::watch(&mut m, "auth-refresh-2");
        set_state(&mut m, "auth-refresh-2", done(), 1);
        let base = m.clock;
        let at = |secs| base.after(Duration::from_secs(secs));
        tick_at(&mut m, at(0));
        let effects = tick_at(&mut m, at(5));
        let seen = |m: &mut Model, who: &str| m.track(&name(who)).activity_view.looked.seen;
        assert_eq!(
            seen(&mut m, "auth-refresh-2"),
            Some(at(5).wall()),
            "the float"
        );
        assert_eq!(seen(&mut m, "obs-layout-4"), None, "the pane behind it");
        let acknowledged: Vec<String> = effects
            .iter()
            .filter_map(|e| match e {
                Effect::Job(Job::Acknowledge(who)) => Some(who.to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(acknowledged, ["auth-refresh-2"]);
    }

    #[test]
    fn nothing_is_seen_or_acknowledged_while_the_terminal_window_is_unfocused() {
        let mut m = crate::fixtures::fleet(10);
        let who = name("auth-refresh-2");
        m.set_cursor(Cursor::Entry(who.clone()));
        update(&mut m, key(KeyCode::Char('2')));
        m.terminal = TerminalFocus::Unfocused;
        let base = m.clock;
        let at = |secs| base.after(Duration::from_secs(secs));
        tick_at(&mut m, at(0));
        let effects = tick_at(&mut m, at(10));
        assert!(
            !effects
                .iter()
                .any(|e| matches!(e, Effect::Job(Job::Acknowledge(_)))),
            "an activity on an unattended screen isn't read"
        );
        assert_eq!(m.track(&who).activity_view.looked.seen, None);
        m.terminal = TerminalFocus::Focused;
        let effects = tick_at(&mut m, at(11));
        assert!(
            !effects
                .iter()
                .any(|e| matches!(e, Effect::Job(Job::Acknowledge(_)))),
            "time away doesn't count toward the dwell"
        );
        let effects = tick_at(&mut m, at(30));
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::Job(Job::Acknowledge(_)))),
            "it counts once the window has been back for the dwell"
        );
    }

    mod reading_again {
        use super::*;
        use crate::document::Doc;
        use crate::fixtures::{log, modified, point_at_branch, read_commits};
        use agent_core::ports::{Change, Compared, WorktreeFacts};

        const WHO: &str = "obs-layout-4";

        fn drawn(m: &mut Model) -> String {
            let backend = ratatui::backend::TestBackend::new(140, 48);
            let mut terminal = ratatui::Terminal::new(backend).expect("terminal");
            resized(m, ratatui::layout::Rect::new(0, 0, 140, 48));
            crate::view::paint(&mut terminal, m, &[]).expect("draws");
            terminal.backend().to_string()
        }

        /// `files` changed and uncommitted with `branch` checked out.
        fn on(branch: &str, files: &[Change]) -> WorktreeFacts {
            WorktreeFacts {
                pending: files.to_vec(),
                changed: files.to_vec(),
                ..WorktreeFacts::unchanged(Compared::Branch {
                    branch: branch.parse().expect("valid"),
                    base: crate::fixtures::origin_main(),
                })
            }
        }

        fn on_feature(files: &[Change]) -> WorktreeFacts {
            on("feature", files)
        }

        fn failed() -> Cause {
            Cause::message("git timed out".into())
        }

        fn status(m: &Model) -> Option<&str> {
            m.status.as_ref().map(|s| s.text.as_str())
        }

        /// Git answers another ask for the facts, which is then drawn.
        fn facts_again(m: &mut Model, read: Result<WorktreeFacts, Cause>) {
            let at = m.clock.mono();
            let created = Ok(m.track(&name(WHO)).created_branches.clone());
            m.track(&name(WHO)).inspection = Some(Inspection {
                events: None,
                unreported: crate::model::Unreported::default(),
                at,
                stacking: Stacking::default(),
            });
            let answer = Msg::Inspected {
                name: name(WHO),
                stacking: Stacking::default(),
                read: read.map(Inspected::of),
                created,
            };
            update(m, answer);
            drawn(m);
        }

        /// A snapshot lists the agent with `branch` checked out.
        fn listed_on(m: &mut Model, branch: &str) {
            let path = "/w/helpcentre0/obs-layout-4";
            let observation = Observation {
                sessions: agent_core::testing::standing(vec![crate::fixtures::live(WHO, path)]),
                repos: vec![(
                    root("/src/helpcentre0"),
                    RepoWorktrees {
                        main: wt("/src/helpcentre0"),
                        linked: vec![crate::fixtures::on_branch(path, branch)],
                    },
                )],
                ..Observation::default()
            };
            let layout = Layout::new("/w".into()).expect("absolute");
            let limit = agent_core::testing::NAME_LIMIT;
            let snapshot = assemble(&observation, &layout, &[], limit).0;
            update(m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
            drawn(m);
        }

        fn refs_are(m: &mut Model, branches: &[&str]) {
            let (repo, _) = m.selected().expect("selected");
            let root = repo.key().root().expect("a repo").clone();
            let refs = crate::fixtures::refs(branches.iter().copied());
            crate::fixtures::set_refs(m, &root, refs);
            drawn(m);
        }

        fn log_asks(m: &mut Model) -> Vec<Key> {
            let effects = tick_at(m, m.clock).into_iter();
            effects
                .filter_map(|e| match e {
                    Effect::ReadDocument { key, .. } => key.commits_of().map(|_| key),
                    _ => None,
                })
                .collect()
        }

        fn first() -> Commit {
            commit("aaa1111", "First")
        }

        fn second() -> Commit {
            commit("bbb2222", "Second")
        }

        fn on_sha(m: &Model) -> Option<String> {
            match m.hover()? {
                Hover::Commit(key) => Some(key.commit.sha.to_string()),
                _ => None,
            }
        }

        /// [3] Commits with the cursor on the second of two.
        fn on_the_second_commit() -> Model {
            let mut m = stacked_branch_fixture();
            update(&mut m, key(KeyCode::Char('3')));
            m.show_tab(ChangesTab::Commits);
            facts_again(&mut m, Ok(on_feature(&[])));
            assert_eq!(log_asks(&mut m).len(), 1);
            read_commits(&mut m, vec![first(), second()]);
            update(&mut m, key(KeyCode::Char('j')));
            drawn(&mut m);
            m
        }

        #[test]
        fn the_commits_the_cursor_and_the_page_stay_while_they_are_read_again() {
            let mut m = on_the_second_commit();
            update(&mut m, key(KeyCode::Char('0')));
            let stays = |m: &mut Model, row: usize, what: &str| {
                drawn(m);
                assert_eq!(on_sha(m), Some(second().sha.to_string()), "{what}");
                assert_eq!(m.changes_row(), Some(row), "{what}");
                assert!(m.main_focused(), "{what}");
            };
            facts_again(&mut m, Ok(on_feature(&[])));
            stays(&mut m, 1, "the facts were read");
            assert_eq!(log_asks(&mut m).len(), 1, "for the new facts");
            assert_eq!(log_asks(&mut m).len(), 0, "once");
            read_commits(&mut m, vec![commit("ccc3333", "New"), first(), second()]);
            stays(&mut m, 2, "there is one above it");

            facts_again(&mut m, Err(failed()));
            stays(&mut m, 2, "the facts couldn't be read");
            facts_again(&mut m, Ok(on_feature(&[])));
            let key = log_asks(&mut m).remove(0);
            let result = Err(failed());
            update(&mut m, Msg::Document { key, result });
            stays(&mut m, 2, "the commits couldn't be read");
            assert!(drawn(&mut m).contains("git: git timed out"));
            assert_eq!(log_asks(&mut m).len(), 0, "not at once");
            m.clock = m.clock.after(crate::document::ERROR_TTL);
            assert_eq!(log_asks(&mut m).len(), 1);
        }

        #[test]
        fn reading_many_commits_takes_no_list_away() {
            let mut m = on_the_second_commit();
            for i in 0..40 {
                let key = Key::Commit(crate::document::CommitKey {
                    name: name(WHO),
                    commit: commit(&format!("{i:07}"), "One"),
                });
                assert!(m.docs.request(&key));
                let result = Ok(Doc::Folder(crate::document::FolderDocs::default()));
                update(&mut m, Msg::Document { key, result });
            }
            drawn(&mut m);
            assert_eq!(on_sha(&m), Some(second().sha.to_string()));
            assert_eq!(log_asks(&mut m).len(), 0, "they are still known");
        }

        #[test]
        fn escape_from_a_commit_goes_to_its_row_when_there_are_new_ones_above_it() {
            let mut m = on_the_second_commit();
            update(&mut m, key(KeyCode::Enter));
            assert!(m.place().drill().is_some());
            facts_again(&mut m, Ok(on_feature(&[])));
            read_commits(&mut m, vec![commit("ccc3333", "New"), first(), second()]);
            update(&mut m, key(KeyCode::Esc));
            drawn(&mut m);
            assert_eq!(on_sha(&m), Some(second().sha.to_string()));
        }

        #[test]
        fn the_commits_of_a_branch_are_answered_though_another_was_checked_out_since() {
            let mut m = on_the_second_commit();
            facts_again(&mut m, Ok(on_feature(&[])));
            let before = log_asks(&mut m).remove(0);
            facts_again(&mut m, Ok(on("other", &[])));
            let after = log_asks(&mut m).remove(0);
            assert_ne!(before.slot(), after.slot(), "one would replace the other");
            for (key, commit) in [(after, second()), (before, first())] {
                let result = Ok(log(vec![commit]));
                update(&mut m, Msg::Document { key, result });
            }
            drawn(&mut m);
            assert_eq!(on_sha(&m), Some(second().sha.to_string()));
            facts_again(&mut m, Ok(on_feature(&[])));
            assert_eq!(on_sha(&m), Some(first().sha.to_string()));
        }

        #[test]
        fn the_commit_being_read_stays_when_another_branch_is_checked_out() {
            type Step = fn(&mut Model);
            let facts: Step = |m| facts_again(m, Ok(on("other", &[])));
            let snapshot: Step = |m| listed_on(m, "other");
            for steps in [[facts, snapshot], [snapshot, facts]] {
                let mut m = stacked_branch_fixture();
                listed_on(&mut m, "feature");
                refs_are(&mut m, &["feature", "feature-child", "other"]);
                m.track(&name(WHO)).created_branches = vec!["feature".parse().expect("valid")];
                facts_again(&mut m, Ok(on_feature(&[])));
                for pressed in ['3', ']', ']'] {
                    update(&mut m, key(KeyCode::Char(pressed)));
                }
                assert!(m.place().is(ChangesTab::Commits));
                read_commits(&mut m, vec![first(), second()]);
                for pressed in ['j', '0'] {
                    update(&mut m, key(KeyCode::Char(pressed)));
                }
                for step in steps {
                    step(&mut m);
                    assert_eq!(on_sha(&m), Some(second().sha.to_string()));
                    assert!(m.main_focused());
                    let of = |key: Key| key.commits_of().map(|of| of.head().to_string());
                    for asked in log_asks(&mut m) {
                        assert_eq!(of(asked).as_deref(), Some("feature"));
                    }
                }
            }
        }

        #[test]
        fn a_late_failure_against_an_older_base_takes_nothing_from_the_commits_read_since() {
            let mut m = stacked_branch_fixture();
            facts_again(&mut m, Ok(on_feature(&[])));
            update(&mut m, key(KeyCode::Char('3')));
            m.show_tab(ChangesTab::Branches);
            point_at_branch(&mut m, "feature-child");
            m.show_tab(ChangesTab::Commits);
            let newer = log_asks(&mut m).remove(0);
            let mut older = newer.clone();
            match &mut older {
                Key::RangeBranch(key) => key.range.base = crate::fixtures::origin_main(),
                other => panic!("not a branch that isn't checked out: {other:?}"),
            }
            let late = |m: &mut Model| {
                let (key, result) = (older.clone(), Err(failed()));
                update(m, Msg::Document { key, result });
                assert!(!drawn(m).contains("git timed out"));
            };
            late(&mut m);
            let result = Ok(log(vec![first()]));
            update(&mut m, Msg::Document { key: newer, result });
            late(&mut m);
            assert_eq!(on_sha(&m), Some(first().sha.to_string()));
        }

        #[test]
        fn commits_are_forgotten_with_what_they_are_of() {
            let mut m = on_the_second_commit();
            refs_are(&mut m, &["feature", "feature-child"]);
            assert_eq!(m.track(&name(WHO)).commits.len(), 1);
            for sha in ["aaa1111", "bbb2222"] {
                let compared = Compared::Detached {
                    sha: sha.into(),
                    base: crate::fixtures::origin_main(),
                };
                facts_again(&mut m, Ok(WorktreeFacts::unchanged(compared)));
                read_commits(&mut m, vec![first()]);
                assert_eq!(m.track(&name(WHO)).commits.len(), 2, "feature and {sha}");
            }
            refs_are(&mut m, &["feature-child"]);
            assert_eq!(m.track(&name(WHO)).commits.len(), 1, "feature was deleted");
        }

        fn on_path(m: &Model) -> Option<PathBuf> {
            match m.hover()? {
                Hover::Diff(key) => Some(key.change.path),
                _ => None,
            }
        }

        #[test]
        fn the_file_being_read_stays_while_git_cant_read_the_checkout() {
            for tab in [ChangesTab::Files, ChangesTab::Branches] {
                let files = [modified("a.rs"), modified("b.rs")];
                let mut m = stacked_branch_fixture();
                facts_again(&mut m, Ok(on_feature(&files)));
                update(&mut m, key(KeyCode::Char('3')));
                m.show_tab(tab);
                m.settle();
                if tab == ChangesTab::Branches {
                    update(&mut m, key(KeyCode::Enter));
                    assert!(m.place().drill().is_some());
                }
                for pressed in ['j', '0'] {
                    update(&mut m, key(KeyCode::Char(pressed)));
                }
                let stays = |m: &Model, row| {
                    assert_eq!(on_path(m), Some("b.rs".into()), "{tab:?}");
                    assert_eq!(m.changes_row(), Some(row), "{tab:?}");
                    assert!(m.main_focused(), "{tab:?}");
                };
                facts_again(&mut m, Err(failed()));
                stays(&m, 1);
                let shown = drawn(&mut m);
                assert!(shown.contains("a.rs") && shown.contains("git: git timed out"));

                let files = [modified("a.rs"), modified("aa.rs"), modified("b.rs")];
                facts_again(&mut m, Ok(on_feature(&files)));
                stays(&m, 2);
                assert!(!drawn(&mut m).contains("git timed out"));
            }
        }

        #[test]
        fn the_cursor_stays_near_a_file_that_goes_from_an_open_folder() {
            let files = [
                "crates/core/src/a.rs",
                "crates/tui/src/b.rs",
                "crates/tui/src/c.rs",
            ];
            let mut m = stacked_branch_fixture();
            facts_again(&mut m, Ok(on_feature(&files.map(modified))));
            for pressed in ['3', '`'] {
                update(&mut m, key(KeyCode::Char(pressed)));
            }
            while on_path(&m) != Some(files[2].into()) {
                let row = m.changes_row();
                update(&mut m, key(KeyCode::Char('j')));
                assert_ne!(m.changes_row(), row, "c.rs is listed");
            }
            facts_again(&mut m, Ok(on_feature(&[files[0], files[1]].map(modified))));
            assert_eq!(on_path(&m), Some(files[1].into()));
        }

        #[test]
        fn e_edits_nothing_in_a_checkout_git_cant_read() {
            for tab in [ChangesTab::Files, ChangesTab::Branches] {
                let mut m = stacked_branch_fixture();
                facts_again(&mut m, Ok(on_feature(&[modified("a.rs")])));
                update(&mut m, key(KeyCode::Char('3')));
                m.show_tab(tab);
                m.settle();
                if tab == ChangesTab::Branches {
                    update(&mut m, key(KeyCode::Enter));
                }
                facts_again(&mut m, Err(failed()));
                assert_eq!(on_path(&m), Some("a.rs".into()), "{tab:?}");
                assert!(
                    update(&mut m, key(KeyCode::Char('e'))).is_empty(),
                    "{tab:?}"
                );
                assert_eq!(status(&m), Some("git timed out"), "{tab:?}");
            }
        }

        #[test]
        fn the_cursor_comes_back_to_its_file_when_nothing_was_listed_for_a_while() {
            let mut m = stacked_branch_fixture();
            facts_again(
                &mut m,
                Ok(on_feature(&[modified("a.rs"), modified("b.rs")])),
            );
            for pressed in ['3', 'j'] {
                update(&mut m, key(KeyCode::Char(pressed)));
            }
            facts_again(&mut m, Ok(on_feature(&[])));
            assert_eq!(on_path(&m), None);
            let files = [modified("a.rs"), modified("aa.rs"), modified("b.rs")];
            facts_again(&mut m, Ok(on_feature(&files)));
            assert_eq!(on_path(&m), Some("b.rs".into()));
        }

        fn enter_says(m: &mut Model) -> Option<&str> {
            m.status = None;
            let (panel, at) = (m.panel.clone(), m.place().clone());
            let effects = update(m, key(KeyCode::Enter));
            assert!(effects.is_empty(), "{at:?}");
            assert_eq!(m.pane.session(), None, "{at:?}");
            assert_eq!(m.panel, panel, "{at:?}");
            status(m)
        }

        #[test]
        fn enter_where_nothing_is_listed_says_why_and_never_enters_the_agent() {
            let mut m = stacked_branch_fixture();
            update(&mut m, key(KeyCode::Char('2')));
            m.toggle_activity_tab();
            assert_eq!(enter_says(&mut m), Some("no background commands"));

            update(&mut m, key(KeyCode::Char('3')));
            facts_again(&mut m, Ok(on_feature(&[])));
            assert_eq!(enter_says(&mut m), Some("no changes"));
            facts_again(&mut m, Err(failed()));
            assert_eq!(enter_says(&mut m), Some("git: git timed out"));
            facts_again(&mut m, Ok(on_feature(&[])));

            m.show_tab(ChangesTab::Commits);
            assert_eq!(enter_says(&mut m), Some("reading commits…"));
            read_commits(&mut m, Vec::new());
            assert_eq!(enter_says(&mut m), Some("no commits"));

            m.show_tab(ChangesTab::Branches);
            m.settle();
            update(&mut m, key(KeyCode::Enter));
            assert!(m.place().drill().is_some());
            assert_eq!(enter_says(&mut m), Some("no changes"));

            m.show_tab(ChangesTab::Branches);
            m.repo_refs.clear();
            m.settle();
            assert_eq!(enter_says(&mut m), Some("reading branches…"));
        }

        #[test]
        fn e_on_a_branch_that_isnt_checked_out_or_a_commit_says_why_it_edits_nothing() {
            let mut m = stacked_branch_fixture();
            facts_again(&mut m, Ok(on_feature(&[])));
            update(&mut m, key(KeyCode::Char('3')));
            m.show_tab(ChangesTab::Commits);
            assert!(update(&mut m, key(KeyCode::Char('e'))).is_empty());
            assert_eq!(status(&m), Some("reading commits…"));

            let mut m = on_the_second_commit();
            assert!(update(&mut m, key(KeyCode::Char('e'))).is_empty());
            assert_eq!(
                status(&m),
                Some("a commit has no file to edit · ⏎ lists its files")
            );
            m.show_tab(ChangesTab::Branches);
            point_at_branch(&mut m, "feature-child");
            assert!(update(&mut m, key(KeyCode::Char('e'))).is_empty());
            assert_eq!(
                status(&m),
                Some("check out feature-child to edit its files")
            );
        }

        #[test]
        fn the_files_of_what_is_checked_out_are_under_its_name_when_that_changes() {
            let mut m = stacked_branch_fixture();
            update(&mut m, key(KeyCode::Char('3')));
            m.show_tab(ChangesTab::Branches);
            m.settle();
            update(&mut m, key(KeyCode::Enter));
            assert!(!drawn(&mut m).contains("← other"));
            facts_again(&mut m, Ok(on("other", &[])));
            assert!(drawn(&mut m).contains("← other"));
            facts_again(&mut m, Err(failed()));
            assert!(drawn(&mut m).contains("← other"));
        }

        #[test]
        fn folders_stay_closed_in_the_list_they_were_closed_in() {
            let files = [modified("lib/b.rs"), modified("src/a.rs")];
            let mut m = stacked_branch_fixture();
            m.changes_view = ChangesView::Tree;
            facts_again(&mut m, Ok(on_feature(&files)));
            update(&mut m, key(KeyCode::Char('3')));
            update(&mut m, key(KeyCode::Char('-')));
            assert_eq!(m.change_rows(), 2);

            m.show_tab(ChangesTab::Branches);
            m.settle();
            update(&mut m, key(KeyCode::Enter));
            assert_eq!(m.change_rows(), 4, "open among the files of the branch");
            for pressed in ['-', '='] {
                update(&mut m, key(KeyCode::Char(pressed)));
            }
            update(&mut m, key(KeyCode::Esc));
            m.show_tab(ChangesTab::Files);
            m.settle();
            assert_eq!(m.change_rows(), 2);

            facts_again(&mut m, Err(failed()));
            facts_again(&mut m, Ok(on_feature(&files)));
            assert_eq!(m.change_rows(), 2, "a read that failed opens none");
        }

        #[test]
        fn the_file_being_read_stays_when_the_files_of_its_branch_are_read_again() {
            let mut m = stacked_branch_fixture();
            let root = m.selected().and_then(|(r, _)| r.key().root().cloned());
            let root = root.expect("repo root");
            update(&mut m, key(KeyCode::Char('3')));
            m.show_tab(ChangesTab::Branches);
            point_at_branch(&mut m, "feature-child");
            update(&mut m, key(KeyCode::Enter));
            update(&mut m, key(KeyCode::Char('0')));
            drawn(&mut m);

            let refs = m.repo_refs(&root).expect("refs");
            let moved = local_branch("feature-child", "b2");
            let refs = edited_refs(refs, |b| b.local[1] = moved);
            crate::fixtures::set_refs(&mut m, &root, refs);
            let ask = tick(&mut m).into_iter().find_map(|e| match e {
                Effect::ReadRangeChanges { range, tips, .. } => Some((range, tips)),
                _ => None,
            });
            let (range, tips) = ask.expect("asked again");
            let files = vec![modified("src/a.rs"), modified("src/child.rs")];
            let answer = Msg::RangeChanges {
                name: name(WHO),
                range: range.clone(),
                tips,
                result: Ok(crate::fixtures::range_files(range, files)),
            };
            update(&mut m, answer);
            drawn(&mut m);
            assert!(m.main_focused());
            assert!(matches!(
                m.hover(),
                Some(Hover::Diff(k)) if k.of.range().is_some()
                    && k.change.path == Path::new("src/child.rs")
            ));
        }
    }

    mod links {
        use super::*;
        use crate::branches::BranchSpot;
        use crate::document::Hover;
        use crate::fixtures::{facts, modified};
        use crate::log::fixtures::{activity_of, bash, delegate, done, edit, said};
        use crate::model::{ActivitySpot, Opened};
        use crate::touched::Baseline;
        use agent_core::ports::{CallState, LogEntry, Progress};

        const WHO: &str = "obs-layout-4";
        const ROOT: &str = "/w/helpcentre0/obs-layout-4";

        fn ok() -> CallState {
            done(agent_core::ports::Summary::NoOutput)
        }

        fn who() -> SessionName {
            name(WHO)
        }

        /// [0] focused on the activity of the delegating agent, whose log is `log`.
        fn reading(log: Vec<LogEntry>) -> Model {
            let mut m = crate::fixtures::fleet(10);
            m.set_cursor(Cursor::Entry(who()));
            m.set_activity(&who(), Ok(Some(activity_of(log))));
            update(&mut m, key(KeyCode::Char('2')));
            update(&mut m, key(KeyCode::Char('0')));
            m
        }

        fn on_entry(m: &mut Model, at: EntryKey) {
            m.track(&who()).activity_view.watch.nav.cursor = Some(at);
            m.settle();
        }

        fn cursor(m: &Model) -> Option<EntryKey> {
            m.tracked(&who())
                .and_then(|t| t.activity_view.watch.nav.cursor.clone())
        }

        fn said_by_the_status_bar(m: &Model) -> String {
            m.status
                .as_ref()
                .map(|s| s.text.clone())
                .unwrap_or_default()
        }

        /// Entries: the prompt, then said, the Agent call, the edit and a
        /// command, at log indexes 0 to 3.
        fn delegating_log(agent: Option<&str>) -> Vec<LogEntry> {
            vec![
                said("go"),
                delegate("QA pass", agent),
                edit(&format!("{ROOT}/src/a.rs")),
                bash("ls", ok()),
            ]
        }

        const AGENT_CALL: EntryKey = EntryKey::Log(1);
        const EDIT_CALL: EntryKey = EntryKey::Log(2);

        fn spot_of(m: &Model) -> Option<ActivitySpot> {
            m.activity_spot()
        }

        #[test]
        fn enter_on_an_agent_call_opens_its_subagents_log_and_escape_returns_to_the_activity_spot()
        {
            let mut m = reading(delegating_log(Some("s1")));
            let spot = spot_of(&m).expect("on the activity");
            on_entry(&mut m, AGENT_CALL);
            update(&mut m, key(KeyCode::Enter));
            assert_eq!(
                m.subagent_selected(),
                Some((who(), AgentId::new("s1"))),
                "[2]'s cursor is on the subagent the call started"
            );
            assert!(matches!(m.hover(), Some(Hover::Subagent(..))));
            assert_eq!(m.panel.back(), Some(&spot));

            update(&mut m, key(KeyCode::Esc));
            assert!(matches!(m.hover(), Some(Hover::Activity(_))));
            assert_eq!(spot_of(&m), Some(spot), "the same panel, offset and row");
            assert_eq!(m.panel.back(), None);
            assert_eq!(cursor(&m), Some(AGENT_CALL), "the cursor is where it was");
            update(&mut m, key(KeyCode::Esc));
            assert!(matches!(m.panel, Panel::Agent { .. }), "then to [2]");
        }

        #[test]
        fn enter_on_an_agent_call_with_no_known_subagent_folds_it_like_any_entry() {
            let mut m = reading(delegating_log(None));
            on_entry(&mut m, AGENT_CALL);
            update(&mut m, key(KeyCode::Enter));
            assert!(
                m.tracked(&who())
                    .is_some_and(|t| t.activity_view.watch.nav.is_open(&AGENT_CALL))
            );
            assert!(matches!(m.hover(), Some(Hover::Activity(_))));
        }

        #[test]
        fn enter_on_a_call_whose_subagent_is_no_longer_listed_says_so_and_stays() {
            let mut m = reading(delegating_log(Some("gone")));
            on_entry(&mut m, AGENT_CALL);
            update(&mut m, key(KeyCode::Enter));
            assert!(said_by_the_status_bar(&m).contains("isn't listed any more"));
            assert!(matches!(m.hover(), Some(Hover::Activity(_))));
            assert_eq!(m.panel.back(), None);
        }

        #[test]
        fn enter_on_an_edit_call_shows_the_file_in_the_tab_that_lists_it_and_escape_restores_the_tab()
         {
            let mut m = reading(delegating_log(None));
            m.set_test_facts(&who(), Ok(facts(Vec::new(), vec![modified("src/a.rs")])));
            let spot = spot_of(&m).expect("on the activity");
            assert!(spot.place.is(ChangesTab::Files));
            on_entry(&mut m, EDIT_CALL);
            update(&mut m, key(KeyCode::Enter));
            assert_eq!(m.place().tab(), ChangesTab::Branches);
            assert!(m.place().drill().is_some());
            assert_eq!(
                m.file_under_cursor().map(|(_, file)| file),
                Some(PathBuf::from("src/a.rs")),
                "the absolute path the call named is the file in the checkout"
            );
            assert!(matches!(m.hover(), Some(Hover::Diff(_))));

            update(&mut m, key(KeyCode::Esc));
            assert!(matches!(m.hover(), Some(Hover::Activity(_))));
            assert_eq!(spot_of(&m), Some(spot));
            assert_eq!(m.place().tab(), ChangesTab::Files, "the tab [3] had");
            assert!(m.place().drill().is_none());
            assert_eq!(cursor(&m), Some(EDIT_CALL));
        }

        #[test]
        fn escape_from_a_committed_file_leaves_the_cursor_on_the_branch_it_was_on() {
            let mut m = reading(delegating_log(None));
            m.set_test_facts(&who(), Ok(facts(Vec::new(), vec![modified("src/a.rs")])));
            let child = BranchSpot::Branch("feature-child".parse().expect("valid"));
            m.track(&who()).branch_spot = Some(child.clone());
            on_entry(&mut m, EDIT_CALL);
            update(&mut m, key(KeyCode::Enter));
            assert_eq!(m.place().tab(), ChangesTab::Branches);
            assert_eq!(m.track(&who()).branch_spot, None);
            update(&mut m, key(KeyCode::Esc));
            assert_eq!(m.track(&who()).branch_spot, Some(child));
        }

        #[test]
        fn escape_from_a_committed_file_goes_back_to_the_whole_stack_3_was_on() {
            let mut m = stacked_branch_fixture();
            let mut on_other = facts(Vec::new(), vec![modified("src/a.rs")]);
            on_other.compared = agent_core::ports::Compared::Branch {
                branch: "other".parse().expect("valid"),
                base: crate::fixtures::origin_main(),
            };
            m.set_test_facts(&who(), Ok(on_other));
            m.track(&who()).created_branches = ["feature", "feature-child"]
                .map(|b| b.parse().expect("valid"))
                .to_vec();
            m.set_activity(&who(), Ok(Some(activity_of(delegating_log(None)))));
            for pressed in ['3', ']'] {
                update(&mut m, key(KeyCode::Char(pressed)));
            }
            crate::fixtures::point_at_branch(&mut m, "feature-child");
            update(&mut m, key(KeyCode::Char('S')));
            assert!(matches!(m.hover(), Some(Hover::WholeStack(_))));
            for pressed in ['2', '0'] {
                update(&mut m, key(KeyCode::Char(pressed)));
            }
            on_entry(&mut m, EDIT_CALL);
            update(&mut m, key(KeyCode::Enter));
            assert!(m.place().drill().is_some());
            for pressed in [KeyCode::Esc, KeyCode::Char('3')] {
                update(&mut m, key(pressed));
            }
            assert!(matches!(m.hover(), Some(Hover::WholeStack(_))));
        }

        #[test]
        fn a_file_in_a_closed_folder_is_shown_with_its_folders_opened() {
            let mut m = reading(delegating_log(None));
            m.changes_view = ChangesView::Tree;
            m.set_test_facts(&who(), Ok(facts(vec![modified("src/a.rs")], Vec::new())));
            let closed = HashSet::from([PathBuf::from("src")]);
            let tracked = m.track(&who());
            tracked.collapsed.insert(TreeSource::Uncommitted, closed);
            on_entry(&mut m, EDIT_CALL);
            update(&mut m, key(KeyCode::Enter));
            assert_eq!(
                m.file_under_cursor().map(|(_, file)| file),
                Some(PathBuf::from("src/a.rs"))
            );
            assert!(
                m.tracked(&who())
                    .is_some_and(|t| t.collapsed(&TreeSource::Uncommitted).is_empty())
            );
        }

        #[test]
        fn a_touched_file_git_does_not_list_says_so_and_leaves_the_activity_where_it_was() {
            let mut m = reading(delegating_log(None));
            m.set_test_facts(&who(), Ok(facts(Vec::new(), Vec::new())));
            on_entry(&mut m, EDIT_CALL);
            update(&mut m, key(KeyCode::Enter));
            assert!(said_by_the_status_bar(&m).contains("src/a.rs has no diff in [3]"));
            assert!(matches!(m.hover(), Some(Hover::Activity(_))));
            assert_eq!(m.panel.back(), None);
        }

        #[test]
        fn a_file_when_there_is_no_room_for_changes_says_so() {
            let mut m = reading(delegating_log(None));
            m.set_test_facts(&who(), Ok(facts(vec![modified("src/a.rs")], Vec::new())));
            m.work_room = crate::model::WorkRoom::TooShort;
            on_entry(&mut m, EDIT_CALL);
            update(&mut m, key(KeyCode::Enter));
            assert_eq!(said_by_the_status_bar(&m), "no room for [3] at this height");
            assert!(matches!(m.hover(), Some(Hover::Activity(_))));
        }

        #[test]
        fn an_activity_still_delegating_counts_its_touched_files_but_lists_none() {
            let m = reading(delegating_log(None));
            assert_eq!(m.touched(&who()).map(<[_]>::len), Some(1));
            assert_eq!(m.listed(&who()), Some(&[][..]));
        }

        fn settled() -> (Model, SessionName) {
            let mut m = crate::fixtures::fleet(10);
            let agent = name("auth-refresh-2");
            m.set_cursor(Cursor::Entry(agent.clone()));
            let mut detail = activity_of(vec![
                said("go"),
                edit("/w/helpcentre0/auth-refresh-2/src/b.rs"),
                bash("ls", ok()),
            ]);
            detail.progress = Progress::Finished { took: None };
            m.set_activity(&agent, Ok(Some(detail)));
            m.set_test_facts(&agent, Ok(facts(vec![modified("src/b.rs")], Vec::new())));
            update(&mut m, key(KeyCode::Char('2')));
            update(&mut m, key(KeyCode::Char('0')));
            (m, agent)
        }

        #[test]
        fn a_settled_activity_lists_its_touched_files_and_enter_on_one_opens_its_diff() {
            let (mut m, agent) = settled();
            assert_eq!(m.listed(&agent).map(<[_]>::len), Some(1));
            m.track(&agent).activity_view.watch.nav.cursor =
                Some(EntryKey::Touched("src/b.rs".into()));
            m.settle();
            update(&mut m, key(KeyCode::Enter));
            assert!(
                matches!(m.hover(), Some(Hover::Diff(key)) if key.change.path == Path::new("src/b.rs"))
            );
        }

        #[test]
        fn e_on_the_activity_writes_it_as_markdown_at_the_entry_under_the_cursor() {
            let mut m = reading(delegating_log(None));
            on_entry(&mut m, EDIT_CALL);
            let effects = update(&mut m, key(KeyCode::Char('e')));
            let [
                Effect::Edit(Open::Transcript {
                    text, line, name, ..
                }),
            ] = effects.as_slice()
            else {
                panic!("one transcript to open")
            };
            assert_eq!(name, "obs-layout-4-activity");
            assert_eq!(
                text.lines().nth(line.get() - 1),
                Some(format!("### Edit {ROOT}/src/a.rs").as_str())
            );
            assert!(text.contains("### Prompt"), "{text}");
        }

        #[test]
        fn the_markdown_of_an_activity_has_the_closing_message_and_touched_files_before_the_calls()
        {
            let (mut m, agent) = settled();
            m.track(&agent).activity_view.watch.nav.cursor =
                Some(EntryKey::Touched("src/b.rs".into()));
            let effects = update(&mut m, key(KeyCode::Char('e')));
            let [Effect::Edit(Open::Transcript { text, line, .. })] = effects.as_slice() else {
                panic!("one transcript to open")
            };
            assert_eq!(
                text.lines().nth(line.get() - 1),
                Some("- `src/b.rs` (+2 \u{2212}1)"),
                "{text}"
            );
            let at = |needle: &str| {
                text.find(needle)
                    .unwrap_or_else(|| panic!("{needle}\n{text}"))
            };
            assert!(at("### Prompt") < at("### Closing message"));
            assert!(at("### Closing message") < at("### Touched files"));
            assert!(at("### Touched files") < at("## Calls"));
        }

        /// The agent's next report, with `prompts` prompts taken in all.
        fn prompted(m: &mut Model, agent: &SessionName, state: State, prompts: u64) {
            let mut next = m.activities.clone().expect("reports");
            let activity = next.get_mut(agent).expect("reports");
            activity.state = state;
            if prompts > activity.prompts {
                activity.prompt_event = activity.events + 1;
            }
            activity.prompts = prompts;
            activity.events += 1;
            update(m, Msg::Activities(next));
        }

        fn working() -> State {
            State::Working { tools: Vec::new() }
        }

        fn finished() -> State {
            State::Done { summary: None }
        }

        /// Facts as read when the agent had reported `events`.
        fn asked_at(
            m: &mut Model,
            agent: &SessionName,
            events: u64,
            pending: Vec<agent_core::ports::Change>,
        ) {
            let read = Inspected {
                asked_events: Some(events),
                ..Inspected::of(facts(pending, Vec::new()))
            };
            m.set_facts(agent, Ok(read));
        }

        /// The agent reading its activity, which has begun with `old.rs` dirty.
        fn begun() -> (Model, SessionName) {
            let mut m = crate::fixtures::fleet(10);
            let agent = name("auth-refresh-2");
            let events = m.activity(&agent).expect("reports").events;
            asked_at(&mut m, &agent, events, vec![modified("old.rs")]);
            prompted(&mut m, &agent, working(), 2);
            m.set_cursor(Cursor::Entry(agent.clone()));
            m.set_activity(&agent, Ok(Some(activity_of(Vec::new()))));
            update(&mut m, key(KeyCode::Char('2')));
            (m, agent)
        }

        fn paths(files: Option<&[crate::touched::TouchedFile]>) -> Vec<&str> {
            files
                .unwrap_or_default()
                .iter()
                .filter_map(|f| f.path.to_str())
                .collect()
        }

        #[test]
        fn a_prompt_snapshots_the_changed_files_and_only_later_changes_count() {
            let (mut m, agent) = begun();
            let now = facts(vec![modified("old.rs"), modified("sed.rs")], Vec::new());
            m.set_test_facts(&agent, Ok(now));
            m.settle();
            assert_eq!(
                paths(m.touched(&agent)),
                ["sed.rs"],
                "old.rs was already dirty"
            );
            assert_eq!(
                m.listed(&agent),
                Some(&[][..]),
                "a working activity only counts"
            );
            prompted(&mut m, &agent, finished(), 2);
            m.settle();
            assert_eq!(paths(m.listed(&agent)), ["sed.rs"]);
        }

        #[test]
        fn a_new_base_keeps_the_files_that_were_touched_and_adds_none_of_its_own() {
            let (mut m, agent) = begun();
            let mut read = |parent: &str, pending: &[&str], changed: &[&str]| {
                let listed = |paths: &[&str]| paths.iter().copied().map(modified).collect();
                let facts = agent_core::ports::WorktreeFacts {
                    compared: agent_core::ports::Compared::Branch {
                        branch: "top".parse().expect("parses"),
                        base: (&local_branch(parent, "a1")).into(),
                    },
                    ..facts(listed(pending), listed(changed))
                };
                m.set_test_facts(&agent, Ok(facts));
                m.settle();
                let touched = paths(m.touched(&agent));
                touched.into_iter().map(String::from).collect::<Vec<_>>()
            };
            read("main", &["old.rs"], &["old.rs"]);
            read("main", &["old.rs", "new.rs"], &["old.rs", "new.rs"]);
            let committed = read("main", &["old.rs"], &["old.rs", "new.rs"]);
            assert_eq!(committed, ["new.rs"]);
            let on_mid = ["old.rs", "new.rs", "mid.rs"];
            assert_eq!(read("mid", &["old.rs"], &on_mid), ["new.rs"]);
            let more = ["old.rs", "new.rs", "mid.rs", "more.rs"];
            assert_eq!(read("mid", &["old.rs"], &more), ["more.rs", "new.rs"]);
        }

        fn on_top_of(
            compared: agent_core::ports::Compared,
            changed: &[&str],
        ) -> agent_core::ports::WorktreeFacts {
            agent_core::ports::WorktreeFacts {
                compared,
                ..facts(
                    vec![modified("old.rs")],
                    changed.iter().copied().map(modified).collect(),
                )
            }
        }

        fn stacked_on(parent: &str) -> agent_core::ports::Compared {
            agent_core::ports::Compared::Branch {
                branch: "top".parse().expect("parses"),
                base: (&local_branch(parent, "a1")).into(),
            }
        }

        #[test]
        fn a_paused_rebase_touches_nothing_while_it_lasts_or_once_it_is_done() {
            let (mut m, agent) = begun();
            let detached = agent_core::ports::Compared::Detached {
                sha: "a1".into(),
                base: crate::fixtures::origin_main(),
            };
            let paused = on_top_of(detached, &["mid.rs", "top.rs"]);
            let on_trunk = agent_core::ports::Compared::Branch {
                branch: "top".parse().expect("parses"),
                base: crate::fixtures::origin_main(),
            };
            for compared in [on_trunk, stacked_on("mid")] {
                let done = on_top_of(compared, &["top.rs"]);
                for began in [&done, &paused] {
                    m.track(&agent).baseline = Baseline::of(Some(began));
                    for read in [&paused, &done] {
                        m.set_test_facts(&agent, Ok(read.clone()));
                        m.settle();
                        assert_eq!(paths(m.touched(&agent)), [""; 0]);
                    }
                }
            }
        }

        #[test]
        fn a_new_base_after_a_failed_read_or_a_paused_rebase_keeps_what_was_touched() {
            let detached = agent_core::ports::Compared::Detached {
                sha: "a1".into(),
                base: crate::fixtures::origin_main(),
            };
            for between in [
                Err(Cause::message("git timed out".into())),
                Ok(on_top_of(detached, &["mid.rs", "new.rs"])),
            ] {
                let (mut m, agent) = begun();
                let began = on_top_of(stacked_on("main"), &[]);
                m.track(&agent).baseline = Baseline::of(Some(&began));
                for read in [
                    Ok(on_top_of(stacked_on("main"), &["new.rs"])),
                    between,
                    Ok(on_top_of(stacked_on("mid"), &["mid.rs", "new.rs"])),
                ] {
                    m.set_test_facts(&agent, read);
                    m.settle();
                }
                assert_eq!(paths(m.touched(&agent)), ["new.rs"]);
            }
        }

        #[test]
        fn what_is_committed_to_a_branch_made_since_a_detached_start_was_touched() {
            let (mut m, agent) = begun();
            let base = crate::fixtures::origin_main();
            let sha = "a1".into();
            let began = on_top_of(agent_core::ports::Compared::Detached { sha, base }, &[]);
            m.track(&agent).baseline = Baseline::of(Some(&began));
            let compared = agent_core::ports::Compared::Branch {
                branch: "top".parse().expect("parses"),
                base: crate::fixtures::origin_main(),
            };
            m.set_test_facts(&agent, Ok(on_top_of(compared, &["gen.rs"])));
            m.settle();
            assert_eq!(paths(m.touched(&agent)), ["gen.rs"]);
        }

        #[test]
        fn the_same_words_typed_again_begin_a_new_activity_and_a_fresh_snapshot() {
            let (mut m, agent) = begun();
            prompted(&mut m, &agent, finished(), 2);
            let events = m.activity(&agent).expect("reports").events;
            let both = vec![modified("old.rs"), modified("sed.rs")];
            asked_at(&mut m, &agent, events, both.clone());
            prompted(&mut m, &agent, working(), 3);
            asked_at(&mut m, &agent, events + 1, both);
            m.settle();
            assert!(
                paths(m.touched(&agent)).is_empty(),
                "sed.rs belongs to the activity before"
            );
        }

        #[test]
        fn waking_after_rest_or_a_handback_keeps_the_snapshot_of_the_activity() {
            let (mut m, agent) = begun();
            let snapshot = m.track(&agent).baseline.clone();
            m.set_test_facts(&agent, Ok(facts(Vec::new(), Vec::new())));
            prompted(&mut m, &agent, State::Delegating, 2);
            prompted(&mut m, &agent, working(), 2);
            prompted(&mut m, &agent, finished(), 2);
            prompted(&mut m, &agent, working(), 2);
            assert_eq!(m.track(&agent).baseline, snapshot);
            assert_ne!(snapshot, Baseline::Unknown);
        }

        #[test]
        fn facts_asked_before_the_agents_last_report_or_after_the_prompt_are_not_a_snapshot() {
            let agent = name("auth-refresh-2");
            for (asked, why) in [(0, "before its last report"), (9, "after the prompt")] {
                let mut m = crate::fixtures::fleet(10);
                asked_at(&mut m, &agent, asked, vec![modified("old.rs")]);
                prompted(&mut m, &agent, working(), 2);
                assert_eq!(m.track(&agent).baseline, Baseline::Unknown, "{why}");
            }
            let mut m = crate::fixtures::fleet(10);
            m.set_test_facts(&agent, Ok(facts(vec![modified("old.rs")], Vec::new())));
            prompted(&mut m, &agent, working(), 2);
            assert_eq!(
                m.track(&agent).baseline,
                Baseline::Unknown,
                "facts that don't say when they were asked"
            );
        }

        #[test]
        fn edits_reported_in_the_same_poll_as_the_prompt_are_not_in_the_snapshot() {
            let agent = name("auth-refresh-2");
            let reported = m_events();
            for (asked_at_event, taken) in [(reported + 3, false), (reported, true)] {
                let mut m = crate::fixtures::fleet(10);
                let mut next = m.activities.clone().expect("reports");
                let activity = next.get_mut(&agent).expect("reports");
                activity.state = working();
                activity.prompts += 1;
                activity.prompt_event = reported + 1;
                activity.events = reported + 4;
                asked_at(&mut m, &agent, asked_at_event, vec![modified("old.rs")]);
                update(&mut m, Msg::Activities(next));
                assert_eq!(
                    m.track(&agent).baseline != Baseline::Unknown,
                    taken,
                    "a read asked at event {asked_at_event} of a prompt at {} and edits to {}",
                    reported + 1,
                    reported + 4
                );
            }
        }

        /// The events the fleet's agent had reported before the test's prompt.
        fn m_events() -> u64 {
            let m = crate::fixtures::fleet(10);
            m.activity(&name("auth-refresh-2")).expect("reports").events
        }

        #[test]
        fn an_agent_first_seen_mid_activity_has_no_snapshot_and_one_that_appears_later_does() {
            let mut m = crate::fixtures::fleet(10);
            let all = m.activities.take().expect("reports");
            update(&mut m, Msg::Activities(all.clone()));
            assert_eq!(m.track(&who()).baseline, Baseline::Unknown);

            let newcomer = name("auth-refresh-2");
            let mut without = all.clone();
            without.remove(&newcomer);
            update(&mut m, Msg::Activities(without));
            let events = all[&newcomer].events;
            asked_at(&mut m, &newcomer, events, vec![modified("old.rs")]);
            update(&mut m, Msg::Activities(all));
            assert_ne!(m.track(&newcomer).baseline, Baseline::Unknown);
        }

        #[test]
        fn escape_after_moving_on_to_another_agents_document_does_not_jump_to_the_old_activity() {
            let mut m = reading(delegating_log(None));
            m.set_test_facts(&who(), Ok(facts(vec![modified("src/a.rs")], Vec::new())));
            on_entry(&mut m, EDIT_CALL);
            update(&mut m, key(KeyCode::Enter));
            assert!(m.panel.back().is_some());

            update(&mut m, key(KeyCode::Char('l')));
            let other = name("auth-refresh-2");
            m.set_cursor(Cursor::Entry(other.clone()));
            update(&mut m, key(KeyCode::Char('2')));
            update(&mut m, key(KeyCode::Char('0')));
            assert!(m.panel.in_main());
            update(&mut m, key(KeyCode::Esc));
            assert!(
                matches!(m.panel, Panel::Agent { .. }),
                "back to [2], not to the first agent's activity: {:?}",
                m.panel
            );
        }

        #[test]
        fn selecting_another_agent_forgets_the_way_back_before_any_key() {
            let mut m = reading(delegating_log(None));
            m.set_test_facts(&who(), Ok(facts(vec![modified("src/a.rs")], Vec::new())));
            on_entry(&mut m, EDIT_CALL);
            update(&mut m, key(KeyCode::Enter));
            assert!(m.panel.back().is_some());
            m.set_cursor(Cursor::Entry(name("auth-refresh-2")));
            m.settle();
            assert_eq!(m.panel.back(), None);
        }

        #[test]
        fn escape_closes_an_open_commit_before_it_returns_to_the_activity() {
            let mut m = reading(delegating_log(None));
            m.set_test_facts(&who(), Ok(facts(vec![modified("src/a.rs")], Vec::new())));
            on_entry(&mut m, EDIT_CALL);
            update(&mut m, key(KeyCode::Enter));
            m.opened = Some(Opened::Commit(agent_core::testing::commit("abc", "s")));
            update(&mut m, key(KeyCode::Esc));
            assert!(m.opened.is_none());
            assert!(m.panel.back().is_some(), "still where the jump put it");
            update(&mut m, key(KeyCode::Esc));
            assert!(matches!(m.hover(), Some(Hover::Activity(_))));
        }

        #[test]
        fn a_checkout_reached_through_a_symlink_is_one_file_in_the_activity() {
            let mut m = reading(vec![
                said("go"),
                edit("/real/obs-layout-4/src/a.rs"),
                edit(&format!("{ROOT}/src/a.rs")),
            ]);
            let read = Inspected {
                real_root: Some("/real/obs-layout-4".into()),
                ..Inspected::of(facts(vec![modified("src/a.rs")], Vec::new()))
            };
            m.set_facts(&who(), Ok(read));
            m.settle();
            assert_eq!(paths(m.touched(&who())), ["src/a.rs"]);
        }

        #[test]
        fn the_files_of_another_agents_activity_are_not_this_ones() {
            let m = reading(delegating_log(None));
            assert_eq!(m.touched(&name("auth-refresh-2")), None);
            assert_eq!(m.listed(&name("auth-refresh-2")), None);
        }
    }
    mod actions_chord;
    mod closing;
    mod command_output;
    mod continuing;
    mod elsewhere;
    mod entering;
    mod focus_chords;
    mod folders;
    mod marks;
    mod moving;
    mod nav_key;
    mod nav_toggle;
    mod no_repo;
    mod paste;
    mod picker;
    mod preview_scroll;
    mod pull_requests;
    mod restart;
    mod send_edit;
    mod switching;
    mod titles;
}
