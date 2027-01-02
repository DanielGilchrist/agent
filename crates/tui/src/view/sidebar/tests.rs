use crate::keymap::Ctx;
use crate::model::{Company, Mode};
use crate::moving::Stage;
use agent_core::changes::Lines;
use agent_core::revision::{BranchBase, BranchRange, DiffRange};
use agent_core::testing::{commit, local_branch, sha};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

mod changes;
mod colours;
mod confirm;
mod deleting;
mod diff;
mod document;
mod footer;
mod keys;
mod layout;
mod list;
mod moving;
mod picker;
mod removal;
mod send_box;
mod switcher;
mod titles;

fn flat(facts: &WorktreeFacts) -> Vec<TreeRow> {
    crate::tree::build(
        &facts.changed,
        crate::tree::ChangesView::Flat,
        &std::collections::HashSet::new(),
    )
}

use std::collections::{HashMap, HashSet};

use agent_core::activity::{Activity, AgentId, Common, Reported, State, ToolId};
use agent_core::contents::Work;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Cell;
use ratatui::style::{Color, Modifier};

use super::*;
use crate::fixtures::{fleet, fleet_beside, name, reported, reports};
use crate::model::{Errand, Overlay, Recipient, Tab, Visibility};

const SIZES: [(u16, u16); 3] = [(200, 50), (100, 30), (80, 24)];
const FLEETS: [usize; 5] = [0, 1, 2, 8, 20];

fn n(n: usize) -> NonZeroUsize {
    NonZeroUsize::new(n).expect("succeeds")
}

fn total(title: &ChangesTitle) -> Option<DiffStat> {
    match title {
        ChangesTitle::Files {
            foot: Some(Foot::Total(total)),
            ..
        }
        | ChangesTitle::Drill {
            foot: Some(Foot::Total(total)),
            ..
        } => Some(*total),
        ChangesTitle::Files { .. }
        | ChangesTitle::Drill { .. }
        | ChangesTitle::NoRepo
        | ChangesTitle::Branches
        | ChangesTitle::Commits { .. } => None,
    }
}

