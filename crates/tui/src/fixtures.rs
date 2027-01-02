//! Models for tests, built the way discovery builds them.

use std::collections::HashMap;
use std::time::Duration;

use agent_core::activity::{
    About, Activity, AgentId, Common, Current, InConversation, InterruptSignal, Join, Launch,
    ListedCommand, Reported, Session, State, Subagent, Talk, Tool, ToolId, TranscriptRef,
};
use agent_core::branches::{Checkout, RepoWorktrees};
use agent_core::changes::{Added, Change, Compared, Lines, TrackedState, WorktreeFacts};
use agent_core::discover::{Observation, Searched, SearchedFolder, SeenFolder, assemble};
use agent_core::model::{Head, OneOff, Worktree};
use agent_core::names::{SessionName, Title};
use agent_core::paths::{Layout, RepoRoot};
use agent_core::sessions::{Identity, Place, SessionInfo, SessionStatus};
use agent_core::transcript::{CallSeen, CallsSeen, Probe, TranscriptStamp};

use crate::model::{Company, Connection, Cursor, Mode, Model, Moment, Pane};
use crate::update::{Effect, update};
use crate::worker::Msg;

/// What each attach in `effects` waits to do, as the pane that carries it says.
pub fn attach_landings(m: &Model, effects: &[Effect]) -> Vec<crate::model::Landing> {
    effects
        .iter()
        .filter_map(|effect| match (effect, &m.pane) {
            (
                Effect::Attach { ticket, .. },
                Pane::Connecting {
                    ticket: waiting,
                    landing,
                    ..
                },
            ) if ticket == waiting => Some(landing.clone()),
            _ => None,
        })
        .collect()
}

/// What the connection the pane is waiting for would do if it arrived now.
pub fn pending_arrival(m: &Model) -> crate::model::Arrival {
    match &m.pane {
        Pane::Connecting { ticket, .. } => m.arrival(*ticket),
        _ => panic!("the pane is not connecting"),
    }
}

/// A pane waiting for `agent` to do `landing`, and what that does now.
pub fn arrival_for(
    m: &mut Model,
    agent: &str,
    landing: crate::model::Landing,
) -> crate::model::Arrival {
    let ticket = m.ticket();
    m.set_cursor(Cursor::Entry(name(agent)));
    m.set_pane(Pane::Connecting {
        name: name(agent),
        ticket,
        landing,
    });
    m.arrival(ticket)
}

/// The keys a `[keys]` table with these lines resolves to in a terminal.
pub fn sendable(keys: &str, keyboard: crate::keyspec::Keyboard) -> crate::keyspec::Sendable {
    let config: agent_core::config::Config = format!("[keys]\n{keys}").parse().expect("parses");
    crate::keyspec::Sendable::resolve(config.keys, keyboard)
}

/// The company of an agent whose other window is an nvim tab.
pub fn in_nvim() -> Company {
    Company::of(vec![Place::Nvim])
}

/// Answers the newest look as finding `windows` (sessions by company), and
/// every other agent alone.
pub fn sighted(m: &mut Model, windows: &[(&str, Company)]) -> Vec<Effect> {
    let ticket = m.current_look().expect("a look was asked for");
    let found = windows
        .iter()
        .map(|(agent, company)| (name(agent), Ok(company.clone())))
        .collect();
    update(
        m,
        Msg::Elsewhere {
            ticket,
            found: Ok(found),
        },
    )
}

pub const PATIENCE: Duration = Duration::from_secs(30);

/// A pty running `cat` as the pane's client for `agent`.
pub fn connect(m: &mut Model, agent: &str, mode: Mode) {
    connect_with(m, agent, mode, cat());
}

fn connect_with(
    m: &mut Model,
    agent: &str,
    mode: Mode,
    term: agent_term::Terminal<Box<dyn agent_term::Emulator>>,
) {
    m.pane = Pane::Connected(Connection {
        name: name(agent),
        term,
        mode,
        opened: m.clock.mono(),
        id: agent_core::sessions::ClientId::new(1),
        drag: None,
    });
}

/// A terminal whose program has asked for SGR mouse reports.
pub fn mouse_cat() -> agent_term::Terminal<Box<dyn agent_term::Emulator>> {
    let mut term = spawn(
        &agent_core::process::LaunchSpec::new("sh")
            .arg("-c")
            .arg("printf '\\033[?1000h\\033[?1006h'; exec sleep 30"),
    );
    agent_term::wait_until(
        &mut term,
        "the program asks for mouse reports",
        PATIENCE,
        |term| term,
        |term| {
            let _ = term.pump();
            term.modes().mouse == agent_term::MouseReporting::Sgr
        },
    );
    term
}

pub fn connect_mouse(m: &mut Model, agent: &str, mode: Mode) {
    connect_with(m, agent, mode, mouse_cat());
}

/// Connects the pane to `sh -c script`.
pub fn connect_sh(m: &mut Model, agent: &str, script: &str) {
    let term = spawn(
        &agent_core::process::LaunchSpec::new("sh")
            .arg("-c")
            .arg(script),
    );
    connect_with(m, agent, Mode::Nav, term);
}

pub fn cat() -> agent_term::Terminal<Box<dyn agent_term::Emulator>> {
    spawn(&agent_core::process::LaunchSpec::new("cat"))
}

fn spawn(
    spec: &agent_core::process::LaunchSpec,
) -> agent_term::Terminal<Box<dyn agent_term::Emulator>> {
    let size = agent_term::area_size(ratatui::layout::Rect::new(0, 0, 80, 24)).expect("size");
    agent_term::Terminal::spawn(
        spec,
        size,
        Box::new(agent_term::Ghostty::new(size)) as Box<dyn agent_term::Emulator>,
    )
    .expect("a pty")
}

