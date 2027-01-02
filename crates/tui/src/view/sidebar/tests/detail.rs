use std::time::Duration;

use agent_core::activity::{About, Common, Reported, State, Tool, ToolId};
use agent_core::branches::Unpushed;
use agent_core::pulls::ChecksRollup;
use agent_core::transcript::{
    ActivityDetail, Asked, CallState, Choice, LogEntry, Outcome, Progress, Question, Summary,
    Target,
};

use super::*;
use crate::harnesses::{Icon, Registered};
use crate::log::fixtures::{activity_at, before, call_at, done, said_at, story};

fn at(m: &mut Model, agent: &str, size: (u16, u16)) -> SessionName {
    let who = name(agent);
    m.set_cursor(Cursor::Entry(who.clone()));
    m.panel = Focused::activity();
    let _ = size;
    who
}

/// The agent's [0] as rows, after the sidebar, with its bottom border.
pub(super) fn page(m: &mut Model, size: (u16, u16)) -> Vec<String> {
    let terminal = render(m, size);
    let area = m.areas.terminal;
    screen(&terminal)
        .into_iter()
        .skip(usize::from(area.y))
        .take(usize::from(area.height) + 1)
        .map(|row| {
            row.chars()
                .skip(usize::from(area.x))
                .take(usize::from(area.width))
                .collect()
        })
        .collect()
}

pub(super) fn working(m: &mut Model, agent: &str) -> SessionName {
    let who = at(m, agent, (140, 40));
    let activity = m
        .activities
        .as_mut()
        .and_then(|a| a.get_mut(&who))
        .expect("reports");
    activity.state = State::Working {
        tools: vec![Tool {
            id: ToolId::new("b2"),
            name: "Bash".into(),
            target: Some("nvim --headless".into()),
            since: m.clock.wall() - Duration::from_secs(12),
        }],
    };
    activity.since = m.clock.wall() - Duration::from_secs(372);
    let detail = activity_at(
        m.clock.wall(),
        story(m.clock.wall()),
        Some(call_at(
            m.clock.wall(),
            "b2",
            "Bash",
            Target::Command("nvim --headless -c 'lua require(\"helpcentre.status\")' -c q".into()),
            CallState::Running,
            12,
        )),
    );
    m.set_activity(&who, Ok(Some(detail)));
    who
}

#[test]
fn a_path_under_home_reads_from_the_models_home_not_the_environment() {
    let mut m = fleet(10);
    let who = working(&mut m, "payroll-fix-3");
    let now = m.clock.wall();
    let read = call_at(
        now,
        "r9",
        "Read",
        crate::log::fixtures::path("/home/dev/notes/todo.md"),
        done(Summary::Lines(3)),
        20,
    );
    m.set_activity(&who, Ok(Some(activity_at(now, vec![read], None))));
    m.home = Some("/home/dev".into());
    let text = page(&mut m, (140, 40)).join("\n");
    assert!(text.contains("~/notes/todo.md"), "{text}");
    m.home = None;
    let text = page(&mut m, (140, 40)).join("\n");
    assert!(text.contains("/home/dev/notes/todo.md"), "{text}");
}

#[test]
fn a_working_activity_shows_progress_older_phases_folded_and_the_current_one_whole() {
    let mut m = fleet(10);
    working(&mut m, "payroll-fix-3");
    for size in [(140, 40), (70, 26)] {
        let rows = page(&mut m, size);
        let text = rows.join("\n");
        assert!(text.contains("working 6m12s"), "{size:?}\n{text}");
        assert!(text.contains("calls"), "{size:?}\n{text}");
        assert!(text.contains("1 err"), "{size:?}\n{text}");
        assert!(
            size.0 < 100 || text.contains("› Are you able to run manual QA"),
            "the prompt is on top until a narrow log follows its tail off it\n{text}"
        );
        for folded in ["I'll read how th", "The provider need"] {
            let row = rows
                .iter()
                .find(|r| r.contains(folded))
                .unwrap_or_else(|| panic!("{folded}\n{text}"));
            assert!(row.contains('▸') && row.contains("call"), "{row}");
        }
        assert!(
            !text.contains("while I write the module."),
            "an older phase is a heading, not its whole text\n{text}"
        );
        assert!(
            text.contains("guarding it and running it again."),
            "the current phase in full\n{text}"
        );
        assert!(text.contains("E5113"), "the failure's first line\n{text}");
        assert!(text.contains("running"), "the live call\n{text}");
        assert!(text.contains("following"), "{text}");
    }
}

#[test]
fn a_phase_with_two_subagents_says_so_and_a_diff_phase_its_counts() {
    let mut m = fleet(10);
    working(&mut m, "payroll-fix-3");
    let text = page(&mut m, (140, 40)).join("\n");
    assert!(text.contains("+4 −2"), "{text}");
    assert!(text.contains("↳2"), "{text}");
}

#[test]
fn opening_a_folded_phase_shows_what_it_said_and_did() {
    let mut m = fleet(10);
    let who = working(&mut m, "payroll-fix-3");
    m.focus_document();
    render(&mut m, (140, 40));
    let second = {
        let detail = m.activity_detail(&who).expect("read");
        crate::log::activity_entries(&detail.log, None, &[]).activity[1].1
    };
    m.track(&who)
        .activity_view
        .watch
        .nav
        .open
        .insert(crate::log::EntryKey::Log(second));
    let text = page(&mut m, (140, 40)).join("\n");
    assert!(text.contains("wiring it into lsp.lua."), "{text}");
    assert!(text.contains("lsp.lua") && text.contains("Edit"), "{text}");
}

fn asking(m: &mut Model, agent: &str, questions: Vec<Question>, running: LogEntry) -> SessionName {
    let who = at(m, agent, (140, 40));
    let call = match &running {
        LogEntry::Called(call) => call.id.clone(),
        other => panic!("{other:?}"),
    };
    let asked = Common::Asked {
        question: "Meta-session: drop the grid?".into(),
        about: About::Tool(call.clone()),
    };
    reports(m, &who, Reported::main(asked), 120);
    let log = vec![
        said_at(
            m.clock.wall(),
            "Listing what still references the meta-session.",
            100,
        ),
        call_at(
            m.clock.wall(),
            "g",
            "Grep",
            Target::Search {
                pattern: "meta_session".into(),
                path: None,
            },
            done(Summary::Matches(14)),
            95,
        ),
        said_at(
            m.clock.wall(),
            "Three callers still use it. Before deleting them I want to confirm you don't still use the grid anywhere.",
            90,
        ),
    ];
    let mut detail = activity_at(m.clock.wall(), log, Some(running));
    if !questions.is_empty() {
        detail.progress = Progress::Running {
            asked: Some(Asked { call, questions }),
        };
    }
    m.set_activity(&who, Ok(Some(detail)));
    who
}

fn grid() -> Vec<Question> {
    vec![Question {
        header: "Meta-session".into(),
        text: "The TUI replaces the agents meta-session/grid. Should the binary drop everything built around it (agent restore, agent reset, hide's meta-pane handling)?".into(),
        options: vec![
            Choice {
                label: "Drop it (Recommended)".into(),
                description: "No grid anymore. `hide` becomes a TUI-side filter stored in a state file.".into(),
            },
            Choice {
                label: "Keep for now".into(),
                description: "Port restore/reset/hide meta behaviour too, so the old grid keeps working.".into(),
            },
        ],
        multi: false,
    }]
}

#[test]
fn an_asking_activity_pins_the_whole_question_with_its_options_and_replaces_the_banner() {
    let mut m = fleet(10);
    let ask = call_at(
        m.clock.wall(),
        "q",
        "AskUserQuestion",
        Target::None,
        CallState::Running,
        120,
    );
    asking(&mut m, "payroll-fix-3", grid(), ask);
    for size in [(140, 40), (70, 26)] {
        let rows = page(&mut m, size);
        let text = rows.join("\n");
        assert!(rows[0].contains("asking 2m · Me"), "{size:?}\n{text}");
        assert!(
            text.contains("The TUI replaces the agents"),
            "{size:?}\n{text}"
        );
        assert!(text.contains("Drop it (Recommended)"), "{size:?}\n{text}");
        assert!(text.contains("Keep for now"), "{size:?}\n{text}");
        assert!(text.contains("Other"), "{size:?}\n{text}");
        assert_eq!(
            rows.iter().filter(|r| r.contains("◆")).count(),
            2,
            "the status row and the call that waits, with no banner above them\n{text}"
        );
        let waiting = rows
            .iter()
            .find(|r| r.contains("waiting"))
            .unwrap_or_else(|| panic!("{text}"));
        assert!(waiting.contains("AskUserQuestion"), "{waiting}");
    }
}

#[test]
fn at_any_width_from_one_to_thirty_an_activity_draws_without_overflowing_its_pane() {
    let mut working_agent = fleet(10);
    working(&mut working_agent, "payroll-fix-3");
    let mut asking_agent = fleet(10);
    let ask = call_at(
        asking_agent.clock.wall(),
        "q",
        "AskUserQuestion",
        Target::None,
        CallState::Running,
        120,
    );
    let who = asking(&mut asking_agent, "payroll-fix-3", grid(), ask);
    let another = Common::Asked {
        question: "And another?".into(),
        about: About::Unknown,
    };
    reports(&mut asking_agent, &who, Reported::main(another), 60);
    let mut done_agent = fleet(10);
    touching(
        &mut done_agent,
        "auth-refresh-2",
        Progress::Finished {
            took: Some(Duration::from_secs(520)),
        },
    );
    for (which, m) in [
        ("working", &mut working_agent),
        ("asking", &mut asking_agent),
        ("done with touched files", &mut done_agent),
    ] {
        for width in 1..=30u16 {
            let rows = page(m, (width, 24));
            for row in &rows {
                assert!(
                    row.chars().count() <= usize::from(width),
                    "{which} at {width}: {row:?}"
                );
            }
        }
    }
}

#[test]
fn a_permission_prompt_pins_what_was_said_and_the_whole_call() {
    let mut m = fleet(10);
    let command = "cargo build --release --workspace --all-features && cp target/release/agent ~/.local/bin/agent && echo installed";
    let run = call_at(
        m.clock.wall(),
        "p",
        "Bash",
        Target::Command(command.into()),
        CallState::Running,
        120,
    );
    asking(&mut m, "payroll-fix-3", Vec::new(), run);
    let rows = page(&mut m, (70, 26));
    let text = rows.join("\n");
    assert!(text.contains("asking 2m"), "{text}");
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        flat.contains("Before deleting them I want to confirm"),
        "what it said before\n{text}"
    );
    assert!(
        flat.contains("cargo build --release --workspace --all-features && cp target/release/agent ~/.local/bin/agent && echo installed"),
        "the whole command, wrapped\n{text}"
    );
}

/// A running Bash call and the main agent's permission ask for it,
/// beside another call that runs without asking.
fn parallel(m: &mut Model) -> SessionName {
    let wall = m.clock.wall();
    let run = |id: &str, command: &str| {
        call_at(
            wall,
            id,
            "Bash",
            Target::Command(command.into()),
            CallState::Running,
            30,
        )
    };
    let who = asking(m, "payroll-fix-3", Vec::new(), run("p1", "rm -rf target"));
    let detail = m.track(&who).activity_view.watch.log.take();
    let Some(Ok(Some(mut detail))) = detail else {
        panic!("an activity");
    };
    detail.log.log.insert(0, run("p0", "sleep 600"));
    m.set_activity(&who, Ok(Some(detail)));
    who
}

#[test]
fn with_calls_in_parallel_the_ask_belongs_to_the_one_it_names_by_id() {
    let mut m = fleet(10);
    parallel(&mut m);
    let rows = page(&mut m, (140, 40));
    let text = rows.join("\n");
    assert!(text.contains("rm -rf target"), "pinned\n{text}");
    let waiting: Vec<_> = rows.iter().filter(|r| r.contains("waiting")).collect();
    assert_eq!(waiting.len(), 1, "{text}");
    assert!(waiting[0].contains("rm -rf target"), "{text}");
    let other = rows
        .iter()
        .find(|r| r.contains("sleep 600"))
        .expect("shown");
    assert!(!other.contains('◆'), "{other}");
}

#[test]
fn a_subagents_question_is_drawn_as_theirs_and_leaves_the_agents_calls_alone() {
    let mut m = fleet(10);
    let who = parallel(&mut m);
    let wall = m.clock.wall();
    let activity = m
        .activities
        .as_mut()
        .and_then(|a| a.get_mut(&who))
        .expect("reports");
    activity.subagents.insert(
        AgentId::new("s9"),
        agent_core::activity::Subagent::running(
            "general-purpose",
            Some("QA pass".into()),
            agent_core::activity::Launch::Foreground,
            wall,
        ),
    );
    let over = Common::ToolFinished {
        id: ToolId::new("p1"),
    };
    reports(&mut m, &who, Reported::main(over), 60);
    let asked = Common::Asked {
        question: "Delete the cache directory?".into(),
        about: About::Unknown,
    };
    let asked = Reported::subagent(AgentId::new("s9"), asked);
    reports(&mut m, &who, asked, 60);
    let rows = page(&mut m, (140, 40));
    let text = rows.join("\n");
    assert!(
        rows[0].contains("asking 1m") && rows[0].contains("QA pass"),
        "{text}"
    );
    assert!(text.contains("↳ QA pass asks"), "{text}");
    assert!(text.contains("Delete the cache directory?"), "{text}");
    assert_eq!(
        rows.iter().filter(|r| r.contains('◆')).count(),
        1,
        "only the status row, no call is waiting\n{text}"
    );
}

#[test]
fn a_question_tied_to_several_calls_shows_what_was_asked_and_marks_none_of_them() {
    let mut m = fleet(10);
    let who = parallel(&mut m);
    for id in ["p0", "p1"] {
        let started = Common::ToolStarted {
            id: ToolId::new(id),
            tool: "Bash".into(),
            target: None,
        };
        reports(&mut m, &who, Reported::main(started), 125);
    }
    let asked = Common::Asked {
        question: "Meta-session: drop the grid?".into(),
        about: About::Call {
            tool: "Bash".into(),
            target: None,
        },
    };
    reports(&mut m, &who, Reported::main(asked), 120);
    let rows = page(&mut m, (140, 40));
    let text = rows.join("\n");
    assert!(text.contains("Meta-session: drop the grid?"), "{text}");
    assert!(!text.contains(" more"), "{text}");
    assert_eq!(
        rows.iter().filter(|r| r.contains('◆')).count(),
        1,
        "only the status row\n{text}"
    );
}

#[test]
fn a_question_call_the_transcript_hasnt_parsed_yet_shows_the_asked_text_not_its_input() {
    let mut m = fleet(10);
    let ask = call_at(
        m.clock.wall(),
        "q",
        "AskUserQuestion",
        Target::None,
        CallState::Running,
        20,
    );
    let who = asking(&mut m, "payroll-fix-3", Vec::new(), ask);
    let Some(Ok(Some(detail))) = m.track(&who).activity_view.watch.log.as_mut() else {
        panic!("an activity");
    };
    let LogEntry::Called(call) = detail.log.log.last_mut().expect("a call") else {
        panic!("a call");
    };
    call.input = r#"{"questions":[{"question":"raw"}]}"#.into();
    let text = page(&mut m, (140, 40)).join("\n");
    assert!(!text.contains("{\"questions\""), "{text}");
    assert!(text.contains("Meta-session: drop the grid?"), "{text}");
}

