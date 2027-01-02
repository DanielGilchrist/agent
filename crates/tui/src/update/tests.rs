use crate::track::{LOG_REFRESH, LOG_SLOW_REFRESH, PROBE_EVERY, TreeSource};

use crate::model::{Found, Unsent};

use agent_core::activity::Hold;
use agent_core::branches::RepoWorktrees;
use agent_core::discover::{Observation, assemble};
use agent_core::paths::{Layout, RepoRoot};
use agent_core::pulls::BranchPullRequest;
use agent_core::revision::{BranchBase, BranchRange, Commit};
use agent_core::sessions::{Identity, SessionInfo, SessionStatus};
use agent_core::testing::{commit, edited_refs, local_branch, remote_branch, sha};
use crossterm::event::KeyEvent;

use super::*;
use crate::fixtures::{asking, name, reported, tick, wt};
use crate::model::{Blocked, CheckoutNaming, Launchable, NameCheck, PrBranch, Row, Visibility};

mod actions;
mod activity_panel;
mod branches;
mod cursor;
mod documents;
mod editor;
mod forms;
mod inspecting;
mod listing;
mod logs;
mod messages;
mod new_agent;
mod panels;
mod peek;
mod repos;
mod seen;
mod tabs;
mod tracking;
mod tree;

fn own_head(branch: &str) -> agent_core::pulls::PullRequestHead {
    agent_core::pulls::PullRequestHead {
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

fn rows(rows: &[Pick]) -> String {
    format!("{rows:?}")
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
    let changed: Vec<agent_core::changes::Change> = (0..files)
        .map(|i| {
            agent_core::changes::Change::untracked(
                format!("src/f{i}.rs"),
                agent_core::changes::Added::Unread,
            )
        })
        .collect();
    m.set_test_facts(
        &name("fix"),
        Ok(agent_core::changes::WorktreeFacts {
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

fn with_scopes(m: &mut Model) {
    use agent_core::changes::{Change, Edit, Lines, TrackedState};
    let change = |path: &str, added, state| {
        Change::tracked(path, Lines::Counted { added, removed: 0 }, state)
    };
    let edited = TrackedState::Unstaged(Edit::Modified);
    m.set_test_facts(
        &name("fix"),
        Ok(agent_core::changes::WorktreeFacts {
            ahead: 3,
            compared: agent_core::changes::Compared::Branch {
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

fn closed(m: &Model) -> Vec<String> {
    m.tracked(&name("fix"))
        .into_iter()
        .flat_map(|t| t.collapsed(&TreeSource::Uncommitted))
        .map(|p| p.to_string_lossy().into_owned())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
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

fn branch_lookup(effects: &[Effect]) -> Option<(u64, Ticket)> {
    effects.iter().find_map(|e| match e {
        Effect::LookUpBranch { pr, ticket } => Some((pr.number, *ticket)),
        _ => None,
    })
}

mod interrupts;

mod approvals;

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

/// What [0], [2] and [3] follow: the agent they show, the session in
/// the pane and [3]'s files.
fn following(m: &Model) -> (Option<String>, Option<String>, Vec<String>) {
    (
        m.selected_entry().map(|e| e.name().to_string()),
        m.pane.session().map(ToString::to_string),
        tree_labels(m),
    )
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

/// Agents with `web`'s main checkout live beside an idle `demo`, and
/// `api`'s idle beside a live `fix`.
fn beside_hidden_checkouts() -> Model {
    web_and_api(vec![
        crate::fixtures::live("web", "/src/web"),
        crate::fixtures::live("fix", "/w/api/fix"),
    ])
}

fn web_and_api(sessions: Vec<agent_core::sessions::SessionInfo>) -> Model {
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

fn edits(effects: &[Effect]) -> usize {
    effects
        .iter()
        .filter(|e| matches!(e, Effect::Edit(_)))
        .count()
}

fn stacked_branch_fixture() -> Model {
    use agent_core::changes::{Change, Lines, TrackedState};

    let mut m = crate::fixtures::fleet(10);
    let agent = name("obs-layout-4");
    m.set_cursor(Cursor::Entry(agent.clone()));
    let root = crate::fixtures::root(&m);
    let pulls = vec![
        crate::fixtures::stacked_pr(41, "feature", "main"),
        crate::fixtures::stacked_pr(42, "feature-child", "feature"),
    ];
    crate::fixtures::list_pulls(&mut m, &root, pulls);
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

type Asked = (PullRequest, ListedAs);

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

fn status(m: &Model) -> String {
    m.status
        .as_ref()
        .map(|s| s.text.clone())
        .unwrap_or_default()
}

fn open_box(m: &mut Model) {
    set_state(m, AGENT, working(), 1);
    m.set_cursor(Cursor::Entry(name(AGENT)));
    update(m, key(KeyCode::Char('s')));
}

fn drafted(path: &str, text: &str) -> crate::review::Comment {
    let line = crate::fixtures::line_info(path, text, 1);
    crate::review::Comment::on(&[&line], None, "Fix.").expect("a comment")
}

const AGENT: &str = "auth-refresh-2";

fn report(m: &mut Model, mut activity: Activity) -> Vec<Effect> {
    activity.events = m.activity(&name(AGENT)).map_or(0, |a| a.events) + 1;
    update(m, Msg::Activities(HashMap::from([(name(AGENT), activity)])))
}

fn at_work() -> Model {
    let mut m = crate::fixtures::fleet(10);
    m.set_cursor(Cursor::Entry(name("payroll-fix-3")));
    m
}

fn story() -> Vec<agent_core::transcript::LogEntry> {
    use crate::log::fixtures::{bash, said};
    use agent_core::transcript::{CallState, Summary};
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

/// [0] focused on `activity`, the working agent's current one.
fn reading(m: &mut Model, activity: agent_core::transcript::ActivityDetail) -> SessionName {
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

mod reading_again;

mod actions_chord;
mod closing;
mod command_output;
mod continuing;
mod deleting;
mod elsewhere;
mod entering;
mod focus_chords;
mod folders;
mod links;
mod marks;
mod moving;
mod nav_key;
mod nav_toggle;
mod no_repo;
mod paste;
mod picker;
mod preview_scroll;
mod pull_requests;
mod removing;
mod restart;
mod send_edit;
mod switching;
mod titles;
mod typing;