/// The peek float watching `agent`'s session, which the other window shows
/// at 200 by 50.
pub fn watch(m: &mut Model, agent: &str) {
    let size = |n| std::num::NonZeroU16::new(n).expect("nonzero");
    let seen = agent_term::TermSize {
        cols: size(200),
        rows: size(50),
    };
    m.peek = Some(crate::model::Peek::Watch(crate::model::Watch {
        name: name(agent),
        view: crate::model::WatchView::Watched(Box::new(crate::model::Watcher {
            term: cat(),
            opened: m.clock.mono(),
            seen,
            measure: crate::model::Measure::Idle,
        })),
    }));
}

/// A fleet with the cursor on `agent`, whose other window has the pane paused.
pub fn elsewhere_on(agent: &str) -> Model {
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name(agent)));
    m.pane = Pane::Elsewhere { name: name(agent) };
    m.record_company(&name(agent), in_nvim());
    m
}

pub fn nz(n: usize) -> std::num::NonZeroUsize {
    std::num::NonZeroUsize::new(n).expect("a line number")
}

/// An added line `new` of `path`, as the diff view lists it.
pub fn line_info(path: &str, text: &str, new: usize) -> crate::review::LineInfo {
    crate::review::LineInfo {
        row: 0,
        height: 1,
        path: path.into(),
        kind: crate::review::LineKind::Added,
        old: None,
        new: Some(new),
        text: text.into(),
        edit: nz(new),
    }
}

pub fn name(s: &str) -> SessionName {
    s.parse().expect("parses")
}

pub fn wt(path: &str) -> Worktree {
    Worktree {
        path: path.into(),
        head: Head::Detached,
    }
}

pub fn reported(state: State, secs_ago: u64) -> Activity {
    let since = moment().wall() - Duration::from_secs(secs_ago);
    let mut activity = Activity::fresh(since);
    activity.state = state;
    activity.current = Some(InConversation {
        current: Current {
            at: TranscriptRef::new("/t/s.jsonl"),
            talk: Talk::Spoken,
        },
        prompt: Some("go".into()),
        title: None,
    });
    activity.prompts = 1;
    activity.prompt_event = 1;
    activity.events = 1;
    activity
}

pub fn asking(question: &str, secs_ago: u64) -> Activity {
    let activity = reported(State::Working { tools: Vec::new() }, secs_ago);
    let asked = Reported::main(Common::Asked {
        question: question.into(),
        about: About::Unknown,
    });
    let since = activity.since;
    Activity::next(Some(activity), asked, since)
}

/// `agent`'s activity once it reported `reported`, `secs_ago`.
pub fn reports(m: &mut Model, agent: &SessionName, reported: Reported, secs_ago: u64) {
    let at = m.clock.wall() - Duration::from_secs(secs_ago);
    let activities = m.activities.get_or_insert_default();
    let before = activities.remove(agent);
    activities.insert(agent.clone(), Activity::next(before, reported, at));
}

/// A background command as a harness lists it.
pub fn listed(id: &str, command: &str) -> ListedCommand {
    ListedCommand {
        id: id.parse().expect("shows"),
        command: command.parse().expect("not blank"),
        description: None,
    }
}

/// Lists `commands` as running for `agent`, first named `for_how_long` ago,
/// leaving everything else about its activity as it was.
pub fn run_commands(
    m: &mut Model,
    agent: &str,
    commands: &[ListedCommand],
    for_how_long: Duration,
) {
    let activities = m.activities.get_or_insert_default();
    let before = activities
        .remove(&name(agent))
        .unwrap_or_else(|| reported(State::Idle, 1));
    let after = agent_core::activity::testing::with_commands(
        before,
        commands,
        for_how_long,
        m.clock.wall(),
    );
    activities.insert(name(agent), after);
}

/// The answer `result` to a read of the output of `agent`'s command `task`,
/// as the worker would give it to the request just made.
pub fn heard_output(
    m: &mut Model,
    agent: &str,
    task: &str,
    result: Result<agent_core::transcript::CommandOutput, crate::cause::Cause>,
) {
    let ticket = m.ticket();
    let moment = m.clock;
    let watch = m
        .track(&name(agent))
        .command_outputs
        .entry(task.parse().expect("shows"))
        .or_default();
    watch.ask(ticket, crate::model::Presence::Listed, moment.mono());
    watch.hear(ticket, result, moment);
}

/// `agent` with a question open.
pub fn ask(m: &mut Model, agent: &str) {
    m.activities
        .get_or_insert_default()
        .insert(name(agent), asking("rm?", 1));
}

/// `agent` asking since a minute ago to run a command, which a read of its
/// transcript can show was let run.
pub fn ask_to_run(m: &mut Model, agent: &str, command: &str) {
    let who = name(agent);
    m.activities.get_or_insert_default().insert(
        who.clone(),
        reported(State::Working { tools: Vec::new() }, 60),
    );
    let started = Common::ToolStarted {
        id: ToolId::new("toolu_1"),
        tool: "Bash".into(),
        target: Some(command.into()),
    };
    let asked = Common::Asked {
        question: format!("Bash: {command}"),
        about: About::Call {
            tool: "Bash".into(),
            target: Some(command.into()),
        },
    };
    for event in [started, asked] {
        let reported = Reported {
            interrupts: InterruptSignal::Transcript,
            ..Reported::main(event)
        };
        let reported = reported.at_transcript(Some(TranscriptRef::new("/t/s.jsonl")));
        reports(m, &who, reported, 60);
    }
}