#[test]
fn the_elapsed_time_of_a_working_activity_is_the_agents_not_the_old_prompts() {
    let mut m = fleet(10);
    let who = working(&mut m, "payroll-fix-3");
    let activity = m
        .activities
        .as_mut()
        .and_then(|a| a.get_mut(&who))
        .expect("reports");
    activity.since = m.clock.wall() - Duration::from_secs(25);
    let rows = page(&mut m, (140, 40));
    assert!(
        rows[0].contains("working 25s"),
        "after a hand-back the prompt is 7m old\n{}",
        rows[0]
    );
}

#[test]
fn transcript_text_is_cleaned_and_markdown_emphasis_dropped_from_the_closing_message() {
    let mut m = fleet(10);
    let who = at(&mut m, "auth-refresh-2", (140, 40));
    let wall = m.clock.wall();
    let mut detail = activity_at(
        wall,
        vec![said_at(wall, "reading \u{1b}[31mred\u{1b}[0m text", 30)],
        None,
    );
    detail.log.prompt = Some("do it \u{7}now".into());
    m.set_activity(&who, Ok(Some(detail)));
    let text = page(&mut m, (140, 40)).join("\n");
    assert!(
        !text.contains('\u{1b}') && !text.contains('\u{7}'),
        "{text:?}"
    );
    assert!(
        text.contains("a 401 interceptor"),
        "emphasis is stripped\n{text}"
    );
    assert!(!text.contains("**"), "{text}");
}

#[test]
fn a_finished_activity_leads_with_its_closing_message_and_folds_all_its_phases() {
    let mut m = fleet(10);
    let who = at(&mut m, "auth-refresh-2", (140, 40));
    let detail = ActivityDetail {
        progress: Progress::Finished {
            took: Some(Duration::from_secs(520)),
        },
        ..activity_at(m.clock.wall(), story(m.clock.wall()), None)
    };
    m.set_activity(&who, Ok(Some(detail)));
    for size in [(140, 40), (70, 26)] {
        let rows = page(&mut m, size);
        let text = rows.join("\n");
        assert!(rows[0].contains("✓ finished"), "{size:?}\n{text}");
        assert!(rows[0].contains("8m40s"), "{size:?}\n{text}");
        assert!(
            text.contains("14 tests pass."),
            "the message in full\n{text}"
        );
        let message = rows
            .iter()
            .position(|r| r.contains("14 tests pass."))
            .expect("shown");
        let activity = rows
            .iter()
            .position(|r| r.contains("Calls ·"))
            .unwrap_or_else(|| panic!("{text}"));
        assert!(message < activity, "{text}");
        assert!(
            !text.contains("guarding it and running it again."),
            "every phase is a row\n{text}"
        );
        assert!(text.contains("▸ The headless"), "{size:?}\n{text}");
        assert!(!text.contains("following"), "{text}");
    }
}

fn touching(m: &mut Model, agent: &str, state: Progress) -> SessionName {
    use agent_core::changes::{Change, Lines, TrackedState};
    let who = at(m, agent, (140, 40));
    let detail = ActivityDetail {
        progress: state,
        ..activity_at(m.clock.wall(), story(m.clock.wall()), None)
    };
    m.set_activity(&who, Ok(Some(detail)));
    let pending = vec![
        Change::untracked(
            "nvim/lua/helpcentre/status.lua",
            agent_core::changes::Added::Unread,
        ),
        Change::tracked(
            "nvim/plugin/lsp.lua",
            Lines::Counted {
                added: 1,
                removed: 1,
            },
            TrackedState::Unstaged(Edit::Modified),
        ),
    ];
    m.set_test_facts(&who, Ok(crate::fixtures::facts(pending, Vec::new())));
    who
}

#[test]
fn a_finished_activity_lists_the_files_it_touched_with_changes_markers_and_counts_before_its_activity()
 {
    let mut m = fleet(10);
    touching(
        &mut m,
        "auth-refresh-2",
        Progress::Finished {
            took: Some(Duration::from_secs(520)),
        },
    );
    for size in [(180, 40), (70, 26)] {
        let rows = page(&mut m, size);
        let text = rows.join("\n");
        let at = |needle: &str| {
            rows.iter()
                .position(|r| r.contains(needle))
                .unwrap_or_else(|| panic!("{needle}\n{text}"))
        };
        let (message, heading, activity) =
            (at("14 tests pass."), at("Touched files"), at("Calls ·"));
        assert!(message < heading && heading < activity, "{size:?}\n{text}");
        let lsp = at("lsp.lua");
        let status = at("/status.lua");
        assert!(heading < status && status < lsp && lsp < activity, "{text}");
        assert!(
            rows[lsp].contains(" M nvim/plugin/lsp.lua"),
            "{}",
            rows[lsp]
        );
        assert!(rows[lsp].contains("+1 −1"), "{}", rows[lsp]);
        assert!(rows[status].contains("?? "), "{}", rows[status]);
        assert!(
            size.0 < 100 || rows[status].contains("nvim/lua/helpcentre/status.lua"),
            "{}",
            rows[status]
        );
        assert!(rows[status].trim_end().ends_with("new"), "{}", rows[status]);
        assert!(size.0 < 100 || rows[0].contains("2 files"), "{text}");
    }
}

#[test]
fn a_working_activity_only_counts_its_touched_files_on_the_status_row() {
    let mut m = fleet(10);
    touching(&mut m, "payroll-fix-3", Progress::Running { asked: None });
    let activity = m
        .activities
        .as_mut()
        .and_then(|a| a.get_mut(&name("payroll-fix-3")))
        .expect("reports");
    activity.state = State::Working { tools: Vec::new() };
    let text = page(&mut m, (180, 40)).join("\n");
    assert!(!text.contains("Touched files"), "{text}");
    assert!(text.contains("2 files"), "{text}");
}

#[test]
fn a_touched_file_git_no_longer_differs_in_says_so_and_a_cursor_on_one_is_marked() {
    let mut m = fleet(10);
    let who = touching(&mut m, "auth-refresh-2", Progress::Finished { took: None });
    m.set_test_facts(&who, Ok(crate::fixtures::facts(Vec::new(), Vec::new())));
    m.focus_document();
    render(&mut m, (140, 40));
    m.track(&who).activity_view.watch.nav.cursor = Some(crate::log::EntryKey::Touched(
        "nvim/lua/helpcentre/status.lua".into(),
    ));
    let rows = page(&mut m, (140, 40));
    let row = rows
        .iter()
        .find(|r| r.contains("nvim/lua/helpcentre/status.lua"))
        .expect("listed");
    assert!(row.contains("no difference"), "{row}");
    assert!(row.starts_with('▌'), "the cursor's gutter\n{row}");
}

#[test]
fn at_180_columns_text_wraps_at_the_panes_width_and_counts_sit_at_its_right_edge() {
    let mut m = fleet(10);
    let who = at(&mut m, "auth-refresh-2", (180, 40));
    let long = "word ".repeat(40).trim_end().to_string();
    m.activities
        .as_mut()
        .and_then(|a| a.get_mut(&who))
        .expect("reports")
        .state = State::Done {
        summary: Some(long.clone()),
    };
    m.set_activity(
        &who,
        Ok(Some(ActivityDetail {
            progress: Progress::Finished { took: None },
            ..activity_at(m.clock.wall(), story(m.clock.wall()), None)
        })),
    );
    let rows = page(&mut m, (180, 40));
    let width = rows[0].chars().count();
    assert!(width > 110, "the pane is wide: {width}");
    let message = rows
        .iter()
        .find(|r| r.contains("word word"))
        .expect("the message");
    let first = message.trim().chars().count();
    assert!(
        (width - 8..width).contains(&first),
        "filled to the pane's width ({width}), not wrapped at 100: {first}\n{message}"
    );
    let phase = rows
        .iter()
        .find(|r| r.contains("+4 −2"))
        .expect("a phase row");
    assert!(
        phase.trim_end().chars().count() >= width - 2,
        "the count is at the right edge\n{phase}"
    );
    let rule = rows
        .iter()
        .find(|r| r.contains("Calls ·"))
        .expect("the rule");
    assert!(rule.trim_end().chars().count() >= width - 2, "{rule}");
}

#[test]
fn an_idle_agent_shows_its_last_activity_as_finished_without_the_check() {
    let mut m = fleet(10);
    let who = at(&mut m, "payroll-fix-3", (140, 40));
    let activity = m
        .activities
        .as_mut()
        .and_then(|a| a.get_mut(&who))
        .expect("reports");
    activity.state = State::Idle;
    let mut detail = activity_at(
        m.clock.wall(),
        story(m.clock.wall()),
        Some(said_at(m.clock.wall(), "All fixed.", 10)),
    );
    detail.log.outcome = Outcome::Finished {
        report: Some("All fixed.".into()),
    };
    m.set_activity(&who, Ok(Some(detail)));
    let rows = page(&mut m, (140, 40));
    assert!(
        rows[0].contains("● finished") && !rows[0].contains('✓'),
        "{}",
        rows.join("\n")
    );
    assert!(rows.iter().any(|r| r.contains("All fixed.")));
}

#[test]
fn a_failed_activity_says_why_and_keeps_its_last_calls_open() {
    let mut m = fleet(10);
    let who = at(&mut m, "rate-limit-1", (140, 40));
    m.set_activity(
        &who,
        Ok(Some(activity_at(
            m.clock.wall(),
            story(m.clock.wall()),
            None,
        ))),
    );
    let rows = page(&mut m, (140, 40));
    assert!(
        rows[0].contains("! failed") && rows[0].contains("rate limit"),
        "{}",
        rows.join("\n")
    );
    assert!(
        rows.iter().any(|r| r.contains("E5113")),
        "the call it died on stays open"
    );
}

#[test]
fn an_activity_not_yet_started_says_so_in_the_middle_and_a_failed_read_says_why() {
    let mut m = fleet(10);
    let who = at(&mut m, "payroll-fix-3", (140, 40));
    let activity = m
        .activities
        .as_mut()
        .and_then(|a| a.get_mut(&who))
        .expect("reports");
    activity.current = None;
    activity.state = State::Idle;
    m.set_activity(&who, Ok(None));
    let rows = page(&mut m, (100, 30));
    let at = rows
        .iter()
        .position(|r| r.contains("no activity yet · s send"))
        .unwrap_or_else(|| panic!("{}", rows.join("\n")));
    assert!(at > 5 && at < rows.len() - 5, "in the middle, row {at}");
    assert!(rows[at].starts_with(' '), "centred across");

    m.set_activity(
        &who,
        Err(Cause::message("reading the transcript: denied".into())),
    );
    let rows = page(&mut m, (100, 30));
    assert!(
        rows.iter()
            .any(|r| r.contains("reading the transcript: denied"))
    );
}

#[test]
fn what_happened_since_the_user_looked_is_marked_once() {
    let mut m = fleet(10);
    let who = working(&mut m, "payroll-fix-3");
    m.track(&who).activity_view.looked.seen = Some(before(m.clock.wall(), 200));
    let rows = page(&mut m, (140, 40));
    let text = rows.join("\n");
    let marker = rows
        .iter()
        .position(|r| r.contains("since you looked"))
        .unwrap_or_else(|| panic!("{text}"));
    assert!(rows[marker].contains("3m"), "{}", rows[marker]);
    let handing = rows
        .iter()
        .position(|r| r.contains("Handing QA"))
        .expect("shown");
    let after = rows
        .iter()
        .position(|r| r.contains("guarding it and running it again."))
        .expect("shown");
    assert!(
        handing < marker && marker < after,
        "between what it had done and what it did since\n{text}"
    );
    assert_eq!(text.matches("since you looked").count(), 1);

    m.track(&who).activity_view.looked.seen = Some(before(m.clock.wall(), 1));
    let text = page(&mut m, (140, 40)).join("\n");
    assert!(!text.contains("since you looked"), "nothing is new\n{text}");
    m.track(&who).activity_view.looked.seen = None;
    let text = page(&mut m, (140, 40)).join("\n");
    assert!(
        !text.contains("since you looked"),
        "never looked: nothing to mark\n{text}"
    );
}

#[test]
fn an_interrupted_activity_says_so_and_stops_following_its_calls() {
    let mut m = fleet(10);
    let who = working(&mut m, "payroll-fix-3");
    let activity = m
        .activities
        .as_mut()
        .and_then(|a| a.get_mut(&who))
        .expect("reports");
    activity.state = State::Interrupted;
    activity.since = m.clock.wall() - Duration::from_secs(95);
    for size in [(140, 40), (70, 26)] {
        let text = page(&mut m, size).join("\n");
        assert!(text.contains("■ interrupted"), "{size:?}\n{text}");
        assert!(!text.contains("working"), "{size:?}\n{text}");
        assert!(
            !text.contains("running 12s"),
            "a call it was in the middle of no longer runs\n{text}"
        );
    }
}

/// Opens the activity of `agent` in [0] on a screen `size` and says
/// which entry the cursor is on after `keys` are pressed once [0]
/// has the keys, with the rows of every entry.
fn cursor_after(
    m: &mut Model,
    who: &SessionName,
    keys: &[crossterm::event::KeyCode],
) -> (
    Option<crate::log::EntryKey>,
    Vec<crate::log::EntryKey>,
    usize,
) {
    use crossterm::event::KeyCode;
    press(m, KeyCode::Enter);
    for key in keys {
        press(m, *key);
    }
    page(m, (100, 14));
    let main = m.areas.main.as_ref().expect("a document");
    let entries = main.entries.iter().map(|e| e.key.clone()).collect();
    let cursor = m
        .nav(&crate::model::LogKey::Activity(who.clone()))
        .and_then(|nav| nav.cursor.clone());
    (cursor, entries, main.top(&m.docs))
}

#[test]
fn the_cursor_of_a_log_scrolled_to_the_top_starts_on_its_first_entry_and_moves_one() {
    use crossterm::event::KeyCode;
    let mut m = fleet(10);
    let who = working(&mut m, "payroll-fix-3");
    page(&mut m, (100, 14));
    m.docs.scroll_to_start();
    page(&mut m, (100, 14));
    let (cursor, entries, top) = cursor_after(&mut m, &who, &[]);
    assert_eq!((top, cursor.as_ref()), (0, entries.first()), "on screen");
    assert!(entries.len() > 3, "the log overflows the screen");

    let (cursor, entries, top) = cursor_after(&mut m, &who, &[KeyCode::Char('j')]);
    assert_eq!(cursor.as_ref(), entries.get(1), "one entry down");
    assert_eq!(top, 0, "and the screen stays where it was");
}

#[test]
fn the_cursor_of_a_log_following_its_end_starts_on_the_last_entry_showing_and_moves_up_one() {
    use crossterm::event::KeyCode;
    let mut m = fleet(10);
    let who = working(&mut m, "payroll-fix-3");
    page(&mut m, (100, 14));
    let (cursor, entries, top) = cursor_after(&mut m, &who, &[]);
    assert_eq!(cursor.as_ref(), entries.last(), "the end is on screen");
    assert!(top > 0, "it follows the end");

    let (cursor, entries, _) = cursor_after(&mut m, &who, &[KeyCode::Char('k')]);
    assert_eq!(cursor.as_ref(), entries.get(entries.len() - 2));
}