fn text(line: &Line<'_>) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

fn texts(lines: &[Line<'_>]) -> Vec<String> {
    lines.iter().map(text).collect()
}

/// What [0] asks to read once the cursor has rested, by moving the
/// clock instead of waiting.
fn due_after_rest(m: &mut Model) -> crate::document::Key {
    m.settle();
    m.docs
        .due(m.clock.mono() + crate::document::REST)
        .expect("due")
}

/// Draws the whole screen, as the app does.
fn render(m: &mut Model, (width, height): (u16, u16)) -> Terminal<TestBackend> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("a backend");
    crate::update::resized(m, Rect::new(0, 0, width, height));
    super::super::paint(&mut terminal, m, &[]).expect("draws");
    terminal
}

/// The sidebar's column on a screen `size` big, as last drawn: the
/// left edge above the status bar.
fn column(m: &Model, (_, height): (u16, u16)) -> Rect {
    Rect::new(0, 0, m.areas.sidebar.width + 2, height - 1)
}

fn laid(m: &mut Model, size: (u16, u16)) -> Laid {
    render(m, size);
    lay_out(m, column(m, size)).expect("succeeds")
}

fn agent_lines(laid: &Laid) -> Vec<String> {
    laid.agent
        .as_ref()
        .map(|agent| texts(&agent.panel.lines))
        .unwrap_or_default()
}

fn panel_2(laid: &Laid) -> &ActivityPanel {
    laid.agent.as_ref().expect("[2] shows")
}

fn panel_3(laid: &Laid) -> &ChangesPanel {
    laid.changes.as_ref().expect("[3] shows")
}

/// Each list row's cursor and how many lines its card takes.
fn heights(m: &Model) -> HashMap<String, usize> {
    let area = m.areas.sidebar;
    let snapshot = m.snapshot().expect("loaded");
    let deck = Deck::new(
        m,
        snapshot,
        usize::from(area.width),
        usize::from(area.height),
    );
    let list = list(&deck, snapshot, &m.rows(), m.cursor());
    let mut heights = HashMap::new();
    for (_, cursor, _) in list.lines {
        *heights.entry(format!("{cursor:?}")).or_default() += 1;
    }
    heights
}

fn said(gist: &Gist<'_>, form: Form, width: usize) -> (String, Shown) {
    let (spans, shown) = gist.line(form, width);
    (spans.iter().map(|s| s.content.as_ref()).collect(), shown)
}

fn branch_name(name: &str) -> agent_core::names::BranchName {
    name.parse().expect("parses")
}

fn facts() -> WorktreeFacts {
    use agent_core::changes::{Change, TrackedState};
    WorktreeFacts {
        changed: vec![
            Change::tracked(
                "a/src/payroll/calc.ts",
                Lines::Counted {
                    added: 98,
                    removed: 52,
                },
                TrackedState::Both {
                    staged: Edit::Modified,
                    unstaged: Edit::Modified,
                },
            ),
            Change::tracked(
                "a/src/payroll/calc.test.ts",
                Lines::Counted {
                    added: 24,
                    removed: 0,
                },
                TrackedState::Staged(Edit::Added),
            ),
            Change::tracked("logo.png", Lines::Binary, TrackedState::Committed),
            Change::untracked("notes.md", agent_core::changes::Added::Unread),
        ],
        ..crate::fixtures::unchanged()
    }
}

const LONG: &str = "pull last week's github stats for all of our repos and tell me who \
                        is still waiting on a review, then draft a message to each of them";

/// Beside `agents` others, `stats` was started to do `task`. It is asking,
/// pinned and marked, and has subagents running.
fn titled(agents: usize, task: &str) -> Model {
    use agent_core::activity::{Launch, Subagent};
    let mut m = crate::fixtures::fleet_doing(agents, &[("stats", Some(task))]);
    let mut busy = crate::fixtures::asking("Bash", 65);
    for n in 0..3 {
        let subagent = Subagent::running("Explore", None, Launch::Foreground, busy.since);
        busy.subagents
            .insert(AgentId::new(format!("a{n}")), subagent);
    }
    m.activities
        .get_or_insert_default()
        .insert(name("stats"), busy);
    m.track(&name("stats")).mark = crate::marks::Mark::Marked;
    m.revalidate();
    m
}

type Surface = (Focused, fn(&Model) -> Overlay);

fn command_row_of_a_delegating_agent() -> Focused {
    Focused::Agent {
        offset: 0,
        row: ActivityRow::Command {
            by: name("obs-layout-4"),
            id: "c1".parse().expect("shows"),
        },
    }
}

use agent_core::ports::SurvivorState;
use agent_core::testing::{Doing, Lurking};

fn restart_of_a_busy_agent(m: &Model) -> Overlay {
    let world = agent_core::testing::World::new();
    let plan = crate::fixtures::restart_approval(&world, "payroll-fix", Doing::Working);
    let windows = m
        .company(&name("payroll-fix"))
        .windows()
        .cloned()
        .or_else(|| Some(crate::model::Windows::unknown()));
    Overlay::Confirm(crate::model::Confirm::Restart(Box::new(
        crate::model::RestartAsk { go: plan, windows },
    )))
}

fn switch_of_a_busy_agent(_: &Model) -> Overlay {
    let windows = Some(crate::model::Windows::unknown());
    let ask = crate::fixtures::switch_ask("payroll-fix", windows);
    Overlay::Confirm(crate::model::Confirm::Switch(ask))
}

fn restart_of_the_fleet(_: &Model) -> Overlay {
    let world = agent_core::testing::World::new();
    for who in ["a-1", "a-2", "a-3", "a-4", "a-5", "a-6", "a-7"] {
        world.agent(who, Doing::Working);
    }
    world.agent("idle-1", Doing::Idle);
    world.ghost("ghost-1", Lurking::Survivor(SurvivorState::Idle));
    Overlay::Confirm(crate::model::Confirm::Restarts(Box::new(
        crate::model::FleetAsk {
            fleet: crate::fixtures::restart_fleet(&world),
            elsewhere: 1,
        },
    )))
}

fn restart_of_the_marked(m: &Model) -> Overlay {
    let world = agent_core::testing::World::new();
    let busy = crate::model::RestartAsk {
        go: crate::fixtures::restart_approval(&world, "payroll-fix", Doing::Working),
        windows: Some(crate::model::Windows::unknown()),
    };
    let idle = crate::model::RestartAsk {
        go: crate::fixtures::restart_approval(&world, "docs-sweep", Doing::Idle),
        windows: m.company(&name("docs-sweep")).windows().cloned(),
    };
    Overlay::Confirm(crate::model::Confirm::MarkedRestarts(Box::new(
        crate::marks::Bulk {
            go: crate::marks::Several::of([busy, idle]).expect("two"),
            skipped: vec![crate::marks::Skipped {
                name: name("helpcentre0"),
                why: Cause::message("this TUI runs in it".into()),
            }],
        },
    )))
}

fn restart_of_an_idle_agent_running(commands: &[(&str, &str)]) -> Overlay {
    let world = agent_core::testing::World::new();
    let at = world.agent("payroll-fix", Doing::Idle);
    world.runs_commands("payroll-fix", commands);
    let plan = agent_core::ops::plan_restart(world.svc(), at, agent_core::ops::Asked::ByName)
        .expect("plans")
        .elsewhere()
        .expect("not own");
    Overlay::Confirm(crate::model::Confirm::Restart(Box::new(
        crate::model::RestartAsk {
            go: plan,
            windows: None,
        },
    )))
}

fn restart_of_an_idle_agent_with_commands(_: &Model) -> Overlay {
    restart_of_an_idle_agent_running(&[
        ("b1", "cargo test"),
        ("b2", "two"),
        ("b3", "three"),
        ("b4", "four"),
    ])
}

fn checkout_of_a_link_to_another_repo(m: &Model) -> Overlay {
    let mut form = crate::model::NewAgent::new(
        crate::model::FormKind::Checkout,
        m.selected()
            .and_then(|(repo, _)| repo.key().root().cloned()),
    );
    form.task = "https://github.com/acme/elsewhere/pull/7".into();
    Overlay::New(Box::new(form))
}

const SENTINEL: crate::palette::Palette = crate::palette::Palette {
    accent: Color::Rgb(1, 1, 1),
    dim: crate::palette::Secondary::Colour(Color::Rgb(2, 2, 2)),
    warning: Color::Rgb(3, 3, 3),
    error: Color::Rgb(4, 4, 4),
    success: Color::Rgb(5, 5, 5),
};

fn find_pulls(m: &mut Model, found: Vec<agent_core::pulls::BranchPullRequest>) {
    crate::fixtures::tick(m);
    let repo = agent_core::paths::RepoRoot::new("/src/api".into()).expect("absolute");
    crate::fixtures::hear_pulls(m, &repo, found);
}

fn sample_pull_checks() -> agent_core::pulls::PullChecks {
    use crate::fixtures::{check, thread};
    use agent_core::pulls::{CheckState, Checks, Partial, PullChecks};
    PullChecks {
        checks: Checks::Listed {
            left_out: 0,
            read: vec![
                check(
                    "unit-tests",
                    CheckState::Failing,
                    Some(crate::fixtures::link("https://ci.example/1")),
                    Some("2 failed"),
                ),
                check("lint", CheckState::Pending, None, None),
                check("build", CheckState::Passing, None, None),
            ],
        },
        threads: Partial::whole(vec![thread(
            "src/lib.rs",
            12,
            "alice",
            "Fix edge case",
            Some(crate::fixtures::link(
                "https://github.com/acme/api/pull/43#discussion_r1",
            )),
        )]),
    }
}

fn marked<T>(first: T) -> crate::marks::Bulk<T> {
    crate::marks::Bulk {
        go: crate::marks::Several::of([first]).expect("one"),
        skipped: Vec::new(),
    }
}

/// The screen as rows of text.
fn screen(terminal: &Terminal<TestBackend>) -> Vec<String> {
    let buffer = terminal.backend().buffer();
    let width = usize::from(buffer.area.width);
    buffer
        .content()
        .chunks(width)
        .map(|row| row.iter().map(Cell::symbol).collect::<String>())
        .collect()
}

/// The agent with no repo `stats` with `files` in its folder, and what git
/// says of the `repos` there.
fn stats_world(files: &[&str], repos: &[(&str, Work)]) -> agent_core::testing::World {
    let world = agent_core::testing::World::new();
    let folder = world.own_folder("stats");
    for file in files {
        let file = folder.path().join(file);
        std::fs::create_dir_all(file.parent().expect("a parent")).expect("creates");
        std::fs::write(file, "four").expect("writes");
    }
    for (repo, work) in repos {
        world.nested(folder.path().join(repo), Some(*work));
    }
    world
}

fn work(uncommitted_files: usize, unpushed_commits: usize) -> Work {
    Work {
        uncommitted_files,
        unpushed_commits,
        stashes: 0,
    }
}

fn move_plan(
    world: &agent_core::testing::World,
    agent: &str,
    to: &str,
) -> agent_core::ops::MovePlan {
    use agent_core::sessions::SessionStatus;
    crate::fixtures::planned_move(world, agent, to, |cwd| SessionStatus::Live { cwd })
}

fn move_box(m: &Model, agent: &str, typed: &str, stage: Stage) -> Overlay {
    let mut open = crate::moving::MoveBox::new(m, crate::fixtures::before(agent));
    open.text = typed.into();
    open.stage = stage;
    open.choose_first(m);
    Overlay::Move(Box::new(open))
}

fn move_field(m: &Model, agent: &str, typed: &str) -> Overlay {
    move_box(m, agent, typed, Stage::Typing { refused: None })
}

fn move_that_cannot_be(m: &Model) -> Overlay {
    move_field(m, "docs-sweep-6", "~bob/x")
}

fn move_with_repos_to_choose_from(m: &Model) -> Overlay {
    move_field(m, "docs-sweep-6", "a")
}

fn continuing_form(m: &Model) -> Overlay {
    let repo = crate::model::repo_matches(m.snapshot(), m.catalogue.searched(), "").swap_remove(0);
    let mut from = crate::fixtures::before("stats");
    from.title = agent_core::names::Title::of(&"pull the stats".parse().expect("a prompt"));
    let now = m.clock.mono();
    let form = crate::model::NewAgent::continuing(from, repo, now, m.name_limit);
    Overlay::New(Box::new(form))
}

fn move_with_folders_to_choose_from(m: &Model) -> Overlay {
    let field = move_field(m, "docs-sweep-6", "/a/r");
    let found = ["reports", "repos"].map(String::from).to_vec();
    with_folders(m, field, "/a/r", Some(Ok(found)))
}

fn move_being_checked(m: &Model) -> Overlay {
    let (to, ticket) = ("/src/ideas".into(), fleet(1).ticket());
    move_box(m, "docs-sweep-6", "ideas", Stage::Checking { to, ticket })
}

fn move_that_makes_a_repo(m: &Model) -> Overlay {
    let plan = move_plan(&stats_world(&[], &[]), "stats", "ideas");
    move_box(m, "docs-sweep-6", "ideas", Stage::Planned(plan))
}

/// `overlay` with `path` in its field and Tab pressed on it.
fn with_folders(
    m: &Model,
    mut overlay: Overlay,
    path: &str,
    found: Option<Result<Vec<String>, crate::folders::NoFolders>>,
) -> Overlay {
    let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
    match &mut overlay {
        Overlay::Move(open) => {
            open.replace(path);
            let next = open.completable(m);
            open.folders.press(&tab, path, next);
            if let Some(found) = found {
                open.folders.read(path.into(), found);
            }
        }
        Overlay::New(form) => {
            form.focus = crate::model::Field::Repo;
            form.repo.paste(path);
            form.repo.press(&tab, &m.start_dir, m.home.as_deref());
            if let Some(found) = found {
                form.repo.read(path.into(), found);
            }
        }
        _ => panic!("no field takes a path"),
    }
    overlay
}

fn removal_box(world: &agent_core::testing::World) -> Overlay {
    let plan = crate::fixtures::planned_removal(world, "stats");
    Overlay::Confirm(crate::model::Confirm::Remove(plan.into()))
}

fn assert_says(screen: &str, all: &[&str], context: &str) {
    for said in all {
        assert!(screen.contains(said), "{said:?} at {context}:\n{screen}");
    }
}

fn log_of(entries: usize, finished: bool) -> agent_core::transcript::Log {
    use crate::log::fixtures::{bash, said};
    use agent_core::transcript::{CallState, LogEntry, Summary, Target};
    let mut log = Vec::new();
    for i in 0..entries {
        log.push(LogEntry::Called(Box::new(crate::log::fixtures::call(
            "Edit",
            Target::Path {
                path: format!("src/file{i}.rs"),
                range: None,
            },
            CallState::Done {
                summary: Summary::Diff {
                    added: i,
                    removed: 0,
                },
                took: None,
            },
        ))));
        if i % 4 == 3 {
            log.push(said(&format!("Checked file {i}.")));
        }
    }
    log.push(bash("cargo test", CallState::Running));
    agent_core::transcript::Log {
        prompt: Some("Find every call site of roundCurrency.".into()),
        outcome: if finished {
            agent_core::transcript::Outcome::Finished {
                report: Some("All done, three call sites.".to_string()),
            }
        } else {
            agent_core::transcript::Outcome::Running
        },
        log,
        ..crate::log::fixtures::detail(Vec::new())
    }
}

fn click(m: &mut Model, x: u16, y: u16, kind: crossterm::event::MouseEventKind) {
    crate::update::update(
        m,
        crate::worker::Msg::Mouse(crossterm::event::MouseEvent {
            kind,
            column: x,
            row: y,
            modifiers: crossterm::event::KeyModifiers::NONE,
        }),
    );
}

fn left() -> crossterm::event::MouseEventKind {
    crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left)
}