/// Answers the read of `agent`'s transcript in `effects` as finding the call
/// it asks about got as far as `seen` `secs_ago`, the way the worker does: what that moves
/// is stored, and every agent's activity follows the answer.
pub fn found_call(
    m: &mut Model,
    effects: &[Effect],
    agent: &str,
    seen: fn(std::time::SystemTime) -> CallSeen,
    secs_ago: u64,
) {
    let standing = effects
        .iter()
        .find_map(|e| match e {
            Effect::ProbeTranscript {
                name: asked,
                standing,
                ..
            } if *asked == name(agent) => Some(standing.clone()),
            _ => None,
        })
        .expect("its transcript is read");
    let at = m.clock.wall() - Duration::from_secs(secs_ago);
    let calls = standing.calls().map(|call| (call.clone(), seen(at)));
    let probe = Probe::Calls(
        TranscriptStamp::new(10, None),
        CallsSeen::of(calls).expect("it asks about a call"),
    );
    let moved = standing.moved_by(&probe);
    update(
        m,
        Msg::Probed {
            name: name(agent),
            standing,
            result: Ok(probe),
        },
    );
    if let Some(to) = moved {
        let mut activities = m.activities.clone().expect("reported");
        let activity = activities.remove(&name(agent)).expect("reported");
        activities.insert(name(agent), activity.moved(&to, m.clock.wall()));
        update(m, Msg::Activities(activities));
    }
}

const REPOS: [&str; 5] = ["helpcentre", "agent-tui", "tools_cli", "ledger", "payroll"];
const AGENTS: [&str; 8] = [
    "triage-flow",
    "rate-limit",
    "auth-refresh",
    "payroll-fix",
    "obs-layout",
    "bell-fix",
    "docs-sweep",
    "leave-request",
];
/// Entries per repo: its main checkout and four agents.
const PER_REPO: usize = 5;

/// What the `k`th entry of a [`fleet`] is doing, cycling through every
/// state a card shows. `None` leaves it without a report: idle when live.
fn doing(k: usize) -> Option<Activity> {
    let path = |p: &str| Some(p.to_string());
    match k % 9 {
        0 => Some(asking("Bash: pnpm test --filter triage", 240)),
        1 => Some(reported(
            State::Failed {
                reason: "rate limit".into(),
            },
            120,
        )),
        2 => Some(reported(
            State::Done {
                summary: Some(
                    "Added token refresh with retry and a **401** interceptor.\n\n14 tests pass. \
                     I didn't open a PR because the branch is behind main by 2."
                        .into(),
                ),
            },
            720,
        )),
        3 => Some(reported(
            State::Working {
                tools: vec![Tool {
                    id: ToolId::new("t1"),
                    name: "Edit".into(),
                    target: path("src/payroll/rules/overtime/calc.ts"),
                    since: moment().wall() - Duration::from_secs(38),
                }],
            },
            38,
        )),
        4 => {
            let mut activity = reported(State::Delegating, 180);
            for (i, description) in ["Adversarial review: modelling", "Reverting memo edit", ""]
                .into_iter()
                .enumerate()
            {
                activity.subagents.insert(
                    AgentId::new(format!("s{i}")),
                    Subagent::running(
                        "general-purpose",
                        Some(description.into()),
                        Launch::Background,
                        moment().wall() - Duration::from_secs(30 + 10 * i as u64),
                    ),
                );
            }
            Some(activity)
        }
        5 => Some(reported(State::Working { tools: Vec::new() }, 10)),
        _ => None,
    }
}

/// Whether the `k`th entry of a [`fleet`] has a session.
fn session(k: usize, cwd: &str, name: &SessionName) -> Option<SessionInfo> {
    let status = match k % 9 {
        7 => SessionStatus::Exited {
            cwd: Some(cwd.into()),
        },
        8 => return None,
        _ => SessionStatus::Live {
            cwd: Some(cwd.into()),
        },
    };
    Some(SessionInfo {
        name: name.clone(),
        status,
        identity: Identity::Unidentified,
    })
}

fn fleet_facts(k: usize) -> WorktreeFacts {
    let files = [
        (
            "src/triage/flow.ts",
            Some(Lines::Counted {
                added: 9,
                removed: 3,
            }),
        ),
        (
            "src/triage/flow.test.ts",
            Some(Lines::Counted {
                added: 75,
                removed: 0,
            }),
        ),
        (
            "src/shared/types.ts",
            Some(Lines::Counted {
                added: 2,
                removed: 0,
            }),
        ),
        ("assets/logo.png", Some(Lines::Binary)),
        ("notes/plan.md", None),
        (
            "crates/tui/src/view/sidebar.rs",
            Some(Lines::Counted {
                added: 412,
                removed: 120,
            }),
        ),
    ];
    let changed: Vec<Change> = files
        .iter()
        .take(k % 7)
        .map(|(path, lines)| match lines {
            Some(lines) => Change::tracked(*path, *lines, TrackedState::Committed),
            None => Change::untracked(*path, Added::Unread),
        })
        .collect();
    WorktreeFacts {
        ahead: k % 3,
        behind: k % 2,
        pending: changed.clone(),
        changed,
        compared: Compared::Branch {
            branch: "feature".parse().expect("parses"),
            base: origin_main(),
        },
    }
}

pub fn model(start_dir: &str) -> Model {
    Model::new(
        start_dir.into(),
        None,
        "claude".parse().expect("parses"),
        "claude".into(),
        agent_core::testing::NAME_LIMIT,
        None,
        moment(),
    )
}

/// A tick with no time passed since the model's clock.
pub fn tick(m: &mut Model) -> Vec<crate::update::Effect> {
    let now = m.clock;
    crate::update::tick_at(m, now)
}

/// The time every fixture's model is at, so an age reads the same however
/// long the test takes to build it.
pub fn moment() -> Moment {
    static NOW: std::sync::LazyLock<Moment> = std::sync::LazyLock::new(Moment::now);
    *NOW
}