#[test]
fn mixed_harnesses_render_left_aligned_short_tags_or_icons() {
    use agent_core::names::HarnessId;
    use agent_core::ports::HarnessTag;
    use agent_core::record::AgentRecord;
    use agent_core::testing::{Doing, World};

    let world = World::new();
    world.agent("alpha", Doing::Idle);
    world.agent("beta", Doing::Idle);
    let claude: HarnessId = "claude".parse().expect("id");
    let opencode: HarnessId = "opencode".parse().expect("id");
    {
        let mut records = world.store.records.lock().expect("lock");
        records.insert(
            "alpha".parse().expect("name"),
            AgentRecord::new(claude.clone(), None),
        );
        records.insert(
            "beta".parse().expect("name"),
            AgentRecord::new(opencode.clone(), None),
        );
    }
    let snapshot =
        agent_core::ops::refresh(world.svc(), &agent_core::discover::Catalogue::default())
            .expect("refreshes")
            .snapshot;
    let mut m = crate::fixtures::model("/r");
    let registered = |icon| {
        [(&claude, *b"cld"), (&opencode, *b"opc")].map(|(id, tag)| Registered {
            id: id.clone(),
            label: id.to_string(),
            tag: HarnessTag::new(tag),
            icon,
        })
    };
    m.harnesses.register(registered(Icon::Missing));
    crate::update::update(
        &mut m,
        crate::worker::Msg::Snapshot(Ok((snapshot, Vec::new()))),
    );

    let view = laid(&mut m, (160, 30));
    let rows = texts(&view.list.lines);
    let alpha_line = rows.iter().find(|l| l.contains("alpha")).expect("alpha");
    let beta_line = rows.iter().find(|l| l.contains("beta")).expect("beta");
    let cld_col = alpha_line[..alpha_line.find("[cld]").expect("short tag for claude")].width();
    let opc_col = beta_line[..beta_line.find("[opc]").expect("short tag for opencode")].width();
    assert_eq!(
        cld_col, opc_col,
        "short tags align vertically:\n{alpha_line}\n{beta_line}"
    );
    assert!(
        cld_col < 10,
        "short tags sit on the left side when wide, got col {cld_col}:\n{alpha_line}"
    );

    m.harnesses.register(registered(Icon::Shown));
    let view = laid(&mut m, (160, 30));
    let rows = texts(&view.list.lines);
    let alpha_line = rows.iter().find(|l| l.contains("alpha")).expect("alpha");
    assert!(
        !alpha_line.contains("[cld]"),
        "icons replace text tags:\n{alpha_line}"
    );
    assert_eq!(view.icons.len(), 2, "one icon per mixed row");
    assert_eq!(
        view.icons[0].col, view.icons[1].col,
        "left-side icons share one column"
    );
    assert!(
        view.icons[0].col < 10,
        "icons sit on the left side, got col {}",
        view.icons[0].col
    );
}

fn badge_pr(
    num: u64,
    branch: &str,
    base: &str,
    state: PullRequestState,
    checks: Option<ChecksRollup>,
) -> agent_core::pulls::BranchPullRequest {
    agent_core::pulls::BranchPullRequest {
        state,
        checks,
        ..crate::fixtures::stacked_pr(num, branch, base)
    }
}

#[test]
fn branches_say_whether_they_are_being_read_or_why_they_cant_be() {
    use crate::cause::Cause;
    use crate::model::RefsLoad;

    let mut m = stacked_branch_model();
    let root = crate::fixtures::root(&m);
    m.show_tab(crate::model::ChangesTab::Branches);
    let asking = RefsLoad::asked(1);
    let mut failed = asking.clone();
    failed.answered(Err(Cause::message("git timed out\nand more".into())));
    let mut again = failed.clone();
    assert!(again.ask_again(2));
    for (load, says) in [
        (asking, "reading branches…"),
        (failed, "git: git timed out"),
        (again, "git: git timed out"),
    ] {
        m.repo_refs.insert(root.clone(), load);
        let shown = screen(&render(&mut m, (120, 50))).join("\n");
        assert!(shown.contains(says), "{says}:\n{shown}");
        assert!(!shown.contains("no base"), "{shown}");
    }
}

#[test]
fn a_branch_pushed_to_since_it_was_merged_isnt_drawn_as_finished() {
    use agent_core::pulls::HeadSince;

    for (since, mark, struck) in [
        (HeadSince::Moved, " #101 ", false),
        (HeadSince::Unmoved, " #101 merged ", true),
        (HeadSince::Gone, " #101 merged ", true),
    ] {
        let state = PullRequestState::Merged(since);
        let mut m = stacked_branch_model_on(state);
        m.show_tab(ChangesTab::Branches);
        m.enter_changes();
        let shown = screen(&render(&mut m, (120, 50)));
        let row = shown.iter().find(|row| row.contains("─┐ stack-base"));
        assert!(
            row.is_some_and(|row| row.contains(mark)),
            "{since:?}: {row:?}"
        );

        let pr = badge_pr(101, "stack-base", "main", state, None);
        let badge = PrStatus::of(&m, &pr).badge_span(101);
        let is_struck = badge.style.add_modifier.contains(Modifier::CROSSED_OUT);
        assert_eq!(is_struck, struck, "{since:?}");
    }
}

fn stacked_branch_model() -> Model {
    stacked_branch_model_on(crate::fixtures::MERGED)
}

/// The pull request of the branch the others are stacked on is `base`.
fn stacked_branch_model_on(base: PullRequestState) -> Model {
    use agent_core::pulls::Maturity;

    let mut m = fleet(4);
    m.pulls.set_enabled(true);
    m.show_view(Tab::Overview);
    let agent = name("auth-refresh-2");
    m.set_cursor(Cursor::Entry(agent.clone()));
    let (repo, entry) = m.snapshot().expect("snap").entry(&agent).expect("agent");
    let root = repo.key().root().expect("root").clone();
    let head_branch = m
        .branch_tree(entry)
        .and_then(|tree| tree.head().map(|b| b.name.clone()))
        .expect("head");
    let open = PullRequestState::Open(Maturity::Ready);
    let draft = PullRequestState::Open(Maturity::Draft);
    crate::fixtures::list_pulls(
        &mut m,
        &root,
        vec![
            badge_pr(101, "stack-base", "main", base, None),
            badge_pr(
                102,
                head_branch.as_str(),
                "stack-base",
                open,
                Some(ChecksRollup::Failing),
            ),
            badge_pr(103, "stack-tip", head_branch.as_str(), draft, None),
        ],
    );
    m
}

#[test]
fn branches_tab_expands_on_focus() {
    let mut m = stacked_branch_model();
    m.show_tab(ChangesTab::Branches);

    for size in [(80, 24), (120, 48)] {
        let col_h = usize::from(size.1 - 1);
        for panel in [Focused::Agents, Focused::activity(), Focused::Changes] {
            m.panel = panel.clone();
            render(&mut m, size);
            let got = [
                usize::from(m.areas.agent_panel.height),
                usize::from(m.areas.changes_panel.height),
            ];
            let expected = base_heights(col_h, false);
            assert_eq!(got, [expected[1], expected[2]], "{size:?} {panel:?}");
        }
    }
}

/// A branch, what its pull request is onto, and that pull request. No
/// branch in the second place is one with no pull request.
type Listed<'a> = (
    &'a str,
    &'a str,
    u64,
    PullRequestState,
    Option<ChecksRollup>,
);

const READY: PullRequestState = PullRequestState::Open(Maturity::Ready);
const DRAFT: PullRequestState = PullRequestState::Open(Maturity::Draft);
const CLOSED: PullRequestState = PullRequestState::Closed(agent_core::pulls::HeadSince::Unmoved);
const PASS: Option<ChecksRollup> = Some(ChecksRollup::Passing);
const FAIL: Option<ChecksRollup> = Some(ChecksRollup::Failing);
const PEND: Option<ChecksRollup> = Some(ChecksRollup::Pending);