fn footer_of(m: &mut Model, size: (u16, u16)) -> String {
    screen(&render(m, size)).pop().expect("a footer")
}

fn hint_words(footer: &str) -> Vec<String> {
    footer
        .split("  ")
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty())
        .collect()
}

fn talking(m: &mut Model, quote: Option<crate::log::Quote>, text: &str) {
    let to = name("obs-layout-4");
    m.track(&to).compose = Some(crate::track::Compose::Editing(
        crate::track::Content::Written {
            quote,
            text: text.into(),
        },
    ));
    m.overlay = Overlay::Talk(Recipient::Agent(to));
}

const NOT_INSTALLED: &str = "Claude isn't installed: `claude` isn't on PATH";

fn not_started(text: &str) -> Errand {
    Errand::Editing {
        text: text.into(),
        failed: Some(Cause::message(NOT_INSTALLED.into())),
        harness: None,
    }
}

fn repos(n: usize) -> impl Iterator<Item = agent_core::paths::RepoRoot> {
    let path = |n| format!("/found/zoo{n}").into();
    (0..n).map(move |n| agent_core::paths::RepoRoot::new(path(n)).expect("absolute"))
}

fn tree_fleet() -> Model {
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    m.changes_view = crate::tree::ChangesView::Tree;
    let Some(crate::track::FactsRead::Read(read)) = m.track(&name("obs-layout-4")).facts.as_mut()
    else {
        panic!("facts")
    };
    let facts = &mut read.inspected.facts;
    facts.changed = [
        ("crates/tui/src/lib.rs", 2, 1),
        ("crates/tui/src/model.rs", 10, 2),
        ("crates/tui/src/view/sidebar.rs", 4, 0),
        ("docs/design.md", 1, 1),
    ]
    .into_iter()
    .map(|(p, added, removed)| {
        agent_core::changes::Change::tracked(
            p,
            Lines::Counted { added, removed },
            agent_core::changes::TrackedState::Committed,
        )
    })
    .collect();
    facts.pending = facts.changed.clone();
    m
}