/// A worktree with nothing changed, on a detached checkout with no base.
pub fn unchanged() -> WorktreeFacts {
    WorktreeFacts::unchanged(Compared::NoBase {
        checkout: Checkout::Detached("abc1234".into()),
    })
}

/// A worktree with `pending` files uncommitted and `changed` since the fork.
pub fn facts(pending: Vec<Change>, changed: Vec<Change>) -> WorktreeFacts {
    WorktreeFacts {
        pending,
        changed,
        ..unchanged()
    }
}

/// A file committed with two lines added and one removed.
pub fn modified(path: &str) -> Change {
    Change::tracked(
        path,
        Lines::Counted {
            added: 2,
            removed: 1,
        },
        TrackedState::Committed,
    )
}

/// `n` entries over repos of [`PER_REPO`] (each repo's main checkout, then
/// its agents), in states cycling through every kind a card shows, with
/// git facts that overlap within a repo.
pub fn fleet(n: usize) -> Model {
    fleet_beside(n, &[])
}

/// A [`fleet`] and live agents with no repo called `folders`.
pub fn fleet_beside(n: usize, folders: &[&str]) -> Model {
    let untitled: Vec<_> = folders.iter().map(|folder| (*folder, None)).collect();
    fleet_doing(n, &untitled)
}

/// A [`fleet`] and live agents with no repo, each with the task it was started
/// with. Those with one are pinned.
pub fn fleet_doing(n: usize, folders: &[(&str, Option<&str>)]) -> Model {
    fleet_with(n, folders, &[])
}