/// [3] Branches of an agent on `head` that made all of `branches`.
/// Those named in `missing` have a pull request and are not here.
fn on_branches(head: &str, branches: &[Listed<'_>], missing: &[&str]) -> Model {
    let mut m = fleet(4);
    m.pulls.set_enabled(true);
    m.show_view(Tab::Overview);
    let agent = name("auth-refresh-2");
    m.set_cursor(Cursor::Entry(agent.clone()));
    let mut facts = crate::fixtures::unchanged();
    facts.compared = Compared::Branch {
        branch: branch_name(head),
        base: crate::fixtures::origin_main(),
    };
    m.set_test_facts(&agent, Ok(facts));
    let root = crate::fixtures::root(&m);
    let here: Vec<&str> = branches
        .iter()
        .map(|b| b.0)
        .filter(|b| !missing.contains(b))
        .collect();
    crate::fixtures::set_refs(&mut m, &root, crate::fixtures::refs(here.iter().copied()));
    m.track(&agent).created_branches = here.iter().map(|b| branch_name(b)).collect();
    let pulls = branches
        .iter()
        .filter(|b| !b.1.is_empty())
        .map(|(branch, base, number, state, checks)| {
            badge_pr(*number, branch, base, *state, *checks)
        })
        .collect();
    let all = branches.iter().map(|b| branch_name(b.0));
    crate::fixtures::answer_pulls(&mut m, &root, all, pulls);
    m.show_tab(ChangesTab::Branches);
    m.enter_changes();
    m.settle();
    m
}

fn drawn_at(m: &mut Model, size: (u16, u16)) -> Vec<String> {
    render(m, size);
    m.settle();
    let laid = laid(m, size);
    let lines = &panel_3(&laid).panel.lines;
    texts(lines).iter().map(|l| l.trim_end().into()).collect()
}

fn drawn(m: &mut Model) -> Vec<String> {
    drawn_at(m, (120, 48))
}

const LOW_TOP: [Listed<'_>; 2] = [
    ("low", "main", 1, READY, PASS),
    ("top", "low", 2, READY, PASS),
];

const SPLIT: [Listed<'_>; 6] = [
    ("cache-key", "main", 39, READY, PASS),
    ("cache-store", "cache-key", 41, READY, FAIL),
    ("auth-types", "cache-store", 50, READY, PASS),
    ("auth-login", "auth-types", 51, READY, PEND),
    ("forecast-cache", "cache-store", 42, READY, PEND),
    ("fix-timezone", "main", 37, READY, PASS),
];

#[test]
fn branches_are_drawn_as_they_were_started_from_each_other() {
    let one = [("forecast-cache", "main", 42, READY, PEND)];
    let stack = [
        ("cache-key", "main", 39, READY, PASS),
        ("cache-store", "cache-key", 41, READY, FAIL),
        ("forecast-cache", "cache-store", 42, DRAFT, None),
    ];
    let stacks = [
        ("auth-types", "main", 50, READY, PASS),
        ("auth-login", "auth-types", 51, READY, PEND),
        ("cache-key", "main", 39, READY, None),
        ("forecast-cache", "cache-key", 42, READY, PEND),
        ("try-sqlite", "", 0, READY, None),
    ];
    let mut stack_on_a_stack = SPLIT.to_vec();
    stack_on_a_stack.extend([
        ("auth-tokens", "auth-types", 52, DRAFT, None),
        ("auth-refresh", "auth-tokens", 53, DRAFT, None),
    ]);
    let cases: [(&str, &[Listed<'_>], &[&str]); 5] = [
        (
            "one branch",
            &one,
            &["   main", "▌* └── forecast-cache       #42~"],
        ),
        (
            "one stack",
            &stack,
            &[
                "   main",
                "   └─┐ cache-key            #39✓",
                "     │ cache-store          #41!",
                "▌*   └ forecast-cache      (#42)",
            ],
        ),
        (
            "several stacks",
            &stacks,
            &[
                "   main",
                "   ├─┐ cache-key             #39",
                "▌* │ └ forecast-cache       #42~",
                "   ├─┐ auth-types           #50✓",
                "   │ └ auth-login           #51~",
                "   └── try-sqlite",
            ],
        ),
        (
            "a split",
            &SPLIT,
            &[
                "   main",
                "   ├─┐ cache-key            #39✓",
                "   │ └ cache-store          #41!",
                "   │   ├─┐ auth-types       #50✓",
                "   │   │ └ auth-login       #51~",
                "▌* │   └── forecast-cache   #42~",
                "   └── fix-timezone         #37✓",
            ],
        ),
        (
            "a stack on a stack",
            &stack_on_a_stack,
            &[
                "   main",
                "   ├─┐ cache-key            #39✓",
                "   │ └ cache-store          #41!",
                "   │   ├── auth-types       #50✓",
                "   │   │   ├── auth-login   #51~",
                "   │   │   └─┐ auth-tokens (#52)",
                "   │   │     └ auth-refre… (#53)",
                "▌* │   └── forecast-cache   #42~",
                "   └── fix-timezone         #37✓",
            ],
        ),
    ];
    for (case, branches, expected) in cases {
        let mut m = on_branches("forecast-cache", branches, &[]);
        assert_eq!(drawn(&mut m), expected, "{case}");
    }
}

#[test]
fn a_branch_that_lost_the_one_under_it_says_how_before_its_mark() {
    use agent_core::pulls::HeadSince;

    let merged = PullRequestState::Merged;
    for (state, missing, expected) in [
        (merged(HeadSince::Unmoved), &[][..], "#42✓"),
        (merged(HeadSince::Gone), &[], "move  #42✓"),
        (CLOSED, &[], "on closed  #42✓"),
        (CLOSED, &["low"], "can't compare  #42✓"),
        (
            PullRequestState::Closed(HeadSince::Gone),
            &["low"],
            "on deleted  #42✓",
        ),
        (READY, &["low"], "can't compare  #42✓"),
    ] {
        let branches = [
            ("low", "main", 41, state, None),
            ("high", "low", 42, READY, PASS),
        ];
        let mut m = on_branches("high", &branches, missing);
        let shown = drawn(&mut m);
        let row = shown.last().expect("a row");
        let (_, right) = row.split_once("high").expect("its name");
        assert_eq!(right.trim(), expected, "{state:?}");
    }
    let ended = [
        ("low", "main", 41, crate::fixtures::MERGED, None),
        ("high", "low", 42, CLOSED, PASS),
    ];
    let rows = drawn(&mut on_branches("high", &ended, &[]));
    assert_eq!(rows[2], "▌*   └ high           #42 closed");
}

const FINISHED: [Listed<'_>; 3] = [
    ("retry-api", "main", 31, crate::fixtures::MERGED, None),
    ("bump-deps", "main", 30, crate::fixtures::MERGED, None),
    ("old-parser", "main", 29, CLOSED, None),
];

#[test]
fn finished_branches_are_one_row_until_enter_opens_it() {
    let mut branches = vec![("forecast-cache", "main", 42, READY, PEND)];
    branches.extend(FINISHED);
    let mut m = on_branches("forecast-cache", &branches, &[]);
    let folded = [
        "   main",
        "▌* └── forecast-cache       #42~",
        " ▸ 3 finished",
    ];
    assert_eq!(drawn(&mut m), folded);
    press(&mut m, KeyCode::Char('j'));
    assert_eq!(drawn(&mut m)[2], "▌▸ 3 finished");
    press(&mut m, KeyCode::Enter);
    assert_eq!(
        drawn(&mut m)[2..],
        [
            "▌▾ 3 finished",
            "     retry-api        #31 merged",
            "     bump-deps        #30 merged",
            "     old-parser       #29 closed",
        ]
    );
    assert!(m.place().drill().is_none());
    press(&mut m, KeyCode::Char('j'));
    assert_eq!(m.selected_branch_pr().map(|pr| pr.pr.number), Some(31));
    press(&mut m, KeyCode::Char('-'));
    assert_eq!(drawn(&mut m)[2], "▌▸ 3 finished");
    press(&mut m, KeyCode::Char('k'));
    assert_eq!(drawn(&mut m), folded);
}

#[test]
fn a_level_left_out_of_a_narrow_panel_is_marked_where_it_was() {
    let mut branches = SPLIT.to_vec();
    branches.extend([
        ("auth-tokens", "auth-types", 52, DRAFT, None),
        ("auth-refresh", "auth-tokens", 53, DRAFT, None),
    ]);
    let mut m = on_branches("forecast-cache", &branches, &[]);
    let rows = drawn_at(&mut m, (80, 24));
    assert_eq!(
        rows,
        [
            "   main",
            "   ├─┐ cache-key       #39✓",
            "   │ └ cache-store     #41!",
            "   │   ├── auth-types  #50✓",
            "   │ … ├── auth-login  #51~",
            "   │ … └─┐ auth-toke… (#52)",
            "   │ …   └ auth-refr… (#53)",
            "▌* │   └── forecast-c… #42~",
            "   └── fix-timezone    #37✓",
        ]
    );
}

#[test]
fn a_stack_folds_and_expands_with_the_cursor_in_it() {
    let mut m = on_branches("forecast-cache", &SPLIT, &[]);
    press(&mut m, KeyCode::Char('-'));
    let folded = [
        "   main",
        "▌  ├─▸ cache-key +4       1!  2~",
        "   └── fix-timezone         #37✓",
    ];
    assert_eq!(drawn(&mut m), folded);
    press(&mut m, KeyCode::Char('j'));
    press(&mut m, KeyCode::Char('-'));
    assert_eq!(status(&m), Some("nothing to collapse here"));
    press(&mut m, KeyCode::Char('k'));
    assert_eq!(drawn(&mut m), folded, "it stays folded");
    press(&mut m, KeyCode::Char('='));
    assert_eq!(drawn(&mut m).len(), 7);
    press(&mut m, KeyCode::Char('-'));
    press(&mut m, KeyCode::Enter);
    assert_eq!(drawn(&mut m).len(), 7);
    assert!(m.place().drill().is_none(), "⏎ only expands it");
}

#[test]
fn a_folded_stack_has_the_mark_of_any_branch_in_it_and_its_page_says_which() {
    let mut m = on_branches("forecast-cache", &SPLIT, &[]);
    let root = crate::fixtures::root(&m);
    let refs = agent_core::testing::edited_refs(m.repo_refs(&root).expect("set"), |b| {
        let one = Unpushed::Commits(NonZeroUsize::MIN);
        b.unpushed = [(branch_name("cache-store"), one)].into();
    });
    crate::fixtures::set_refs(&mut m, &root, refs);
    press(&mut m, KeyCode::Char('-'));
    let rows = drawn(&mut m);
    let marked: Vec<_> = rows.iter().filter(|row| row.contains('↑')).collect();
    assert!(
        matches!(marked[..], [row] if row.contains("─▸ cache-key +")),
        "{rows:?}"
    );
    press(&mut m, KeyCode::Char('='));
    press(&mut m, KeyCode::Char('S'));
    let page = page_of(&mut m, "cache-store", (140, 40)).join("\n");
    assert!(
        page.contains("Whole stack") && page.contains("1 unpushed"),
        "{page}"
    );
}

#[test]
fn stacks_the_cursor_isnt_in_fold_when_they_dont_fit() {
    let mut branches = SPLIT.to_vec();
    branches.extend([
        ("table-rows", "main", 60, READY, PASS),
        ("table-sort", "table-rows", 61, READY, PASS),
    ]);
    branches.extend(FINISHED);
    let mut m = on_branches("table-sort", &branches, &[]);
    assert_eq!(
        drawn_at(&mut m, (100, 22)),
        [
            "   main",
            "   ├─┐ table-rows      #60✓",
            "▌* │ └ table-sort      #61✓",
            "   ├─▸ cache-key +4  1!  2~",
            "   └── fix-timezone    #37✓",
            " ▸ 3 finished",
        ]
    );
}

#[test]
fn the_cursor_stays_on_its_branch_when_the_rows_change() {
    let above = [&SPLIT[..], &[("a-new-one", "cache-key", 60, READY, PASS)]].concat();
    let mut m = on_branches("forecast-cache", &above, &["a-new-one"]);
    crate::fixtures::point_at_branch(&mut m, "auth-login");
    let was = m.changes_row();
    let root = crate::fixtures::root(&m);
    let refs = crate::fixtures::refs(above.iter().map(|b| b.0));
    crate::fixtures::set_refs(&mut m, &root, refs);
    m.settle();
    let row = m.selected_branch_row().expect("a row");
    assert_eq!(row.name(), Some(&branch_name("auth-login")));
    assert_ne!(m.changes_row(), was, "a row went in above it");
}

/// `branch` checked out with two uncommitted files.
fn with_uncommitted(m: &mut Model, branch: &str) {
    let mut facts = facts();
    facts.pending = facts.changed.clone();
    facts.compared = Compared::Branch {
        branch: branch_name(branch),
        base: crate::fixtures::origin_main(),
    };
    m.set_test_facts(&name("auth-refresh-2"), Ok(facts));
}

#[test]
fn one_mark_says_something_is_only_here_and_panel_0_says_what() {
    let branches = [
        ("fix", "", 0, READY, None),
        ("ahead", "main", 42, READY, PASS),
        ("done", "main", 43, crate::fixtures::MERGED, None),
        ("on-a-fork", "main", 44, READY, PASS),
        ("pushed", "", 0, READY, None),
    ];
    let mut m = on_branches("fix", &branches, &[]);
    with_uncommitted(&mut m, "fix");
    let marked = |m: &mut Model| {
        let rows = drawn(m).into_iter().filter(|row| row.contains('↑'));
        rows.map(|row| row.split("── ").last().expect("a name").to_string())
            .collect::<Vec<_>>()
    };
    let files = m.facts(&name("auth-refresh-2")).expect("set").dirty();
    assert_eq!(marked(&mut m).len(), 1);
    let said = |m: &mut Model, branch| page_of(m, branch, (140, 40)).join("\n");
    let uncommitted = format!("\n ↑ {files} uncommitted files\n");
    assert!(said(&mut m, "fix").contains(&uncommitted));

    let root = crate::fixtures::root(&m);
    let refs = agent_core::testing::edited_refs(m.repo_refs(&root).expect("set"), |b| {
        let two = NonZeroUsize::new(2).expect("two");
        b.unpushed = [
            ("fix", Unpushed::Never),
            ("ahead", Unpushed::Commits(two)),
            ("on-a-fork", Unpushed::Never),
            ("done", Unpushed::Commits(two)),
        ]
        .map(|(branch, unpushed)| (branch_name(branch), unpushed))
        .into();
    });
    crate::fixtures::set_refs(&mut m, &root, refs);
    m.settle();
    let rows = marked(&mut m);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(
        rows[1].starts_with("ahead ") && rows[1].ends_with("↑  #42✓"),
        "{rows:?}"
    );
    assert!(
        rows[0].starts_with("fix ") && rows[0].ends_with(" ↑"),
        "{rows:?}"
    );
    let both = format!("\n ↑ never pushed, {files} uncommitted files\n");
    assert!(said(&mut m, "fix").contains(&both));
    assert!(said(&mut m, "ahead").contains("\n ↑ 2 unpushed\n"));
    assert!(!said(&mut m, "pushed").contains('↑'));
}

#[test]
fn branch_rows_fit_at_every_size_and_cut_names_before_marks() {
    let mut branches = SPLIT.to_vec();
    let long = "a-very-long-branch-name-that-never-fits-in-any-panel";
    branches.extend([
        ("low", "main", 70, CLOSED, None),
        (long, "low", 71, READY, FAIL),
    ]);
    branches.extend(FINISHED);
    for size in SIZES.into_iter().chain([(60, 24), (120, 14)]) {
        for on in ["forecast-cache", long, "old-parser"] {
            let mut m = on_branches("forecast-cache", &branches, &[]);
            m.track(&name("auth-refresh-2")).branch_spot =
                Some(crate::branches::BranchSpot::Branch(branch_name(on)));
            render(&mut m, size);
            let laid = laid(&mut m, size);
            let Some(ChangesPanel { panel, .. }) = laid.changes.as_ref() else {
                continue;
            };
            let lines = texts(&panel.lines);
            assert!(lines.len() <= usize::from(panel.area.height) - 2);
            let selected = lines.iter().find(|l| l.starts_with('▌'));
            let selected = selected.unwrap_or_else(|| panic!("{size:?} {lines:?}"));
            for line in &lines {
                assert!(
                    line.width() <= usize::from(panel.area.width) - 2,
                    "{size:?}: {line:?}"
                );
            }
            if on == long {
                assert!(selected.contains("on closed  #71!"), "{size:?}: {selected}");
                assert!(selected.contains('…'), "{size:?}: {selected}");
            }
        }
    }
}

#[test]
fn a_parent_that_isnt_here_has_a_row_of_its_own_that_is_never_drilled() {
    for (state, under, lost, why) in [
        (READY, "not fetched", "can't compare", "low not fetched"),
        (CLOSED, "not fetched", "can't compare", "low not fetched"),
        (
            crate::fixtures::MERGED,
            "#41 merged",
            "move",
            "low was merged and deleted",
        ),
        (
            PullRequestState::Closed(agent_core::pulls::HeadSince::Gone),
            "#41 closed",
            "on deleted",
            "low was closed and deleted",
        ),
    ] {
        let branches = [
            ("low", "main", 41, state, None),
            ("high", "low", 42, READY, PASS),
            ("old", "low", 40, crate::fixtures::MERGED, None),
        ];
        let mut m = on_branches("high", &branches, &["low"]);
        let rows = drawn(&mut m);
        assert!(rows[1].starts_with("   └─┐ low "), "{rows:?}");
        assert!(rows[1].ends_with(under), "{rows:?}");
        assert!(rows[2].starts_with("▌*   └ high "), "{rows:?}");
        assert!(rows[2].ends_with(&format!("{lost}  #42✓")), "{rows:?}");
        assert_eq!(rows[3], " ▸ 1 finished");

        press(&mut m, KeyCode::Char('k'));
        assert!(drawn(&mut m)[1].starts_with("▌  └─┐ low "));
        let shown = screen(&render(&mut m, (160, 48))).join("\n");
        assert!(shown.contains(why), "{why}:\n{shown}");
        let opened = press(&mut m, KeyCode::Char('o'));
        assert!(opened.iter().any(|e| matches!(
            e,
            crate::update::Effect::OpenUrl(url) if url.as_str().ends_with("/pull/41")
        )));
        press(&mut m, KeyCode::Enter);
        assert!(m.place().drill().is_none());
        assert_eq!(status(&m), Some(why));
    }
}

fn status(m: &Model) -> Option<&str> {
    m.status.as_ref().map(|s| s.text.as_str())
}

#[test]
fn the_trunk_has_no_mark_checked_out_or_not() {
    let branches = [
        ("main", "", 0, READY, None),
        ("fix", "main", 42, READY, PASS),
    ];
    let mut m = on_branches("main", &branches, &[]);
    assert_eq!(drawn(&mut m)[0], "▌* main");
    let mut m = on_branches("fix", &branches, &[]);
    assert_eq!(drawn(&mut m)[0], "   main");
}

#[test]
fn with_no_default_branch_the_tree_grows_from_the_one_the_pull_requests_are_onto() {
    for trunk in ["main", "master"] {
        let branches = [("fix", trunk, 42, READY, PASS)];
        let mut m = on_branches("fix", &branches, &[]);
        let root = crate::fixtures::root(&m);
        let refs = crate::fixtures::refs(["fix", "main", "master"]);
        let refs = agent_core::testing::edited_refs(&refs, |b| b.on_origin.clear());
        crate::fixtures::set_refs(&mut m, &root, refs);
        m.settle();
        assert_eq!(drawn(&mut m)[0], format!("   {trunk}"));
    }
}

#[test]
fn the_cursors_branch_shows_wherever_it_is_when_the_keys_are_elsewhere() {
    let names: Vec<String> = (10..30).map(|i| format!("step-{i}")).collect();
    let branches: Vec<Listed<'_>> = std::iter::once("main")
        .chain(names.iter().map(String::as_str))
        .zip(&names)
        .zip(50..)
        .map(|((base, name), number)| (name.as_str(), base, number, READY, PASS))
        .collect();
    for on in &names {
        let mut m = on_branches(on, &branches, &[]);
        m.panel = Focused::Agents;
        let rows = drawn_at(&mut m, (120, 24));
        assert!(rows.iter().any(|row| row.contains(on)), "{on}: {rows:?}");
    }
}

#[test]
fn keys_that_fold_offer_and_say_only_what_is_true_of_the_row() {
    use crate::keymap::{Situation, help};

    let zeros = |m: &Model| {
        let spelling = crate::keymap::Spelling::default();
        let help = help(&Situation::of(m), &spelling, "");
        let rows = help.local.iter().chain(&help.global);
        rows.filter(|row| row.keys.split(' ').any(|key| key == "0"))
            .count()
    };
    let mut branches = vec![("fix", "main", 42, READY, PASS)];
    branches.extend(FINISHED);
    let mut m = on_branches("fix", &branches, &[]);
    assert_eq!(zeros(&m), 1);
    press(&mut m, KeyCode::Char('j'));
    assert_eq!(zeros(&m), 1, "it goes to the list of finished ones");
    press(&mut m, KeyCode::Char('k'));
    press(&mut m, KeyCode::Char('-'));
    assert_eq!(status(&m), Some("nothing to collapse here"));

    m.repo_refs.clear();
    m.settle();
    press(&mut m, KeyCode::Char('='));
    assert_eq!(status(&m), Some("nothing to expand here"));
}

#[test]
fn enter_offers_files_only_on_a_branch_that_has_some() {
    let branches = [
        ("low", "main", 41, READY, None),
        ("high", "low", 42, READY, PASS),
        ("top", "high", 43, READY, PASS),
    ];
    let enter = |m: &Model| {
        let sit = crate::keymap::Situation::of(m);
        crate::keymap::footer(&sit, &crate::keymap::Spelling::default())
            .into_iter()
            .find(|h| h.keys == "⏎")
            .map(|h| h.label.into_owned())
    };
    let mut m = on_branches("top", &branches, &["low"]);
    for (branch, offered) in [("low", None), ("high", None), ("top", Some("files"))] {
        m.show_tab(ChangesTab::Branches);
        crate::fixtures::point_at_branch(&mut m, branch);
        assert_eq!(enter(&m).as_deref(), offered, "{branch}");
        press(&mut m, KeyCode::Char(']'));
        assert_eq!(m.place().tab(), ChangesTab::Commits);
        assert_eq!(enter(&m), None, "{branch}'s commits aren't read");
    }
    crate::fixtures::read_commits(&mut m, vec![commit("abc1234", "Fix login")]);
    m.settle();
    assert_eq!(enter(&m).as_deref(), Some("files"), "a commit has some");
}

const GONE: PullRequestState = PullRequestState::Closed(agent_core::pulls::HeadSince::Gone);
const KEPT: PullRequestState = PullRequestState::Merged(agent_core::pulls::HeadSince::Unmoved);

/// [0] with the cursor of [3] on `branch`: its title, then its rows
/// down to the commits, once they are read.
fn page_of(m: &mut Model, branch: &str, size: (u16, u16)) -> Vec<String> {
    crate::fixtures::point_at_branch(m, branch);
    m.settle();
    if let Some((key, _)) = m.hovered_document() {
        let now = m.clock.mono();
        let _ = m.docs.due(now + crate::document::REST);
        let log = agent_core::changes::BranchLog::default();
        m.docs
            .loaded(&key, Ok(crate::document::Doc::Branch(log)), now);
    }
    page_as_it_is(m, size)
}

fn page_as_it_is(m: &mut Model, size: (u16, u16)) -> Vec<String> {
    let terminal = render(m, size);
    m.settle();
    let area = m.areas.terminal;
    let buffer = terminal.backend().buffer();
    let row = |y: u16| -> String {
        let cells = (area.left()..area.right()).map(|x| buffer[(x, y)].symbol());
        cells.collect::<String>().trim_end().to_string()
    };
    let mut rows: Vec<String> = (area.top()..area.bottom()).map(row).collect();
    while rows.last().is_some_and(String::is_empty) {
        rows.pop();
    }
    rows.insert(0, row(area.top() - 1));
    rows
}

/// What the footer says `s` does.
fn offered(m: &Model) -> Option<String> {
    hinted(m, "s")
}

fn hinted(m: &Model, key: &str) -> Option<String> {
    let sit = crate::keymap::Situation::of(m);
    let hints = crate::keymap::footer(&sit, &crate::keymap::Spelling::default());
    let of_key: Vec<_> = hints.into_iter().filter(|h| h.keys == key).collect();
    assert!(of_key.len() < 2, "one hint for one key");
    of_key.into_iter().next().map(|h| h.label.into_owned())
}

/// The quote and the text in the box of the selected agent.
fn written(m: &Model) -> Option<(Option<String>, String)> {
    let to = m.selected_entry()?.name();
    match m.tracked(to)?.compose.as_ref()? {
        crate::track::Compose::Editing(content) => Some((
            content.quote().map(|q| q.as_str().to_string()),
            content.text().as_str().to_string(),
        )),
        crate::track::Compose::Sending { .. } => None,
    }
}

const MOVE: &str = "ask agent to move it";

#[test]
fn a_branch_that_lost_the_one_it_is_on_says_how_and_s_writes_what_to_ask() {
    let on = |state| {
        vec![
            ("cache-key", "main", 39, READY, PASS),
            ("cache-store", "cache-key", 41, state, None),
            ("forecast-cache", "cache-store", 42, READY, PASS),
            ("fix-timezone", "main", 37, READY, PASS),
        ]
    };
    let picture = " main ─── cache-key ─── cache-store ─── forecast-cache";
    let under = " ".repeat(24);
    for (state, missing, became, said, asks) in [
        (
            crate::fixtures::MERGED,
            None,
            "merged, deleted",
            [
                " ~ cache-store was merged into cache-key and deleted.",
                "   This branch has to move onto cache-key.",
            ],
            (
                MOVE,
                "cache-store was merged into cache-key and deleted",
                "Move forecast-cache onto cache-key.",
            ),
        ),
        (
            CLOSED,
            None,
            "closed",
            [
                " ~ cache-store was closed without being merged.",
                "   Its commits are still in this branch.",
            ],
            (
                MOVE,
                "cache-store was closed without being merged",
                "Move forecast-cache onto cache-key.",
            ),
        ),
        (
            GONE,
            None,
            "closed, deleted",
            [
                " ~ cache-store was closed and deleted without being merged.",
                "   Compared with cache-key, so its commits show here too.",
            ],
            (
                MOVE,
                "cache-store was closed and deleted without being merged",
                "Move forecast-cache onto cache-key.",
            ),
        ),
        (
            READY,
            Some("cache-store"),
            "not fetched",
            [
                " ~ cache-store isn't fetched, so there is nothing to compare this with.",
                "   git fetch gets it.",
            ],
            (
                "ask agent to fetch it",
                "cache-store isn't fetched",
                "Fetch cache-store.",
            ),
        ),
    ] {
        let missing: Vec<&str> = missing.into_iter().collect();
        let mut m = on_branches("fix-timezone", &on(state), &missing);
        let page = page_of(&mut m, "forecast-cache", (140, 40));
        assert_eq!(page[3..7], ["", picture, &format!("{under}{became}"), ""]);
        assert_eq!(page[7..9], said, "{page:#?}");
        assert_eq!(page[9], " ✓ checks passing");

        let (hint, quote, text) = asks;
        assert_eq!(offered(&m).as_deref(), Some(hint));
        assert!(
            press(&mut m, KeyCode::Char('s')).is_empty(),
            "nothing is sent"
        );
        let asked = Some((Some(quote.to_string()), text.to_string()));
        assert_eq!(written(&m), asked);
        assert!(matches!(m.overlay, Overlay::Talk(_)));
    }
}

#[test]
fn a_merged_branch_that_is_still_there_is_said_and_nothing_is_asked() {
    let branches = [
        ("cache-key", "main", 40, KEPT, PASS),
        ("cache-store", "cache-key", 41, READY, FAIL),
    ];
    let mut m = on_branches("cache-store", &branches, &[]);
    assert_eq!(
        page_of(&mut m, "cache-store", (140, 40))[3..],
        [
            "",
            " main ─── cache-key ─── cache-store",
            "          merged",
            "",
            " cache-key was merged into main. The pull request still goes into cache-key.",
            " ! checks failing",
            "",
            " loading checks…",
            "",
            " nothing ahead of main",
        ]
    );
    assert_eq!(offered(&m).as_deref(), Some("send"));
    press(&mut m, KeyCode::Char('s'));
    assert_eq!(written(&m), Some((None, String::new())));
}

#[test]
fn a_branch_with_no_pull_request_says_what_it_is_compared_with() {
    let mut m = on_branches("try-sqlite", &[("try-sqlite", "", 0, READY, None)], &[]);
    assert!(page_of(&mut m, "try-sqlite", (140, 40))[0].contains(" Branch · try-sqlite vs "));
    assert_eq!(
        page_of(&mut m, "try-sqlite", (140, 40))[1..],
        [
            " no pull request, so this is compared with main",
            "",
            " nothing ahead of main",
        ]
    );
    assert_eq!(offered(&m).as_deref(), Some("send"));
}

#[test]
fn what_is_checked_out_says_what_its_commits_are_compared_with() {
    let on = |state| {
        [
            ("low", "main", 1, READY, PASS),
            ("mid", "low", 2, state, PASS),
            ("top", "mid", 3, READY, PASS),
        ]
    };
    let mut m = on_branches("top", &on(GONE), &[]);
    let page = page_of(&mut m, "top", (140, 40));
    assert_eq!(
        page[8],
        "   Compared with main, so its commits show here too."
    );
    let mut m = on_branches("top", &on(READY), &["mid"]);
    let page = page_of(&mut m, "top", (140, 40));
    assert_eq!(
        page[7],
        " ~ mid isn't fetched, so this is compared with main."
    );
}

#[test]
fn a_page_names_the_base_its_commits_were_read_against_until_others_are_read() {
    let mut m = on_branches("top", &LOW_TOP, &[]);
    let size = (140, 40);
    let says = |page: &[String], base: &str| {
        assert!(page[0].contains(&format!(" top vs {base} ")), "{page:#?}");
        let nothing = format!(" nothing ahead of {base}");
        assert_eq!(page.last(), Some(&nothing));
    };
    says(&page_of(&mut m, "top", size), "main");
    let mut facts = crate::fixtures::unchanged();
    facts.compared = Compared::Branch {
        branch: branch_name("top"),
        base: (&local_branch("low", "a1")).into(),
    };
    m.set_test_facts(&name("auth-refresh-2"), Ok(facts));
    m.settle();
    m.docs.invalidate_layout();
    says(&page_as_it_is(&mut m, size), "main");
    says(&page_of(&mut m, "top", size), "low");
}

#[test]
fn a_page_names_the_base_git_used_when_it_isnt_the_one_asked_for() {
    let mut m = on_branches("low", &LOW_TOP, &[]);
    crate::fixtures::point_at_branch(&mut m, "top");
    m.settle();
    let (key, _) = m.hovered_document().expect("its page");
    assert!(m.docs.request(&key));
    let log = agent_core::changes::BranchLog {
        base: Some(crate::fixtures::origin_main()),
        ..Default::default()
    };
    let now = m.clock.mono();
    m.docs
        .loaded(&key, Ok(crate::document::Doc::Branch(log)), now);
    let page = page_of(&mut m, "top", (140, 40));
    assert!(page[0].contains(" top vs main "), "{page:#?}");
    assert_eq!(page.last(), Some(&" nothing ahead of main".to_string()));
}

#[test]
fn a_request_that_wasnt_edited_goes_with_the_box_and_what_was_typed_stays() {
    let branches = [
        ("cache-key", "main", 40, crate::fixtures::MERGED, PASS),
        ("cache-store", "cache-key", 41, READY, PASS),
        ("old", "main", 50, CLOSED, PASS),
        ("next", "old", 51, READY, PASS),
    ];
    let mut m = on_branches("cache-store", &branches, &[]);
    crate::fixtures::point_at_branch(&mut m, "cache-store");
    m.settle();
    press(&mut m, KeyCode::Char('s'));
    press(&mut m, KeyCode::Esc);
    assert_eq!(written(&m), None);
    crate::fixtures::point_at_branch(&mut m, "next");
    m.settle();
    press(&mut m, KeyCode::Char('s'));
    press(&mut m, KeyCode::Char('!'));
    press(&mut m, KeyCode::Esc);
    let kept = Some((
        Some("old was closed without being merged".to_string()),
        "Move next onto main.!".to_string(),
    ));
    assert_eq!(written(&m), kept);
    crate::fixtures::point_at_branch(&mut m, "cache-store");
    m.settle();
    assert_eq!(offered(&m).as_deref(), Some("send"));
    press(&mut m, KeyCode::Char('s'));
    assert_eq!(written(&m), kept, "what is being written comes first");
    let sent = press(&mut m, KeyCode::Enter);
    assert!(sent.iter().any(|e| matches!(
        e,
        crate::update::Effect::Job(crate::worker::Job::Reply { to, prompt, .. })
            if *to == name("auth-refresh-2")
                && prompt.as_str()
                    == "> old was closed without being merged\n\nMove next onto main.!"
    )));
}

/// Sends what the box holds, which the agent refuses.
fn refused(m: &mut Model) {
    let sent = press(m, KeyCode::Enter);
    let asked = sent.into_iter().find_map(|e| match e {
        crate::update::Effect::Job(crate::worker::Job::Reply { to, ticket, .. }) => {
            Some((to, ticket))
        }
        _ => None,
    });
    let (to, ticket) = asked.expect("sent");
    let held = agent_core::activity::Hold::Asking;
    let result = Err(crate::worker::SendError::Held(held));
    crate::update::update(m, crate::worker::Msg::Sent { to, ticket, result });
}

#[test]
fn a_request_that_couldnt_be_sent_goes_whole_once_s_is_about_something_else() {
    let branches = [
        ("cache-key", "main", 40, crate::fixtures::MERGED, PASS),
        ("cache-store", "cache-key", 41, READY, PASS),
        ("old", "main", 50, CLOSED, PASS),
        ("next", "old", 51, READY, PASS),
    ];
    let mut m = on_branches("cache-store", &branches, &[]);
    press(&mut m, KeyCode::Char('s'));
    refused(&mut m);
    crate::fixtures::point_at_branch(&mut m, "next");
    m.settle();
    press(&mut m, KeyCode::Char('s'));
    assert_eq!(
        written(&m),
        Some((
            Some("old was closed without being merged".to_string()),
            "Move next onto main.".to_string(),
        ))
    );
}

#[test]
fn a_reply_to_an_entry_starts_with_nothing_of_a_request_that_couldnt_be_sent() {
    let branches = [
        ("cache-key", "main", 40, crate::fixtures::MERGED, PASS),
        ("cache-store", "cache-key", 41, READY, PASS),
    ];
    let mut m = on_branches("cache-store", &branches, &[]);
    press(&mut m, KeyCode::Char('s'));
    refused(&mut m);
    let done = vec![crate::log::fixtures::said("Done.")];
    let activity = crate::log::fixtures::activity_of(done);
    m.set_activity(&name("auth-refresh-2"), Ok(Some(activity)));
    for key in ['2', '0', 'G', 's'] {
        press(&mut m, KeyCode::Char(key));
    }
    assert_eq!(
        written(&m),
        Some((Some("Done.".to_string()), String::new()))
    );
}

#[test]
fn the_mark_and_the_reasons_come_from_the_checks_once_they_are_read() {
    let mut m = on_branches("fix", &[("fix", "main", 42, READY, PASS)], &[]);
    let pr = m.selected_branch_pr().expect("listed").pr.clone();
    assert!(drawn(&mut m)[1].ends_with("#42✓"));
    crate::fixtures::read_checks(&mut m, &pr, sample_pull_checks());
    assert!(drawn(&mut m)[1].ends_with("#42!"));
    let page = page_of(&mut m, "fix", (140, 40)).join("\n");
    assert!(page.contains(" ! 1 check failing"), "{page}");
}

use crate::update::Effect;

fn tick(m: &mut Model) -> Vec<Effect> {
    let now = m.clock;
    crate::update::tick_at(m, now)
}

fn title(m: &mut Model) -> String {
    page_as_it_is(m, (160, 48)).remove(0)
}

fn pulls_change(m: &mut Model, change: impl Fn(&mut agent_core::pulls::BranchPullRequest)) {
    let root = crate::fixtures::root(m);
    let mut pulls = m.pulls.all_for_repo(&root).to_vec();
    pulls.iter_mut().for_each(change);
    let all: Vec<_> = pulls.iter().map(|pr| pr.head.branch.clone()).collect();
    crate::fixtures::answer_pulls(m, &root, all, pulls);
    m.settle();
}

const LOST_STACK: [Listed<'_>; 4] = [
    ("low", "main", 40, crate::fixtures::MERGED, None),
    ("one", "low", 41, READY, FAIL),
    ("two", "one", 42, DRAFT, None),
    ("three", "two", 43, READY, PEND),
];

#[test]
fn the_whole_stack_lists_what_is_wrong_with_each_branch_then_every_file() {
    let mut m = on_branches("three", &LOST_STACK, &["low"]);
    crate::fixtures::point_at_branch(&mut m, "two");
    press(&mut m, KeyCode::Char('S'));
    assert_eq!(
        page_as_it_is(&mut m, (160, 48)).last().map(String::as_str),
        Some("     checks running"),
        "the files aren't read yet"
    );
    let range = agent_core::revision::BranchRange {
        base: crate::fixtures::origin_main(),
        head: branch_name("three"),
    };
    crate::fixtures::read_range(
        &mut m,
        &name("auth-refresh-2"),
        agent_core::revision::DiffRange::Branch(range),
        ["src/key.rs", "src/forecast.rs"]
            .map(crate::fixtures::modified)
            .into(),
    );
    let wide = page_as_it_is(&mut m, (160, 48));
    assert!(
        wide[0].contains("[0] Whole stack · 3 branches vs main"),
        "{wide:?}"
    );
    assert_eq!(
        wide[1..],
        [
            " ┐ low  #40 merged",
            " │",
            " │ one  #41!",
            " │   low was merged into main and deleted.",
            " │   This branch has to move onto main.",
            " │   checks failing",
            " │",
            " │ two  (#42)",
            " │   draft",
            " │",
            "*└ three  #43~",
            "     checks running",
            "",
            " What all three changed together",
            "   src/key.rs       +2 −1",
            "   src/forecast.rs  +2 −1",
            " 2 files",
        ]
    );
    let small = page_as_it_is(&mut m, (80, 24));
    assert!(small[0].contains("[0] Whole stack"), "{small:?}");
    for row in [
        " │ one  #41!",
        " │   draft",
        "*└ three  #43~",
        "   src/key.rs       +2 −1",
    ] {
        assert!(small.iter().any(|r| r == row), "{row}: {small:?}");
    }
}

#[test]
fn the_whole_stack_has_a_row_for_a_branch_of_it_that_isnt_the_agents() {
    let branches = [
        ("one", "main", 41, READY, PASS),
        ("two", "one", 42, READY, PASS),
        ("three", "two", 43, READY, PASS),
    ];
    let mut m = on_branches("three", &branches, &["two"]);
    press(&mut m, KeyCode::Char('S'));
    let page = page_as_it_is(&mut m, (160, 48));
    assert!(page[0].contains("2 branches"), "{page:?}");
    assert_eq!(
        page[1..],
        [
            " ┐ one  #41✓",
            " │   checks passing",
            " │",
            " │ two  not fetched",
            " │",
            "*└ three  #43✓",
            "     two isn't fetched, so there is nothing to compare this with.",
            "     git fetch gets it.",
            "     checks passing",
        ]
    );
}

#[test]
fn s_shows_the_stack_of_the_branch_the_cursor_goes_to_until_it_leaves_that_stack() {
    let mut m = on_branches("forecast-cache", &SPLIT, &[]);
    for (branch, stack) in [
        ("cache-store", "Whole stack · 2 branches"),
        ("forecast-cache", "Whole stack · 3 branches"),
        ("auth-types", "Whole stack · 4 branches"),
    ] {
        crate::fixtures::point_at_branch(&mut m, branch);
        m.settle();
        if branch == "cache-store" {
            assert!(title(&mut m).contains("Branch · cache-store"));
            assert_eq!(hinted(&m, "S").as_deref(), Some("whole stack"));
            press(&mut m, KeyCode::Char('S'));
        }
        assert!(title(&mut m).contains(stack), "{branch}");
        assert_eq!(hinted(&m, "S").as_deref(), Some("branch"));
    }
    crate::fixtures::point_at_branch(&mut m, "fix-timezone");
    m.settle();
    assert!(title(&mut m).contains("Branch · fix-timezone"));
    assert_eq!(hinted(&m, "S"), None);
    press(&mut m, KeyCode::Char('S'));
    assert_eq!(status(&m), Some("no stack here"));

    crate::fixtures::point_at_branch(&mut m, "cache-store");
    m.settle();
    assert!(
        title(&mut m).contains("Branch · cache-store"),
        "it was left"
    );
    press(&mut m, KeyCode::Char('S'));
    press(&mut m, KeyCode::Char('S'));
    assert!(title(&mut m).contains("Branch · cache-store"));
}

#[test]
fn the_whole_stack_comes_back_after_a_branch_that_splits_right_away() {
    let branches = [
        ("a", "main", 1, READY, PASS),
        ("b", "a", 2, READY, PASS),
        ("c", "a", 3, READY, PASS),
    ];
    let mut m = on_branches("b", &branches, &[]);
    press(&mut m, KeyCode::Char('S'));
    for (branch, shown) in [
        ("b", "Whole stack · 2 branches"),
        ("a", "Branch · a"),
        ("c", "Whole stack · 2 branches"),
    ] {
        crate::fixtures::point_at_branch(&mut m, branch);
        m.settle();
        assert!(title(&mut m).contains(shown), "{branch}");
    }
}

#[test]
fn a_branch_on_a_deleted_one_says_when_the_next_one_down_isnt_here() {
    let branches = [
        ("low", "main", 40, READY, PASS),
        ("away", "low", 41, READY, PASS),
        ("gone", "away", 42, crate::fixtures::MERGED, None),
        ("top", "gone", 43, READY, PASS),
    ];
    let mut m = on_branches("top", &branches, &["away", "gone"]);
    press(&mut m, KeyCode::Char('S'));
    let page = page_as_it_is(&mut m, (160, 48));
    assert!(page[0].contains("Whole stack"), "{page:?}");
    let said = "     nothing to compare with, away not fetched";
    assert!(page.iter().any(|row| row == said), "{page:?}");
}

#[test]
fn a_stack_with_nothing_to_compare_it_with_says_why_it_isnt_shown() {
    let mut branches = LOST_STACK;
    branches[0].3 = READY;
    let mut m = on_branches("three", &branches, &["low"]);
    assert_eq!(hinted(&m, "S"), None);
    press(&mut m, KeyCode::Char('S'));
    assert_eq!(status(&m), Some("low not fetched"));
}

#[test]
fn a_branch_that_leaves_the_stack_leaves_its_page_and_two_make_a_stack() {
    let mut m = on_branches("forecast-cache", &SPLIT, &[]);
    press(&mut m, KeyCode::Char('S'));
    assert!(title(&mut m).contains("3 branches"));
    let onto_main = |number| {
        move |pr: &mut agent_core::pulls::BranchPullRequest| {
            if pr.pr.number == number {
                pr.base = Some(branch_name("main"));
            }
        }
    };
    pulls_change(&mut m, onto_main(41));
    assert!(title(&mut m).contains("2 branches"));
    pulls_change(&mut m, onto_main(42));
    assert!(title(&mut m).contains("Branch · forecast-cache"));
    assert_eq!(hinted(&m, "S"), None);
}

#[test]
fn enter_opens_the_files_of_the_whole_stack_and_esc_comes_back_to_it() {
    for fold in [false, true] {
        let mut m = on_branches("forecast-cache", &SPLIT, &[]);
        crate::fixtures::point_at_branch(&mut m, "cache-store");
        if fold {
            press(&mut m, KeyCode::Char('-'));
        }
        let spot = m.selected_branch_row();
        press(&mut m, KeyCode::Char('S'));
        let shown = title(&mut m);
        assert_eq!(hinted(&m, "⏎").as_deref(), Some("files"));
        let reads = |effects: &[Effect]| {
            effects.iter().any(|e| {
                matches!(e, Effect::ReadRangeChanges { range, .. }
                    if range.to_string() == "origin/main..cache-store")
            })
        };
        assert!(reads(&tick(&mut m)), "for the page");
        assert!(!reads(&press(&mut m, KeyCode::Enter)), "asked already");
        let drill = m.place().drill().expect("drilled");
        assert_eq!(m.drill_label(drill), "whole stack");
        press(&mut m, KeyCode::Esc);
        assert_eq!(title(&mut m), shown);
        assert_eq!(m.selected_branch_row(), spot);
    }
}

type FilesRead = Result<Vec<agent_core::changes::Change>, crate::cause::Cause>;

/// The reads of a range's files in `effects`, as what answers them.
fn range_asks(effects: Vec<Effect>) -> Vec<impl Fn(FilesRead) -> crate::worker::Msg> {
    let asks = effects.into_iter().filter_map(|e| match e {
        Effect::ReadRangeChanges {
            name, range, tips, ..
        } => Some(move |result: FilesRead| crate::worker::Msg::RangeChanges {
            name: name.clone(),
            range: range.clone(),
            tips: tips.clone(),
            result: result.map(|files| crate::fixtures::range_files(range.clone(), files)),
        }),
        _ => None,
    });
    asks.collect()
}

fn move_branch(m: &mut Model, branch: &str) {
    let root = crate::fixtures::root(m);
    let refs = m.repo_refs(&root).expect("read");
    let refs = agent_core::testing::edited_refs(refs, |b| {
        let mut local = b.local.iter_mut();
        let found = local.find(|b| b.name().as_str() == branch);
        *found.expect("listed") = agent_core::testing::local_branch(branch, "b2");
    });
    crate::fixtures::set_refs(m, &root, refs);
    m.settle();
}

#[test]
fn the_files_of_a_range_are_asked_for_once_until_that_is_answered() {
    let mut m = on_branches("forecast-cache", &SPLIT, &[]);
    press(&mut m, KeyCode::Char('S'));
    let asked = range_asks(tick(&mut m));
    assert_eq!(asked.len(), 1);
    assert_eq!(range_asks(tick(&mut m)).len(), 0);
    move_branch(&mut m, "forecast-cache");
    assert_eq!(range_asks(tick(&mut m)).len(), 0, "one at a time");
    let _ = crate::update::update(&mut m, asked[0](Ok(Vec::new())));
    assert_eq!(range_asks(tick(&mut m)).len(), 1, "it moved since");
}

#[test]
fn files_that_couldnt_be_read_are_asked_for_again_later_and_the_last_ones_stay() {
    let mut m = on_branches("forecast-cache", &SPLIT, &[]);
    press(&mut m, KeyCode::Char('S'));
    let asked = range_asks(tick(&mut m));
    let files = vec![crate::fixtures::modified("src/key.rs")];
    let _ = crate::update::update(&mut m, asked[0](Ok(files)));
    move_branch(&mut m, "forecast-cache");
    let mut asked = range_asks(tick(&mut m));
    for _ in 0..2 {
        assert_eq!(asked.len(), 1);
        let failed = crate::cause::Cause::message("git timed out".into());
        let _ = crate::update::update(&mut m, asked[0](Err(failed)));
        assert_eq!(range_asks(tick(&mut m)).len(), 0, "not at once");
        let later = m.clock.after(crate::document::ERROR_TTL);
        asked = range_asks(crate::update::tick_at(&mut m, later));
        let page = page_as_it_is(&mut m, (160, 48)).join("\n");
        assert!(page.contains("src/key.rs"), "{page}");
        assert!(page.contains("git timed out"), "{page}");
    }
    press(&mut m, KeyCode::Enter);
    assert_eq!(m.changes().len(), 1);
    for size in SIZES {
        m.settle();
        let rows = drawn_at(&mut m, size);
        assert!(rows[0].contains("key.rs"), "{rows:?}");
        assert_eq!(rows[1..], [" git: git timed out"]);
    }
}

#[test]
fn the_smallest_panel_says_on_its_border_that_its_files_couldnt_be_read_again() {
    let mut m = on_branches("forecast-cache", &SPLIT, &[]);
    let files = ["src/key.rs", "src/store.rs"].map(crate::fixtures::modified);
    crate::fixtures::point_at_branch(&mut m, "auth-login");
    m.settle();
    drill(&mut m, false, files.into());
    move_branch(&mut m, "auth-login");
    let asked = range_asks(tick(&mut m));
    let failed = crate::cause::Cause::message("git timed out".into());
    let _ = crate::update::update(&mut m, asked[0](Err(failed)));
    let foot = foot_of_changes(&mut m, (120, 10));
    assert_eq!(m.areas.changes_panel.height, 3);
    assert!(foot.starts_with("╰ git: git timed out ─"), "{foot}");
}

fn row_of_changes(m: &mut Model, size: (u16, u16), row: impl Fn(Rect) -> u16) -> String {
    let terminal = render(m, size);
    let area = m.areas.changes_panel;
    let buffer = terminal.backend().buffer();
    let cells = (area.left()..area.right()).map(|x| buffer[(x, row(area))].symbol());
    cells.collect()
}

fn top_of_changes(m: &mut Model, size: (u16, u16)) -> String {
    row_of_changes(m, size, Rect::top)
}

fn foot_of_changes(m: &mut Model, size: (u16, u16)) -> String {
    row_of_changes(m, size, |area| area.bottom() - 1)
}

#[test]
fn a_total_says_as_much_as_there_is_room_for() {
    let of = |files, added, removed| DiffStat {
        files,
        added,
        removed,
    };
    let cases: [(DiffStat, &[&str]); 8] = [
        (
            of(128, 10_000, 10_000),
            &[
                "128 files, 10000 added, 10000 removed",
                "+10000 −10000",
                "+10k −10k",
                "",
            ],
        ),
        (
            of(3, 12_499, 1500),
            &[
                "3 files, 12499 added, 1500 removed",
                "+12499 −1500",
                "+12k −2k",
                "3 files",
                "",
            ],
        ),
        (
            of(3, 37, 7),
            &["3 files, 37 added, 7 removed", "+37 −7", ""],
        ),
        (
            of(1, 999_499, 999_500),
            &[
                "1 file, 999499 added, 999500 removed",
                "+999499 −999500",
                "+999k −1M",
                "1 file",
                "",
            ],
        ),
        (of(1, 37, 0), &["1 file, 37 added", "+37", ""]),
        (of(1, 0, 7), &["1 file, 7 removed", "−7", ""]),
        (of(1, 0, 0), &["1 file", ""]),
        (of(2, 0, 0), &["2 files", ""]),
    ];
    for (total, steps) in cases {
        for pair in steps.windows(2) {
            let said = |room| text(&Line::from(total_spans(total, room)));
            assert_eq!(said(pair[0].width()), pair[0]);
            assert_eq!(said(pair[0].width() - 1), pair[1]);
        }
    }
}

/// `files` as what `asked` had, though its head was moved onto main.
fn read_from_main(m: &mut Model, asked: DiffRange, files: Vec<agent_core::changes::Change>) {
    let DiffRange::Branch(range) = &asked else {
        panic!("a branch");
    };
    let used = DiffRange::Branch(BranchRange {
        base: crate::fixtures::origin_main(),
        head: range.head.clone(),
    });
    let files = crate::fixtures::range_files(used, files);
    crate::fixtures::read_range_as(m, &name("auth-refresh-2"), asked, files);
}

fn drill(m: &mut Model, whole: bool, files: Vec<agent_core::changes::Change>) {
    if whole {
        press(m, KeyCode::Char('S'));
    }
    press(m, KeyCode::Enter);
    let (_, range) = m
        .place()
        .drill()
        .expect("drilled")
        .diff_range()
        .expect("a range");
    crate::fixtures::read_range(m, &name("auth-refresh-2"), range, files);
    m.settle();
}

#[test]
fn every_list_of_files_totals_them_on_its_bottom_border() {
    let big = |path| {
        agent_core::changes::Change::tracked(
            path,
            Lines::Counted {
                added: 10_000,
                removed: 10_000,
            },
            agent_core::changes::TrackedState::Committed,
        )
    };
    let one = crate::fixtures::modified("src/key.rs");
    for (files, wide, narrow, of) in [
        (
            vec![big("src/key.rs"), big("src/store.rs")],
            "2 files, 20000 added, 20000 removed",
            "+20000 −20000",
            2,
        ),
        (vec![one], "1 file, 2 added, 1 removed", "+2 −1", 1),
        (Vec::new(), "", "", 0),
    ] {
        for list in ["uncommitted", "head", "branch", "stack"] {
            let mut m = on_branches("forecast-cache", &SPLIT, &[]);
            let mut facts = crate::fixtures::unchanged();
            facts.compared = Compared::Branch {
                branch: branch_name("forecast-cache"),
                base: crate::fixtures::origin_main(),
            };
            facts.pending.clone_from(&files);
            facts.changed.clone_from(&files);
            m.set_test_facts(&name("auth-refresh-2"), Ok(facts));
            match list {
                "uncommitted" => {
                    m.show_tab(ChangesTab::Files);
                    m.enter_changes();
                }
                "head" => drop(press(&mut m, KeyCode::Enter)),
                _ => {
                    crate::fixtures::point_at_branch(&mut m, "auth-login");
                    m.settle();
                    drill(&mut m, list == "stack", files.clone());
                }
            }
            let place = if of == 0 {
                "0 of 0".to_string()
            } else {
                format!("1 of {of}")
            };
            for (size, says) in [((200, 50), wide), ((80, 24), narrow)] {
                let foot = foot_of_changes(&mut m, size);
                let foot = foot.trim_matches(['╰', '─', '╯', ' ']);
                let (said, at) = foot.split_once(" ─").unwrap_or(("", foot));
                assert_eq!(said, says, "{list} {size:?}");
                assert_eq!(at.trim_matches(['─', ' ']), place, "{list} {size:?}");
            }
        }
    }
}

#[test]
fn an_agents_row_has_its_own_pull_request_and_how_many_others_need_work() {
    let mut finished = SPLIT;
    finished[1].3 = crate::fixtures::MERGED;
    let mut without = SPLIT;
    without[4] = ("forecast-cache", "", 0, READY, None);
    let mut failing = SPLIT;
    failing[2].4 = FAIL;
    failing[4].4 = FAIL;
    let closed = [
        ("low", "main", 1, CLOSED, FAIL),
        ("top", "low", 2, READY, PASS),
    ];
    let on_none = [("a", "", 0, READY, None), ("b", "a", 2, READY, FAIL)];
    let mut has_to_move = SPLIT;
    has_to_move[0].3 = crate::fixtures::MERGED;
    let away = [
        ("b", "elsewhere", 2, crate::fixtures::MERGED, None),
        ("c", "b", 3, READY, PASS),
    ];
    let cases: [(&str, &[Listed<'_>], &str); 11] = [
        ("fix-timezone", &SPLIT, "#37✓"),
        ("auth-types", &has_to_move, "#50✓ 1!"),
        ("c", &away, "#3✓"),
        ("forecast-cache", &SPLIT, "#42~ 1!"),
        ("forecast-cache", &failing, "#42! 2!"),
        ("cache-store", &SPLIT, "#41!"),
        ("forecast-cache", &finished, "#42~ 1!"),
        ("cache-store", &finished, "#41 2!"),
        ("forecast-cache", &without, ""),
        ("top", &closed, "#2✓"),
        ("a", &on_none, "1!"),
    ];
    let badge = |m: &Model| {
        let entry = m.selected_entry().expect("an agent");
        text(&Line::from(pr_badge_spans(m, entry)))
    };
    for (head, branches, says) in cases {
        let mut m = on_branches(head, branches, &[]);
        assert_eq!(badge(&m), says, "{head}");
        let row = format!("{says}  ");
        let list = texts(&laid(&mut m, (200, 50)).list.lines);
        assert!(list.iter().any(|line| line.contains(&row)), "{list:?}");
        m.pulls.set_enabled(false);
        m.settle();
        assert_eq!(badge(&m), "", "{head}");
    }
    let mut m = on_branches("forecast-cache", &SPLIT, &[]);
    let narrow = lay_out(&m, Rect::new(0, 0, 18, 30)).expect("lays out");
    let rows = texts(&narrow.list.lines);
    assert!(rows.iter().all(|line| line.width() <= 16), "{rows:?}");
    assert!(rows.iter().any(|line| line.contains("auth-")), "{rows:?}");
    assert!(!rows.iter().any(|line| line.contains("#42")), "{rows:?}");
    let mut facts = crate::fixtures::unchanged();
    facts.compared = Compared::Detached {
        sha: "abc1234".into(),
        base: crate::fixtures::origin_main(),
    };
    m.set_test_facts(&name("auth-refresh-2"), Ok(facts));
    m.settle();
    assert_eq!(badge(&m), "", "no branch is checked out");

    let mut m = crate::fixtures::on_branches();
    m.pulls.set_enabled(true);
    m.set_cursor(Cursor::Entry(name("auth")));
    let root = crate::fixtures::root(&m);
    let pr = crate::fixtures::open_pull_request(7, "fix-login", false, "Fix");
    let heads = [pr.head.branch.clone()];
    crate::fixtures::answer_pulls(&mut m, &root, heads, vec![pr]);
    m.settle();
    assert_eq!(badge(&m), "#7", "the refs aren't read");
    let list = texts(&laid(&mut m, (200, 50)).list.lines);
    assert!(list.iter().any(|line| line.ends_with("#7")), "{list:?}");
}

#[test]
fn a_branch_that_cant_be_compared_needs_work_without_a_pull_request() {
    let branches = [("a", "", 0, READY, None), ("b", "a", 2, READY, PASS)];
    let mut m = on_branches("b", &branches, &[]);
    let refs = crate::fixtures::refs(["a", "b"]);
    let refs = agent_core::testing::edited_refs(&refs, |b| b.on_origin.clear());
    let root = crate::fixtures::root(&m);
    crate::fixtures::set_refs(&mut m, &root, refs);
    m.settle();
    let badge = pr_badge_spans(&m, m.selected_entry().expect("an agent"));
    assert_eq!(text(&Line::from(badge)), "#2✓ 1!");
    press(&mut m, KeyCode::Char('-'));
    let rows = drawn(&mut m);
    assert!(rows.iter().any(|row| row.ends_with(" 1!")), "{rows:?}");
}

#[test]
fn commits_say_which_branch_they_are_of() {
    let mut m = on_branches("forecast-cache", &SPLIT, &["auth-login"]);
    for branch in ["forecast-cache", "cache-store", "fix-timezone"] {
        m.show_tab(ChangesTab::Branches);
        crate::fixtures::point_at_branch(&mut m, branch);
        m.show_tab(ChangesTab::Commits);
        for size in SIZES {
            let foot = foot_of_changes(&mut m, size);
            assert!(foot.starts_with(&format!("╰ {branch} ─")), "{foot}");
        }
    }
    let of = |of: &str| ChangesTitle::Commits {
        of: Some(of.into()),
    };
    let foot = |room| text(&Line::from(changes_foot(&of("forecast-cache"), room)));
    assert_eq!(
        [foot(14), foot(9), foot(0)],
        ["forecast-cache", "forecast…", ""]
    );
}

#[test]
fn a_drilled_branch_says_what_it_is_compared_with_where_there_is_room() {
    for (whole, wide, narrow) in [
        (
            false,
            "[3] ← auth-login vs auth-types ",
            "[3] ← auth-login ─",
        ),
        (
            true,
            "[3] ← whole stack vs main ",
            "[3] ← whole stack vs main ",
        ),
    ] {
        let mut m = on_branches("forecast-cache", &SPLIT, &[]);
        crate::fixtures::point_at_branch(&mut m, "auth-login");
        m.settle();
        drill(&mut m, whole, vec![crate::fixtures::modified("src/key.rs")]);
        for (size, says) in [((120, 48), wide), ((80, 24), narrow)] {
            let top = top_of_changes(&mut m, size);
            assert!(top.contains(says), "{top}");
        }
    }
}

#[test]
fn a_title_names_the_base_the_files_were_read_against_and_none_before() {
    let branches = [
        ("low", "main", 40, KEPT, PASS),
        ("one", "low", 41, READY, PASS),
        ("two", "one", 42, READY, PASS),
    ];
    for (whole, label) in [(false, "← one"), (true, "← whole stack")] {
        let mut m = on_branches("two", &branches, &[]);
        crate::fixtures::point_at_branch(&mut m, "one");
        m.settle();
        if whole {
            press(&mut m, KeyCode::Char('S'));
            assert!(title(&mut m).contains("Whole stack · 2 branches ─"));
        }
        press(&mut m, KeyCode::Enter);
        let top = |m: &mut Model| top_of_changes(m, (120, 48));
        assert!(top(&mut m).contains(&format!("{label} ─")));

        let (_, asked) = m
            .place()
            .drill()
            .and_then(ChangesDrill::diff_range)
            .expect("a range");
        let files = vec![crate::fixtures::modified("src/key.rs")];
        read_from_main(&mut m, asked, files);
        m.settle();
        let against_main = format!("{label} vs main ");
        assert!(top(&mut m).contains(&against_main));

        move_branch(&mut m, if whole { "two" } else { "one" });
        let asked = range_asks(tick(&mut m));
        assert!(
            top(&mut m).contains(&against_main),
            "while it is read again"
        );
        let failed = crate::cause::Cause::message("git timed out".into());
        let _ = crate::update::update(&mut m, asked[0](Err(failed)));
        assert!(top(&mut m).contains(&against_main), "the last files stay");
        press(&mut m, KeyCode::Esc);
        if whole {
            assert!(title(&mut m).contains("Whole stack · 2 branches vs main ─"));
        }
    }
}

#[test]
fn a_drilled_commit_has_its_subject_in_the_title() {
    let mut m = on_branches("forecast-cache", &SPLIT, &[]);
    m.show_tab(ChangesTab::Commits);
    m.enter_changes();
    let subject = "Write the file in one rename";
    crate::fixtures::read_commits(&mut m, vec![commit("1634607", subject)]);
    m.drill_into_selected();
    for (size, says) in [
        ((200, 50), "[3] ← 1634607 Write the file in one rename ─"),
        ((80, 24), "[3] ← 1634607 Write the"),
    ] {
        let top = top_of_changes(&mut m, size);
        assert!(top.contains(says), "{top}");
    }
}

/// Drills into the files of `forecast-cache` or its whole stack, on
/// the folder that holds both.
fn on_a_drilled_folder(whole: bool) -> Model {
    let mut m = on_branches("fix-timezone", &SPLIT, &[]);
    crate::fixtures::point_at_branch(&mut m, "forecast-cache");
    m.changes_view = crate::tree::ChangesView::Tree;
    m.settle();
    let files = ["src/key.rs", "src/store.rs"].map(crate::fixtures::modified);
    drill(&mut m, whole, files.into());
    m
}

#[test]
fn a_folder_of_a_range_shows_its_files_and_then_their_diffs() {
    use crate::document::{Doc, Key, LOADING_AFTER, REST, assemble};
    use agent_core::changes::FileDiff;

    for whole in [false, true] {
        let mut m = on_a_drilled_folder(whole);
        let listed = page_as_it_is(&mut m, (140, 48));
        assert!(listed[0].contains("[0] src/ 2 files +4 −2"), "{listed:?}");
        assert_eq!(listed.len(), 3, "{listed:?}");
        assert!(listed[1].contains("key.rs"), "{listed:?}");
        assert_eq!(
            crate::update::commit_rev(&m),
            Some(crate::review::Rev::Branch(branch_name("forecast-cache")))
        );

        let rested = m.clock.after(REST);
        let reads = crate::update::tick_at(&mut m, rested);
        let key = reads.into_iter().find_map(|e| match e {
            Effect::ReadDocument { key, .. } => Some(key),
            _ => None,
        });
        let Some(Key::Folder(folder)) = &key else {
            panic!("{key:?}");
        };
        let late = m.clock.after(LOADING_AFTER);
        let _ = crate::update::tick_at(&mut m, late);
        let waiting = screen(&render(&mut m, (140, 48))).join("\n");
        assert!(waiting.contains("loading"), "{waiting}");

        let docs = assemble(&folder.files, Vec::new(), |change| {
            if change.path.ends_with("key.rs") {
                Err(Cause::message("git timed out".into()))
            } else {
                Ok(FileDiff::Text {
                    lines: vec!["@@ -1 +1 @@".into(), "+stored".into()],
                    more: 0,
                })
            }
        });
        let (key, result) = (key.expect("asked"), Ok(Doc::Folder(docs)));
        let _ = crate::update::update(&mut m, crate::worker::Msg::Document { key, result });
        m.settle();
        let read = page_as_it_is(&mut m, (140, 48)).join("\n");
        for said in ["git timed out", "+stored"] {
            assert!(read.contains(said), "{said}: {read}");
        }
    }
}

#[test]
fn o_opens_the_stacks_page_only_while_it_shows_and_the_forge_has_one() {
    let opened = |m: &mut Model| {
        let effects = press(m, KeyCode::Char('o'));
        effects.into_iter().find_map(|e| match e {
            Effect::OpenUrl(url) => Some(url.to_string()),
            _ => None,
        })
    };
    let pull = "https://github.com/acme/api/pull/42";
    let stack = "https://github.com/acme/api/stack/7";
    for (stacked, page, hint) in [
        (vec![], pull, "open PR"),
        (vec![39, 41, 42], stack, "open stack"),
        (vec![39, 41], pull, "open PR"),
    ] {
        let mut m = on_branches("forecast-cache", &SPLIT, &[]);
        pulls_change(&mut m, |pr| {
            pr.stack = stacked
                .contains(&pr.pr.number)
                .then(|| crate::fixtures::link(stack));
        });
        assert_eq!(opened(&mut m).as_deref(), Some(pull), "the branch shows");
        press(&mut m, KeyCode::Char('S'));
        for to in ['3', '0'] {
            press(&mut m, KeyCode::Char(to));
            assert_eq!(hinted(&m, "o").as_deref(), Some(hint), "{stacked:?}");
            assert_eq!(opened(&mut m).as_deref(), Some(page), "{stacked:?}");
        }
    }
}

#[test]
fn the_checks_of_every_branch_in_the_stack_are_read_for_its_page() {
    let mut m = on_branches("forecast-cache", &SPLIT, &[]);
    press(&mut m, KeyCode::Char('S'));
    m.pull_checks = crate::pull_checks::PullChecksReads::default();
    let mut asked = Vec::new();
    for _ in 0..3 {
        let rested = m.clock.after(crate::document::REST);
        for effect in crate::update::tick_at(&mut m, rested) {
            let Effect::ReadPullChecks { pr, listed, .. } = effect else {
                continue;
            };
            asked.push(pr.number);
            let result = Ok(sample_pull_checks());
            let answer = crate::worker::Msg::PullChecks { pr, listed, result };
            crate::update::update(&mut m, answer);
        }
    }
    assert_eq!(asked, [39, 41, 42]);
}

#[test]
fn commits_are_the_selected_branchs_while_the_whole_stack_shows() {
    let mut m = on_branches("forecast-cache", &SPLIT, &[]);
    crate::fixtures::point_at_branch(&mut m, "cache-store");
    let log = |m: &Model| m.branch_log_key(m.selected_entry()?).map(|(key, _)| key);
    let of_branch = log(&m);
    assert!(of_branch.is_some());
    press(&mut m, KeyCode::Char('S'));
    assert!(title(&mut m).contains("Whole stack"));
    assert_eq!(log(&m), of_branch);
}

#[test]
fn a_long_list_of_finished_branches_scrolls() {
    let names: Vec<String> = (10..60).map(|i| format!("done-{i}")).collect();
    let mut branches = vec![("fix", "main", 99, READY, PASS)];
    let finished = names.iter().zip(1..);
    branches.extend(
        finished.map(|(name, n)| (name.as_str(), "main", n, crate::fixtures::MERGED, PASS)),
    );
    let mut m = on_branches("fix", &branches, &[]);
    press(&mut m, KeyCode::Char('G'));
    m.settle();
    render(&mut m, (120, 40));
    let area = m.areas.terminal;
    let wheel = crossterm::event::MouseEventKind::ScrollDown;
    for _ in 0..50 {
        click(&mut m, area.x + 2, area.y + 2, wheel);
    }
    let screen = render(&mut m, (120, 40)).backend().to_string();
    assert!(screen.contains("done-10"), "{screen}");
    assert!(!m.main_focused());
}

#[test]
fn what_a_branch_with_nothing_to_compare_with_lists_is_scrolled_copied_and_quoted() {
    use crate::update::Effect;

    let branches = [
        ("low", "main", 41, READY, None),
        ("high", "low", 42, READY, FAIL),
        ("fix", "main", 37, READY, PASS),
    ];
    let mut m = on_branches("fix", &branches, &["low"]);
    crate::fixtures::point_at_branch(&mut m, "high");
    m.settle();
    let pr = m.selected_branch_pr().expect("listed").pr.clone();
    crate::fixtures::read_checks(&mut m, &pr, sample_pull_checks());
    render(&mut m, (100, 16));
    press(&mut m, KeyCode::Char('0'));
    let copied = |m: &mut Model| {
        let copied = press(m, KeyCode::Char('y'));
        copied.into_iter().find_map(|e| match e {
            Effect::Copy(text) => Some(text),
            _ => None,
        })
    };
    let link = "https://github.com/acme/api/pull/42";
    assert_eq!(copied(&mut m).as_deref(), Some(link));
    press(&mut m, KeyCode::Char('j'));
    assert_eq!(copied(&mut m).as_deref(), Some("https://ci.example/1"));
    assert_eq!(offered(&m).as_deref(), Some("reply"));
    press(&mut m, KeyCode::Char('s'));
    let quote = "CI `unit-tests` (fail): 2 failed".to_string();
    assert_eq!(written(&m), Some((Some(quote), String::new())));
    press(&mut m, KeyCode::Esc);
    press(&mut m, KeyCode::Char('G'));
    let screen = render(&mut m, (100, 16)).backend().to_string();
    assert!(screen.contains("▌  Fix edge case"), "{screen}");
}

#[test]
fn a_picture_of_wide_names_has_what_became_of_one_under_it_and_fits() {
    let branches = [
        ("鍵", "main", 39, READY, PASS),
        ("保存-store", "鍵", 41, crate::fixtures::MERGED, PASS),
        ("天気予報-cache", "保存-store", 42, READY, PASS),
    ];
    for (size, whole) in [((140, 40), true), ((60, 24), false)] {
        let mut m = on_branches("天気予報-cache", &branches, &[]);
        let page = page_of(&mut m, "天気予報-cache", size);
        let at = page
            .iter()
            .position(|r| r.contains(" ─── "))
            .expect("drawn");
        let column = |row: &str, c| row.chars().position(|x| x == c);
        assert_eq!(
            column(&page[at], '保'),
            column(&page[at + 1], 'm'),
            "{page:#?}"
        );
        assert_eq!(page[at].contains(" main ─── "), whole, "{page:#?}");
        let shows_end = page[at].ends_with("-cache") || page[at].ends_with('…');
        assert!(shows_end, "{page:#?}");
    }
}

#[test]
fn s_asks_in_the_page_of_a_branch_too_but_not_while_agents_are_marked() {
    let branches = [
        ("cache-key", "main", 40, crate::fixtures::MERGED, PASS),
        ("cache-store", "cache-key", 41, READY, PASS),
    ];
    let mut m = on_branches("cache-store", &branches, &[]);
    page_of(&mut m, "cache-store", (140, 40));
    press(&mut m, KeyCode::Char('0'));
    assert!(m.main_focused());
    assert_eq!(offered(&m).as_deref(), Some(MOVE));
    m.track(&name("auth-refresh-2")).mark = crate::marks::Mark::Marked;
    assert_eq!(offered(&m).as_deref(), Some("send to 1"));
    press(&mut m, KeyCode::Char('s'));
    assert!(matches!(m.overlay, Overlay::Broadcast(_)));
}

#[test]
fn a_picture_keeps_both_names_on_a_small_screen() {
    let long = "forecast-cache-for-ten-minutes-by-place-and-hour";
    let branches = [
        ("cache-key-by-place", "main", 39, READY, PASS),
        (
            "cache-store-on-disk-with-a-rename",
            "cache-key-by-place",
            41,
            GONE,
            PASS,
        ),
        (long, "cache-store-on-disk-with-a-rename", 42, READY, PASS),
    ];
    let mut m = on_branches(long, &branches, &[]);
    let page = page_of(&mut m, long, (80, 24));
    let at = page
        .iter()
        .position(|r| r.contains(" ─── "))
        .expect("drawn");
    let arm = page[at].find(" ─── ").expect("drawn");
    assert!(page[at].starts_with(" cache-store-"), "{page:#?}");
    assert!(page[at][arm..].contains("─── forecast-"), "{page:#?}");
    assert_eq!(page[at + 1], " closed, deleted");
    assert!(page.join(" ").contains("closed and deleted"), "{page:#?}");
    let screen = render(&mut m, (80, 24)).backend().to_string();
    assert!(screen.contains("s ask agent to move it"), "{screen}");
}

#[test]
fn the_finished_row_lists_the_finished_branches_in_0() {
    let branches = [
        ("cache-key", "main", 40, READY, PASS),
        ("retry-api", "main", 31, crate::fixtures::MERGED, PASS),
        ("old-parser", "main", 29, CLOSED, PASS),
    ];
    let mut m = on_branches("cache-key", &branches, &[]);
    press(&mut m, KeyCode::Char('G'));
    m.settle();
    assert!(matches!(
        m.hover(),
        Some(crate::document::Hover::Finished(_))
    ));
    let screen = render(&mut m, (120, 40)).backend().to_string();
    assert!(screen.contains("[0] 2 finished"), "{screen}");
    let row = |name: &str| screen.lines().find(|l| l.contains(name)).expect("listed");
    assert!(row("  retry-api").contains("#31 merged"), "{screen}");
    assert!(row("  old-parser").contains("#29 closed"), "{screen}");
}

#[test]
fn branches_on_one_that_isnt_the_agents_fold_into_its_dim_row() {
    let branches = ["a", "b", "c"].map(|b| (b, "develop", 41, READY, PASS));
    let mut m = on_branches("b", &branches, &[]);
    press(&mut m, KeyCode::Char('-'));
    assert_eq!(
        drawn(&mut m),
        ["   main", "▌  └─▸ develop +3             3!"]
    );
    let laid = laid(&mut m, (120, 48));
    let lines = &panel_3(&laid).panel.lines;
    let named = lines[1].spans.iter().find(|s| s.content == "develop");
    let bold_dim = dim().add_modifier(Modifier::BOLD);
    assert_eq!(named.map(|s| s.style), Some(bold_dim));
    let sit = crate::keymap::Situation::of(&m);
    let hints = crate::keymap::footer(&sit, &crate::keymap::Spelling::default());
    assert!(hints.iter().any(|h| h.keys == "⏎" && h.label == "expand"));
    press(&mut m, KeyCode::Enter);
    assert_eq!(drawn(&mut m).len(), 5);
}

#[test]
fn a_name_keeps_some_of_its_row_however_deep_the_splits_go() {
    let names: Vec<String> = (10..18).map(|i| format!("step-{i}")).collect();
    let sides: Vec<String> = (10..18).map(|i| format!("side-{i}")).collect();
    let mut branches: Vec<Listed<'_>> = Vec::new();
    for (i, (name, side)) in names.iter().zip(&sides).enumerate() {
        let base = i.checked_sub(1).map_or("main", |under| &names[under]);
        branches.push((name, base, 50, READY, PASS));
        branches.push((side, base, 70, READY, PASS));
    }
    let mut m = on_branches("step-17", &branches, &[]);
    let rows = drawn_at(&mut m, (80, 24));
    let row = rows.iter().find(|row| row.starts_with('▌')).expect("a row");
    assert!(row.contains("step-"), "{rows:?}");
}

#[test]
fn changes_panel_on_no_repo_shows_no_repo_at_three_rows() {
    let mut m = fleet_beside(2, &["one-off"]);
    m.show_view(Tab::Overview);
    m.set_cursor(Cursor::Entry(name("one-off")));
    let laid = laid(&mut m, (80, 24));
    let ChangesPanel { panel, title, .. } = panel_3(&laid);
    assert!(matches!(title, ChangesTitle::NoRepo));
    assert_eq!(panel.area.height, 3);
    assert_eq!(texts(&panel.lines), [" no repo"]);
}

#[test]
fn activity_tabs_toggle_between_activity_and_commands() {
    use crate::document::Hover;
    use crate::fixtures::{listed, run_commands};
    use crate::model::{ActivityTab, Origin};
    use std::time::Duration;

    assert_eq!(
        text(&Line::from(activity_tabs(
            ActivityTab::Activity,
            bold(),
            40
        ))),
        "[2] Activity · Commands"
    );
    assert_eq!(
        text(&Line::from(activity_tabs(
            ActivityTab::Commands,
            bold(),
            18
        ))),
        "[2] Commands"
    );

    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    press(&mut m, KeyCode::Char('2'));
    assert!(matches!(m.panel, Focused::Agent { .. }));
    assert_eq!(m.activity_tab(), ActivityTab::Activity);

    // Toggle to Commands when there are no background commands.
    press(&mut m, KeyCode::Char(']'));
    assert_eq!(m.activity_tab(), ActivityTab::Commands);
    let laid_empty = laid(&mut m, (120, 40));
    assert_eq!(
        texts(&panel_2(&laid_empty).panel.lines),
        [" no background commands"]
    );
    assert_eq!(panel_2(&laid_empty).count, Count::EMPTY);
    assert_eq!(m.hover(), None);

    // Rendering + clamping keeps focus in [2] so '[' toggles back.
    render(&mut m, (120, 40));
    assert!(matches!(m.panel, Focused::Agent { .. }));
    press(&mut m, KeyCode::Char('['));
    assert_eq!(m.activity_tab(), ActivityTab::Activity);

    // Add background commands and toggle to Commands tab.
    run_commands(
        &mut m,
        "obs-layout-4",
        &[
            listed("cmd-1", "cargo test"),
            listed("cmd-2", "npm run dev"),
        ],
        Duration::from_mins(2),
    );

    press(&mut m, KeyCode::Char(']'));
    assert_eq!(m.activity_tab(), ActivityTab::Commands);
    let laid_cmds = laid(&mut m, (120, 40));
    let lines = texts(&panel_2(&laid_cmds).panel.lines);
    assert_eq!(lines.len(), 2, "only commands listed: {lines:?}");
    assert!(lines[0].contains("cargo test"), "{lines:?}");
    assert!(lines[1].contains("npm run dev"), "{lines:?}");
    assert_eq!(panel_2(&laid_cmds).count, Count::of(1, 2));
    assert!(matches!(
        m.hover(),
        Some(Hover::Command(ref n, ref id))
            if n == &name("obs-layout-4") && id.as_str() == "cmd-1"
    ));

    press(&mut m, KeyCode::Char('j'));
    assert!(matches!(
        m.hover(),
        Some(Hover::Command(ref n, ref id))
            if n == &name("obs-layout-4") && id.as_str() == "cmd-2"
    ));

    press(&mut m, KeyCode::Enter);
    assert!(matches!(
        m.panel,
        Focused::Main(Origin::Activity { .. }, None)
    ));
    press(&mut m, KeyCode::Esc);
    assert!(matches!(m.panel, Focused::Agent { .. }));
}

#[test]
fn changes_tabs_title_collapses_when_narrow_and_omits_tabs_for_no_repo() {
    for (title, width, says) in [
        (ChangesTitle::Branches, 40, "[3] Files · Branches · Commits"),
        (ChangesTitle::Commits { of: None }, 24, "[3] Commits"),
        (ChangesTitle::NoRepo, 40, "[3] Files"),
    ] {
        let spans = changes_title_spans(&title, bold(), width);
        assert_eq!(text(&Line::from(spans)), says);
    }
}

#[test]
fn changes_tabs_toggle_commits_preview_preserves_branch_and_gates_o() {
    use crate::document::Hover;
    use crate::model::Origin;
    use crate::update::Effect;

    let mut m = stacked_branch_model();
    m.show_tab(ChangesTab::Branches);
    press(&mut m, KeyCode::Char('3'));
    // Select the last branch row (stack-tip, index 2) before switching to Commits.
    press(&mut m, KeyCode::Char('G'));
    assert_eq!(crate::fixtures::on_changes_row(&m), Some(2));

    // Switch to Commits tab with ']'; emits ReadDocument for the selected range log.
    let switch_effects = press(&mut m, KeyCode::Char(']'));
    assert_eq!(m.place().tab(), ChangesTab::Commits);
    assert_eq!(m.panel, Focused::Changes);
    assert!(
        switch_effects
            .iter()
            .any(|e| matches!(e, Effect::ReadDocument { .. })),
        "switching to Commits should request branch log"
    );

    // While loading, panel shows "reading commits…".
    let laid_loading = laid(&mut m, (120, 45));
    assert_eq!(
        texts(&panel_3(&laid_loading).panel.lines),
        [" reading commits…"]
    );
    assert_eq!(panel_3(&laid_loading).count, Count::EMPTY);

    // Deliver two commits for the selected branch.
    let commits = [
        commit("abc1234", "First commit subject"),
        commit("def5678", "Second commit subject"),
    ];
    crate::fixtures::read_commits(&mut m, commits.into());

    let laid_commits = laid(&mut m, (120, 45));
    let lines = texts(&panel_3(&laid_commits).panel.lines);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(
        lines[0].contains("▌abc1234  First commit subject"),
        "{lines:?}"
    );
    assert!(
        lines[1].contains(" def5678  Second commit subject"),
        "{lines:?}"
    );
    assert_eq!(panel_3(&laid_commits).count, Count::of(1, 2));
    assert!(matches!(
        m.hover(),
        Some(Hover::Commit(ref c)) if c.commit == commit("abc1234", "First commit subject")
    ));

    // 'o' is gated off on Commits tab (not offered in keymap and does nothing).
    let sit = crate::keymap::Situation::of(&m);
    let footer_keys: Vec<String> = crate::keymap::footer(&sit, &crate::keymap::Spelling::default())
        .into_iter()
        .map(|h| h.keys)
        .collect();
    assert!(!footer_keys.iter().any(|k| k == "o"), "{footer_keys:?}");
    let o_effects = press(&mut m, KeyCode::Char('o'));
    assert!(
        !o_effects.iter().any(|e| matches!(e, Effect::OpenUrl(_))),
        "o must not open a PR on Commits tab"
    );

    // Moving 'j' updates Hover::Commit to the second commit.
    press(&mut m, KeyCode::Char('j'));
    assert_eq!(crate::fixtures::on_changes_row(&m), Some(1));
    assert!(matches!(
        m.hover(),
        Some(Hover::Commit(ref c)) if c.commit.sha == sha("def5678")
    ));

    // 'y' copies the selected commit's sha.
    let y_effects = press(&mut m, KeyCode::Char('y'));
    assert!(
        y_effects
            .iter()
            .any(|e| matches!(e, Effect::Copy(s) if s == sha("def5678").as_str())),
        "y should copy selected commit sha"
    );

    // `0` enters [0] on the commit diff, Esc returns to [3] Commits at row 1.
    press(&mut m, KeyCode::Char('0'));
    assert_eq!(m.panel, Focused::Main(Origin::Changes, None));
    assert_eq!(m.changes_row(), Some(1));
    press(&mut m, KeyCode::Esc);
    assert_eq!(crate::fixtures::on_changes_row(&m), Some(1));

    // Switching back to Branches preserves the previously selected branch (row 2).
    press(&mut m, KeyCode::Char('['));
    assert_eq!(m.place().tab(), ChangesTab::Branches);
    assert_eq!(crate::fixtures::on_changes_row(&m), Some(2));
}