fn shown_as(key: &KeyEvent) -> String {
    let name = match key.code {
        KeyCode::Char(' ') => "Space".into(),
        KeyCode::Char(c) => c.to_string(),
        KeyCode::Enter => "⏎".into(),
        KeyCode::Esc => "Esc".into(),
        KeyCode::Backspace => "Backspace".into(),
        KeyCode::Tab => "Tab".into(),
        KeyCode::BackTab => "⇧Tab".into(),
        KeyCode::PageDown => "PgDn".into(),
        KeyCode::PageUp => "PgUp".into(),
        KeyCode::Home => "Home".into(),
        KeyCode::End => "End".into(),
        KeyCode::Up => "↑".into(),
        KeyCode::Down => "↓".into(),
        KeyCode::Left => "←".into(),
        KeyCode::Right => "→".into(),
        other => unreachable!("not probed: {other:?}"),
    };
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        format!("⌃{}", name.to_uppercase())
    } else {
        name
    }
}

fn probed_keys() -> Vec<KeyEvent> {
    let plain = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let named = [
        KeyCode::Enter,
        KeyCode::Esc,
        KeyCode::Backspace,
        KeyCode::Tab,
        KeyCode::BackTab,
        KeyCode::PageDown,
        KeyCode::PageUp,
        KeyCode::Home,
        KeyCode::End,
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::Left,
        KeyCode::Right,
    ];
    let controls = ['d', 'u'].map(|c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
    (' '..='~')
        .map(KeyCode::Char)
        .chain(named)
        .map(plain)
        .chain(controls)
        .collect()
}

fn reading_a_log() -> Model {
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    m.panel = Focused::activity();
    m.point_at_subagent("s1");
    m.set_log(
        (name("obs-layout-4"), AgentId::new("s1")),
        Ok(Some(log_of(2, false))),
    );
    render(&mut m, (140, 40));
    m.focus_document();
    m.settle();
    m
}

fn press(m: &mut Model, code: crossterm::event::KeyCode) -> Vec<crate::update::Effect> {
    crate::update::update(
        m,
        crate::worker::Msg::Key(crossterm::event::KeyEvent::new(
            code,
            crossterm::event::KeyModifiers::NONE,
        )),
    )
}

/// [3] on a file whose diff is `lines`, loaded and drawn, with [0] not
/// focused.
fn with_a_loaded_diff(lines: &[String]) -> Model {
    use crate::document::Doc;
    use agent_core::changes::FileDiff;
    let mut m = tree_fleet();
    m.enter_changes_at(2);
    let key = due_after_rest(&mut m);
    m.docs.loaded(
        &key,
        Ok(Doc::Diff(FileDiff::Text {
            lines: lines.to_vec(),
            more: 0,
        })),
        m.clock.mono(),
    );
    m.settle();
    render(&mut m, (140, 40));
    m
}

fn on_a_loaded_diff() -> Model {
    let lines = [
        "@@ -10,3 +20,4 @@",
        " ctx",
        "-gone",
        "+one",
        "+two",
        "@@ -40 +50 @@",
        "+far",
    ];
    let mut m = with_a_loaded_diff(&lines.map(String::from));
    m.focus_document();
    m
}

mod commands;

mod detail;