/// A [`fleet_doing`] beside agents with no repo that were never started.
pub fn fleet_with(
    n: usize,
    folders: &[(&str, Option<&str>)],
    idle: &[(&str, Option<&str>)],
) -> Model {
    let layout = Layout::new("/w".into()).expect("absolute");
    let mut sessions = Vec::new();
    let mut repos = Vec::new();
    let mut activities = HashMap::new();
    let mut facts_of = HashMap::new();
    let mut pins = Vec::new();
    for (r, start) in (0..n).step_by(PER_REPO).enumerate() {
        let repo = format!("{}{}", REPOS[r % REPOS.len()], r / REPOS.len());
        let main = format!("/src/{repo}");
        let agents: Vec<String> = (start + 1..n.min(start + PER_REPO))
            .map(|k| format!("{}-{k}", AGENTS[k % AGENTS.len()]))
            .collect();
        let entries = std::iter::once((repo.clone(), main.clone())).chain(
            agents
                .iter()
                .map(|agent| (agent.clone(), format!("/w/{repo}/{agent}"))),
        );
        for (offset, (entry, cwd)) in entries.enumerate() {
            let k = start + offset;
            let entry = name(&entry);
            sessions.extend(session(k, &cwd, &entry));
            if let Some(activity) = doing(k) {
                activities.insert(entry.clone(), activity);
            }
            if k % 10 == 0 {
                pins.push(entry.clone());
            }
            facts_of.insert(entry, Ok(fleet_facts(k)));
        }
        repos.push((
            RepoRoot::new(main.clone().into()).expect("absolute"),
            RepoWorktrees {
                main: wt(&main),
                linked: agents
                    .iter()
                    .map(|agent| wt(&format!("/w/{repo}/{agent}")))
                    .collect(),
            },
        ));
    }
    pins.extend(
        folders
            .iter()
            .filter_map(|(folder, task)| task.map(|_| name(folder))),
    );
    sessions.extend(
        folders
            .iter()
            .map(|(folder, _)| live(folder, &format!("/w/.no-repo/{folder}"))),
    );
    let observation = Observation {
        sessions: agent_core::testing::standing(sessions),
        repos,
        folders: folders
            .iter()
            .chain(idle)
            .map(|(folder, task)| SeenFolder {
                folder: layout.own_folder(folder.parse().expect("parses")),
                about: OneOff {
                    typed: task.and_then(|task| Title::of(&task.parse().expect("parses"))),
                    ..OneOff::default()
                },
            })
            .collect(),
        ..Observation::default()
    };
    let snapshot = assemble(
        &observation,
        &layout,
        &pins,
        agent_core::testing::NAME_LIMIT,
    )
    .0
    .with_usual_parent((n > 0).then(|| "/src".into()));
    let mut m = model("/elsewhere");
    m.view = crate::model::View::Focus;
    update(&mut m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
    m.catalogue.replace(Vec::new(), Vec::new());
    m.config_path = "/config/config.toml".into();
    m.activities = Some(activities);
    for (name, facts) in facts_of {
        m.set_facts(&name, facts.map(crate::model::Inspected::of));
    }
    read_refs(&mut m);
    m.revalidate();
    m.changes_view = crate::tree::ChangesView::Flat;
    m
}

/// An agent with no repo that was started to do `task` and isn't running, with
/// the cursor on it.
pub fn exited_with_no_repo(agent: &str, task: &str) -> Model {
    let about = OneOff {
        typed: Title::of(&task.parse().expect("parses")),
        ..OneOff::default()
    };
    exited_one_off(agent, about)
}

/// An exited agent with no repo, with the cursor on it.
pub fn exited_one_off(agent: &str, about: OneOff) -> Model {
    let layout = Layout::new("/w".into()).expect("absolute");
    let observation = Observation {
        folders: vec![SeenFolder {
            folder: layout.own_folder(agent.parse().expect("parses")),
            about,
        }],
        sessions: agent_core::testing::standing(vec![SessionInfo {
            status: SessionStatus::Exited {
                cwd: Some(format!("/w/.no-repo/{agent}").into()),
            },
            ..live(agent, "/")
        }]),
        ..Observation::default()
    };
    let limit = agent_core::testing::NAME_LIMIT;
    let snapshot = assemble(&observation, &layout, &[], limit).0;
    let mut m = model("/elsewhere");
    update(&mut m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
    m.set_cursor(crate::model::Cursor::Entry(name(agent)));
    m
}

pub fn catalogued(m: &mut Model, repos: impl IntoIterator<Item = RepoRoot>) {
    m.catalogue
        .replace(vec![searched("/found", repos)], Vec::new());
}

pub fn searched(dir: &str, repos: impl IntoIterator<Item = RepoRoot>) -> Searched {
    Searched::Folder(SearchedFolder::new(dir.into(), dir.into(), repos))
}

/// What is found at `at`, once there are repos at `repos` in it.
pub fn source_at(at: &std::path::Path, repos: &[&str]) -> agent_core::discover::SourceKind {
    for repo in repos {
        std::fs::create_dir_all(at.join(repo).join(".git")).expect("creates");
    }
    let layout = Layout::new("/w".into()).expect("absolute");
    agent_core::discover::SourceKind::of(at, None, &layout)
}

/// A session launched `ago` ago, with nothing reported since.
pub fn launched(ago: Duration) -> Session {
    Session::Launched {
        join: Join::Untraced,
        at: moment().wall() - ago,
    }
}

pub fn booting() -> Session {
    Session::Booting {
        join: Join::Untraced,
    }
}

/// The plan for removing `agent` as `world` is now.
pub fn planned_removal(
    world: &agent_core::testing::World,
    agent: &str,
) -> agent_core::ops::RemovalPlan {
    let found = agent_core::ops::to_remove(world.svc(), &name(agent)).expect("removable");
    let agent_core::ops::ToRemove::Agent(target) = found else {
        panic!("only a record: {found:?}");
    };
    agent_core::ops::plan_removal(world.svc(), target)
        .expect("plans")
        .elsewhere()
        .expect("not own")
}

pub fn branches_in<'a>(
    world: &agent_core::testing::World,
    branches: impl IntoIterator<Item = (&'a str, agent_core::branches::Backing)>,
) -> agent_core::ops::BranchChoices {
    let found = branches.into_iter();
    let found =
        found.map(|(name, backing)| (agent_core::testing::local_branch(name, "a1"), backing));
    *world.vcs.deletable.lock().expect("lock") = found.collect();
    agent_core::ops::list_branches(world.svc(), world.vcs.root.clone())
        .expect("lists")
        .choices
        .expect("there are some")
}

/// The agent with no repo `agent` as something goes on from it.
pub fn before(agent: &str) -> agent_core::predecessor::Predecessor {
    let layout = Layout::new("/w".into()).expect("absolute");
    agent_core::predecessor::Predecessor {
        folder: layout.own_folder(agent.parse().expect("parses")),
        title: None,
    }
}

/// The plan for moving the agent with no repo `agent` to `repos/<to>`, whose
/// folder in `world` holds what the test put there. It was started and is as
/// `status` says.
pub fn planned_move(
    world: &agent_core::testing::World,
    agent: &str,
    to: &str,
    status: fn(Option<std::path::PathBuf>) -> SessionStatus,
) -> agent_core::ops::MovePlan {
    let talked = agent_core::activity::TranscriptRef::new("/talked.jsonl");
    let record = unlaunched(world).launched_into(talked);
    planned_move_of(world, agent, to, status, record)
}

/// The record of an agent with no repo that was never launched.
pub fn unlaunched(world: &agent_core::testing::World) -> agent_core::record::AgentRecord {
    let harness = world.harness().id().clone();
    let task = "pull stats".parse().expect("a prompt");
    agent_core::record::AgentRecord::with_no_repo(harness, task)
}

/// [`planned_move`] for the agent `record` is of.
pub fn planned_move_of(
    world: &agent_core::testing::World,
    agent: &str,
    to: &str,
    status: fn(Option<std::path::PathBuf>) -> SessionStatus,
    record: agent_core::record::AgentRecord,
) -> agent_core::ops::MovePlan {
    let folder = world.own_folder(agent);
    let mut records = world.store.records.lock().expect("lock");
    records.insert(name(agent), record);
    drop(records);
    world.add_session(agent, status(Some(folder.path().to_path_buf())));
    let repos = world.layout.root().with_file_name("repos");
    std::fs::create_dir_all(&repos).expect("creates");
    let to = repos.join(to);
    let root = RepoRoot::new(to.clone()).expect("absolute");
    let mut others = world.vcs.other_repos.lock().expect("lock");
    others.insert(to.clone(), root);
    drop(others);
    world.vcs.not_repos.lock().expect("lock").push(repos);
    agent_core::ops::plan_move(world.svc(), &folder, &to)
        .expect("plans")
        .elsewhere()
        .expect("not own")
}

/// What restarting `agent` comes to, which `world` gets, which `world` gets doing `doing`.
pub fn restart_approval(
    world: &agent_core::testing::World,
    agent: &str,
    doing: agent_core::testing::Doing,
) -> agent_core::ops::RestartApproval {
    let at = world.agent(agent, doing);
    agent_core::ops::plan_restart(world.svc(), at, agent_core::ops::Asked::ByName)
        .expect("plans")
        .elsewhere()
        .expect("not own")
}

/// What switching `agent`, which `world` gets doing `doing`, to `agy` comes to.
pub fn switch_approval(
    world: &mut agent_core::testing::World,
    agent: &str,
    doing: agent_core::testing::Doing,
) -> agent_core::ops::SwitchApproval {
    let to = agent_core::ops::SwitchTo {
        harness: world.add_harness("agy"),
        model: None,
        mode: agent_core::handoff::SwitchMode::Transfer,
    };
    let at = world.agent(agent, doing);
    agent_core::ops::plan_switch(world.svc(), at, agent_core::ops::Asked::ByName, to)
        .expect("plans")
}

/// A box about switching `agent`, which is working, to `agy`.
pub fn switch_ask(
    agent: &str,
    windows: Option<crate::model::Windows>,
) -> Box<crate::model::SwitchAsk> {
    let mut world = agent_core::testing::World::new();
    match switch_approval(&mut world, agent, agent_core::testing::Doing::Working) {
        agent_core::ops::SwitchApproval::Needs(would_switch) => {
            Box::new(crate::model::SwitchAsk::Stops(would_switch, windows))
        }
        other => panic!("nothing to stop: {other:?}"),
    }
}

pub fn restart_fleet(world: &agent_core::testing::World) -> agent_core::ops::Fleet {
    agent_core::ops::plan_restarts(world.svc(), &[]).expect("plans")
}

pub fn on_branch(path: &str, branch: &str) -> Worktree {
    Worktree {
        path: path.into(),
        head: Head::Branch(branch.parse().expect("parses")),
    }
}

pub fn live(agent: &str, cwd: &str) -> SessionInfo {
    SessionInfo {
        name: name(agent),
        status: SessionStatus::Live {
            cwd: Some(cwd.into()),
        },
        identity: Identity::Unidentified,
    }
}

/// `api` has `auth` on `fix-login`, `billing` on `chore/invoices` and
/// `review` on `pr/7`. `web` has `login`, also on a `fix-login` of its own.
pub fn on_branches() -> Model {
    let mut m = model("/elsewhere");
    update(
        &mut m,
        Msg::Snapshot(Ok((branches_with_auth_on("fix-login"), Vec::new()))),
    );
    m
}

/// [`on_branches`]'s fleet, with `auth` on `auth_branch`.
pub fn branches_with_auth_on(auth_branch: &str) -> agent_core::model::Snapshot {
    let observation = Observation {
        sessions: agent_core::testing::standing(vec![
            live("auth", "/w/api/auth"),
            live("billing", "/w/api/billing"),
            live("review", "/w/api/review"),
            live("login", "/w/web/login"),
        ]),
        repos: vec![
            (
                RepoRoot::new("/src/api".into()).expect("absolute"),
                RepoWorktrees {
                    main: wt("/src/api"),
                    linked: vec![
                        on_branch("/w/api/auth", auth_branch),
                        on_branch("/w/api/billing", "chore/invoices"),
                        on_branch("/w/api/review", "pr/7"),
                    ],
                },
            ),
            (
                RepoRoot::new("/src/web".into()).expect("absolute"),
                RepoWorktrees {
                    main: wt("/src/web"),
                    linked: vec![on_branch("/w/web/login", "fix-login")],
                },
            ),
        ],
        ..Observation::default()
    };
    assemble(
        &observation,
        &Layout::new("/w".into()).expect("absolute"),
        &[],
        agent_core::testing::NAME_LIMIT,
    )
    .0
}

/// `api`'s main checkout live on `chore/enums`, beside an agent `auth`.
pub fn main_checkout_on_a_feature_branch() -> Model {
    main_checkout_called(None)
}

/// A [`main_checkout_on_a_feature_branch`] in a conversation called `title`.
pub fn main_checkout_called(title: Option<&str>) -> Model {
    let title = title.map(|title| title.parse().expect("a title"));
    let observation = Observation {
        sessions: agent_core::testing::standing(vec![
            live("api", "/src/api"),
            live("auth", "/w/api/auth"),
        ]),
        repos: vec![(
            RepoRoot::new("/src/api".into()).expect("absolute"),
            RepoWorktrees {
                main: on_branch("/src/api", "chore/enums"),
                linked: vec![on_branch("/w/api/auth", "fix-login")],
            },
        )],
        titles: title
            .map(|title| (name("api"), title))
            .into_iter()
            .collect(),
        ..Observation::default()
    };
    let snapshot = assemble(
        &observation,
        &Layout::new("/w".into()).expect("absolute"),
        &[],
        agent_core::testing::NAME_LIMIT,
    )
    .0;
    let mut m = model("/elsewhere");
    update(&mut m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
    m
}

/// `api`'s agent `auth`, and `stats` with no repo, which was started to do
/// `task`. Both are pinned and asking.
pub fn pinned_with_and_without_a_repo(task: &str) -> Model {
    let layout = Layout::new("/w".into()).expect("absolute");
    let observation = Observation {
        sessions: agent_core::testing::standing(vec![
            live("auth", "/w/api/auth"),
            live("stats", "/w/.no-repo/stats"),
        ]),
        repos: vec![(
            RepoRoot::new("/src/api".into()).expect("absolute"),
            RepoWorktrees {
                main: wt("/src/api"),
                linked: vec![wt("/w/api/auth")],
            },
        )],
        folders: vec![SeenFolder {
            folder: layout.own_folder("stats".parse().expect("parses")),
            about: OneOff {
                typed: Title::of(&task.parse().expect("parses")),
                ..OneOff::default()
            },
        }],
        ..Observation::default()
    };
    let pins = [name("auth"), name("stats")];
    let limit = agent_core::testing::NAME_LIMIT;
    let snapshot = assemble(&observation, &layout, &pins, limit).0;
    let mut m = model("/elsewhere");
    update(&mut m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
    let asking = |name| (name, asking("Bash", 65));
    m.activities = Some(pins.map(asking).into());
    m.revalidate();
    m
}

/// `api` and `web` with their main checkouts live on `main`, both pinned.
pub fn pinned_main_checkouts() -> Model {
    let observation = Observation {
        sessions: agent_core::testing::standing(vec![
            live("api", "/src/api"),
            live("web", "/src/web"),
        ]),
        repos: ["api", "web"]
            .into_iter()
            .map(|repo| {
                let root = format!("/src/{repo}");
                (
                    RepoRoot::new(root.clone().into()).expect("absolute"),
                    RepoWorktrees {
                        main: on_branch(&root, "main"),
                        linked: Vec::new(),
                    },
                )
            })
            .collect(),
        ..Observation::default()
    };
    let snapshot = assemble(
        &observation,
        &Layout::new("/w".into()).expect("absolute"),
        &[name("api"), name("web")],
        agent_core::testing::NAME_LIMIT,
    )
    .0;
    let mut m = model("/elsewhere");
    update(&mut m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
    m
}

/// Merged from a branch that was then deleted.
pub const MERGED: agent_core::pulls::PullRequestState =
    agent_core::pulls::PullRequestState::Merged(agent_core::pulls::HeadSince::Gone);

/// An open pull request on `acme/api`.
pub fn open_pull_request(
    number: u64,
    branch: &str,
    cross_repository: bool,
    title: &str,
) -> agent_core::pulls::BranchPullRequest {
    pull_request(
        number,
        branch,
        cross_repository,
        agent_core::pulls::PullRequestState::Open(agent_core::pulls::Maturity::Ready),
        title,
    )
}

/// A pull request on `acme/api`.
pub fn pull_request(
    number: u64,
    branch: &str,
    cross_repository: bool,
    state: agent_core::pulls::PullRequestState,
    title: &str,
) -> agent_core::pulls::BranchPullRequest {
    agent_core::pulls::BranchPullRequest {
        pr: agent_core::names::PullRequest {
            owner: "acme".into(),
            repo: "api".into(),
            number,
        },
        head: agent_core::pulls::PullRequestHead {
            branch: branch.parse().expect("parses"),
            cross_repository,
        },
        head_sha: agent_core::testing::sha("a1"),
        base: None,
        state,
        checks: None,
        review: None,
        title: title.into(),
        url: link(&format!("https://github.com/acme/api/pull/{number}")),
        stack: None,
    }
}

/// An open pull request on `acme/api` onto `base`, titled by its number.
pub fn stacked_pr(number: u64, branch: &str, base: &str) -> agent_core::pulls::BranchPullRequest {
    let title = format!("PR {number}");
    agent_core::pulls::BranchPullRequest {
        base: Some(base.parse().expect("parses")),
        ..open_pull_request(number, branch, false, &title)
    }
}

/// Gives `root` a local branch for each of `pulls`, then `pulls` as the
/// answer about them.
pub fn list_pulls(
    m: &mut Model,
    root: &RepoRoot,
    pulls: Vec<agent_core::pulls::BranchPullRequest>,
) {
    let heads: Vec<_> = pulls.iter().map(|pr| pr.head.branch.clone()).collect();
    set_refs(
        m,
        root,
        refs(heads.iter().map(agent_core::names::BranchName::as_str)),
    );
    answer_pulls(m, root, heads, pulls);
}

/// The repo root of the selected agent.
pub fn root(m: &Model) -> RepoRoot {
    let (repo, _) = m.selected().expect("an agent");
    repo.key().root().expect("a repo").clone()
}

pub fn check(
    name: &str,
    state: agent_core::pulls::CheckState,
    url: Option<agent_core::names::WebLink>,
    summary: Option<&str>,
) -> agent_core::pulls::PullCheck {
    agent_core::pulls::PullCheck {
        name: name.into(),
        state,
        url,
        summary: summary.map(str::to_owned),
    }
}

/// An unresolved review thread.
pub fn thread(
    path: &str,
    line: usize,
    author: &str,
    body: &str,
    url: Option<agent_core::names::WebLink>,
) -> agent_core::pulls::ReviewThread {
    agent_core::pulls::ReviewThread {
        path: Some(path.into()),
        line: Some(line),
        author: author.into(),
        body: body.into(),
        url,
        resolved: false,
    }
}

/// An agent's checkout as it was read at `at`, with no events and no stack.
pub fn inspection(at: std::time::Instant) -> crate::model::Inspection {
    crate::model::Inspection {
        events: None,
        unreported: crate::model::Unreported::default(),
        at,
        stacking: crate::model::Stacking::default(),
    }
}

/// `commits` as what the page the cursor is on reads.
pub fn read_log(m: &mut Model, commits: Vec<agent_core::revision::Commit>) {
    let (key, _) = m.hovered_document().expect("a page");
    assert!(m.docs.awaits(&key), "the page was never asked for");
    let result = Ok(log(commits));
    update(m, Msg::Document { key, result });
}

/// Draws `m` on a terminal of `width` by `height` and gives what it shows.
pub fn painted(m: &mut Model, (width, height): (u16, u16)) -> String {
    let backend = ratatui::backend::TestBackend::new(width, height);
    let mut terminal = ratatui::Terminal::new(backend).expect("a terminal");
    crate::update::resized(m, ratatui::layout::Rect::new(0, 0, width, height));
    crate::view::paint(&mut terminal, m, &[]).expect("draws");
    terminal.backend().to_string()
}

pub fn link(url: &str) -> agent_core::names::WebLink {
    url.parse().expect("a web link")
}

/// Gives every listed repo its refs, with no branch but the ones checked out.
pub fn read_refs(m: &mut Model) {
    let snapshot = m.snapshot().expect("a snapshot");
    let roots = snapshot.repos().iter().filter_map(|r| r.key().root());
    for root in roots.cloned().collect::<Vec<_>>() {
        set_refs(m, &root, refs([]));
    }
}

/// `refs` as the answer to an ask made since the last snapshot.
pub fn set_refs(
    m: &mut Model,
    root: &agent_core::paths::RepoRoot,
    refs: agent_core::branches::RepoRefs,
) {
    let mut load = crate::model::RefsLoad::asked(m.snapshots);
    load.answered(Ok(refs));
    m.repo_refs.insert(root.clone(), load);
    m.refresh_branches();
}

/// The forge's answer about none of a repo's branches.
pub fn unlisted(kind: agent_core::pulls::Unlisted, why: &str) -> agent_core::pulls::Heard {
    agent_core::pulls::Heard {
        failed: Some(agent_core::pulls::ListError {
            kind,
            error: agent_core::process::CommandError::Parse {
                command: "gh".into(),
                detail: why.into(),
            },
        }),
        ..Default::default()
    }
}

/// `found` as the answer about every branch `root` is being asked about.
pub fn hear_pulls(
    m: &mut Model,
    root: &agent_core::paths::RepoRoot,
    found: Vec<agent_core::pulls::BranchPullRequest>,
) -> Vec<crate::update::Effect> {
    let heard = agent_core::pulls::Heard {
        about: m.pulls.asking(root),
        found,
        failed: None,
    };
    let repo = root.clone();
    update(m, Msg::PullRequests { repo, heard })
}

/// Has `root` asked about `branches` now, with `found` as the answer.
pub fn answer_pulls(
    m: &mut Model,
    root: &agent_core::paths::RepoRoot,
    branches: impl IntoIterator<Item = agent_core::names::BranchName>,
    found: Vec<agent_core::pulls::BranchPullRequest>,
) -> Vec<crate::update::Effect> {
    let ask = crate::switcher::PullAsk {
        repo: root.clone(),
        with: crate::switcher::AskedWith {
            branches: branches.into_iter().collect(),
            refs: m.repo_refs.get(root).and_then(|load| load.refs().cloned()),
        },
    };
    let _ = m.pulls.due([ask], m.clock.mono(), Duration::ZERO);
    hear_pulls(m, root, found)
}

/// `found` as the checks read of `pr` now, as it is listed.
pub fn read_checks(
    m: &mut Model,
    pr: &agent_core::names::PullRequest,
    found: agent_core::pulls::PullChecks,
) {
    let (_, listed) = m.pulls.find(pr).expect("listed");
    let ask = crate::pull_checks::ListedAs::of(listed);
    let at = m.clock.mono();
    let load = crate::pull_checks::ChecksLoad::Read { at, ask, found };
    m.pull_checks.insert(pr.clone(), load);
}

/// `files` as what `range` had when it was read where its branches are now.
pub fn read_range(
    m: &mut Model,
    agent: &SessionName,
    range: agent_core::revision::DiffRange,
    files: Vec<Change>,
) {
    let files = range_files(range.clone(), files);
    read_range_as(m, agent, range, files);
}

pub fn range_files(
    used: agent_core::revision::DiffRange,
    files: Vec<Change>,
) -> agent_core::changes::RangeFiles {
    let read = agent_core::revision::ReadRange::found(used);
    agent_core::changes::RangeFiles { read, files }
}

/// `files` as the answer to an ask for `range`.
pub fn read_range_as(
    m: &mut Model,
    agent: &SessionName,
    range: agent_core::revision::DiffRange,
    files: agent_core::changes::RangeFiles,
) {
    let (repo, _) = m.snapshot().and_then(|s| s.entry(agent)).expect("listed");
    let tips = m.tips(repo.key().root().expect("a repo"), &range);
    let read = crate::track::RangeRead::Read {
        at: m.clock.mono(),
        ask: tips,
        found: files,
    };
    let tracked = m.track(agent);
    tracked.range_changes.insert(range, read);
    tracked.tree = None;
}

/// `commits` as the answer to an ask for those [3] lists.
pub fn read_commits(m: &mut Model, commits: Vec<agent_core::revision::Commit>) {
    let (key, _) = m
        .branch_log_key(m.selected_entry().expect("an agent"))
        .expect("commits to read");
    let result = Ok(log(commits));
    update(m, Msg::Document { key, result });
}

pub fn log(commits: Vec<agent_core::revision::Commit>) -> crate::document::Doc {
    crate::document::Doc::Branch(agent_core::changes::BranchLog {
        base: None,
        commits,
        uncommitted: Vec::new(),
    })
}

/// The row of [3] the keys are on, the first when it lists nothing. None in
/// its document or another panel.
pub fn on_changes_row(m: &Model) -> Option<usize> {
    (m.panel == crate::model::Panel::Changes).then(|| m.changes_row().unwrap_or(0))
}

/// Puts the cursor of [3] Branches on `branch`, which is listed.
pub fn point_at_branch(m: &mut Model, branch: &str) {
    m.refresh_branches();
    let list = m.branch_list(m.selected_entry().expect("an agent"));
    let row = list
        .rows
        .iter()
        .position(|row| row.name().is_some_and(|b| b.as_str() == branch));
    m.set_changes_row(row.expect("listed"));
}

pub fn origin_main() -> agent_core::revision::BranchBase {
    (&agent_core::testing::remote_branch("main", "a1")).into()
}

/// A repo's refs with local `branches`, and `origin/main` as its default.
pub fn refs<'a>(branches: impl IntoIterator<Item = &'a str>) -> agent_core::branches::RepoRefs {
    let main = agent_core::testing::remote_branch("main", "a1");
    let branches = agent_core::branches::Branches {
        local: branches
            .into_iter()
            .map(|name| agent_core::testing::local_branch(name, "a1"))
            .collect(),
        on_origin: vec![main.clone()],
        ..Default::default()
    };
    agent_core::branches::RepoRefs::new(branches, Some(main.name()))
}
