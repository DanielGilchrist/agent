use std::time::Duration;

use super::detail::page;

fn text_of(line: &Line<'_>) -> String {
    text(line)
}
use super::*;
use crate::fixtures::{listed, run_commands};

const FOUR_MINUTES: Duration = Duration::from_mins(4);
const WIDE: (u16, u16) = (200, 50);
const NARROW: (u16, u16) = (80, 50);
const SHORT: (u16, u16) = (80, 24);

fn kinds(rows: &[(u16, ActivityHit)]) -> Vec<&'static str> {
    rows.iter()
        .map(|(_, hit)| match hit.row {
            ActivityRow::Main => "main",
            ActivityRow::Subagent { .. } => "subagent",
            ActivityRow::Command { .. } => "command",
        })
        .collect()
}

fn spot_id(m: &Model) -> String {
    match m.activity_list().cursor() {
        Spot::Main => "main".to_string(),
        Spot::Subagent(id) => id.as_str().to_string(),
        Spot::Command(id) => id.as_str().to_string(),
    }
}

/// An agent's name line in [1] and the line under it.
fn card(m: &mut Model, agent: &str, size: (u16, u16)) -> Vec<String> {
    m.set_cursor(Cursor::Entry(name(agent)));
    let lines = texts(&laid(m, size).list.lines);
    let at = lines
        .iter()
        .position(|line| line.contains(agent))
        .unwrap_or_else(|| panic!("{agent} in\n{}", lines.join("\n")));
    lines[at..]
        .iter()
        .take(2)
        .map(|line| line.replacen('▌', " ", 1))
        .collect()
}

const ASKER: &str = "auth-refresh-2";

/// `ASKER` running a build and a push, asking about the first `open`
/// of them, the first a minute ago.
fn asking_about(open: usize) -> Model {
    use agent_core::activity::{About, Input, MainEvent};
    let mut m = fleet(10);
    let calls = [
        ("a", "cargo build --release --workspace"),
        ("b", "git push"),
    ];
    let started = calls.iter().map(|(id, target)| Common::ToolStarted {
        id: ToolId::new(*id),
        tool: "Bash".into(),
        target: Some((*target).into()),
    });
    let asked = calls.iter().take(open).map(|(id, target)| Common::Asked {
        question: format!("Bash: {target}"),
        about: About::Tool(ToolId::new(*id)),
    });
    let prompted = MainEvent::Prompted(Input::User("ship it".into()));
    let mut at = m.clock.wall() - Duration::from_secs(63);
    let mut activity = Activity::next(None, Reported::main(prompted), at);
    for event in started.chain(asked) {
        at += Duration::from_secs(1);
        activity = Activity::next(Some(activity), Reported::main(event), at);
    }
    m.activities
        .as_mut()
        .expect("reports")
        .insert(name(ASKER), activity);
    m
}

#[test]
fn a_card_shows_its_oldest_question_and_how_many_more_are_open() {
    let mut one = asking_about(1);
    let mut both = asking_about(2);
    for size in [WIDE, NARROW] {
        let alone = card(&mut one, ASKER, size);
        assert!(alone[0].contains("◆ auth-refresh-2"), "{alone:?}");
        assert!(alone[1].contains("Bash: cargo"), "{alone:?}");
        assert!(!alone[1].contains("more"), "{alone:?}");
        let card = card(&mut both, ASKER, size);
        assert_eq!(card[0], alone[0], "the oldest one's age");
        assert!(card[1].contains("Bash: cargo"), "{card:?}");
        assert!(card[1].trim_end().ends_with(" +1 more"), "{card:?}");
    }
}

#[test]
fn how_many_more_are_open_is_dim_wherever_it_is_shown() {
    let mut m = asking_about(2);
    m.set_cursor(Cursor::Entry(name(ASKER)));
    m.panel = Focused::activity();
    let banner = render(&mut m, WIDE);
    let detail = crate::log::fixtures::activity_at(m.clock.wall(), Vec::new(), None);
    m.set_activity(&name(ASKER), Ok(Some(detail)));
    let read = render(&mut m, WIDE);
    for terminal in [banner, read] {
        let buffer = terminal.backend().buffer();
        let cells: Vec<_> = buffer.content().chunks(usize::from(WIDE.0)).collect();
        let text = screen(&terminal).join("\n");
        let mut shown = 0;
        for row in cells {
            for more in row.windows(7) {
                let symbols: String = more.iter().map(ratatui::buffer::Cell::symbol).collect();
                if symbols != "+1 more" {
                    continue;
                }
                shown += 1;
                for cell in more {
                    assert_eq!(cell.fg, dim().fg.unwrap_or(Color::Reset), "{text}");
                    assert!(
                        cell.modifier.contains(dim().add_modifier),
                        "{:?}\n{text}",
                        cell.modifier
                    );
                }
            }
        }
        assert!(shown >= 2, "the card and [0]\n{text}");
    }
}

#[test]
fn a_question_that_may_be_about_any_call_is_counted_beside_a_calls_own() {
    use agent_core::activity::About;

    let mut m = asking_about(1);
    let unrelated = Common::Asked {
        question: "Pick one".into(),
        about: About::Unknown,
    };
    reports(&mut m, &name(ASKER), Reported::main(unrelated), 30);
    let card = card(&mut m, ASKER, WIDE);
    assert!(card[1].contains("Bash: cargo"), "{card:?}");
    assert!(card[1].trim_end().ends_with(" +1 more"), "{card:?}");
}

#[test]
fn an_agent_with_several_questions_has_one_row_in_the_inbox() {
    let mut m = asking_about(2);
    m.show_view(Tab::NeedsYou);
    let lines = texts(&laid(&mut m, WIDE).list.lines);
    let text = lines.join("\n");
    assert_eq!(text.matches(ASKER).count(), 1, "{text}");
    assert_eq!(text.matches("+1 more").count(), 1, "{text}");
    assert_eq!(text.matches("Bash: cargo build").count(), 1, "{text}");
    assert_eq!(text.matches("Bash: git push").count(), 0, "{text}");
}

#[test]
fn the_top_row_of_0_counts_the_questions_beside_the_one_it_shows() {
    for size in [WIDE, (100, 30), SHORT] {
        for (open, more) in [(1, false), (2, true)] {
            let mut m = asking_about(open);
            m.set_cursor(Cursor::Entry(name(ASKER)));
            m.panel = Focused::activity();
            let banner = screen(&render(&mut m, size)).join("\n");
            let row = banner.lines().find(|r| r.contains("i answer"));
            let row = row.unwrap_or_else(|| panic!("{size:?}\n{banner}"));
            assert_eq!(row.contains("+1 more"), more, "{size:?}\n{banner}");

            let detail = crate::log::fixtures::activity_at(m.clock.wall(), Vec::new(), None);
            m.set_activity(&name(ASKER), Ok(Some(detail)));
            let read = screen(&render(&mut m, size)).join("\n");
            let row = read.lines().find(|r| r.contains("asking 1m"));
            let row = row.unwrap_or_else(|| panic!("{size:?}\n{read}"));
            assert_eq!(row.contains("+1 more"), more, "{size:?}\n{read}");
        }
    }
}

#[test]
fn a_done_agent_keeps_its_summary_and_gains_a_count_after_its_name() {
    let mut m = fleet(10);
    run_commands(
        &mut m,
        "auth-refresh-2",
        &[listed("c1", "cargo test"), listed("c2", "bin/rails s")],
        FOUR_MINUTES,
    );
    let card = card(&mut m, "auth-refresh-2", WIDE);
    assert!(card[0].contains("✓ auth-refresh-2 ⌁2"), "{card:?}");
    assert!(card[1].contains("Added token refresh"), "{card:?}");
    assert!(!card[1].contains('⌁'), "{card:?}");
}

#[test]
fn a_delegating_card_keeps_its_count_on_the_name_line_while_line_2_says_the_subagents() {
    let mut m = fleet(10);
    run_commands(
        &mut m,
        "obs-layout-4",
        &[listed("c1", "cargo test")],
        FOUR_MINUTES,
    );
    let delegating = card(&mut m, "obs-layout-4", WIDE);
    assert!(delegating[0].contains("obs-layout-4 ⌁1"), "{delegating:?}");
    assert!(!delegating[0].contains('↳'), "{delegating:?}");
    assert!(
        delegating[1].contains("↳3 subagents · quiet"),
        "{delegating:?}"
    );
}

#[test]
fn the_count_stands_beside_the_subagent_count_when_there_is_no_second_line() {
    let mut m = fleet(40);
    run_commands(
        &mut m,
        "obs-layout-4",
        &[listed("c1", "cargo test")],
        FOUR_MINUTES,
    );
    let delegating = card(&mut m, "obs-layout-4", SHORT);
    assert!(
        !delegating[1].contains("subagents"),
        "a list this long gives the card no second line\n{delegating:?}"
    );
    assert!(
        delegating[0].contains("obs-layout-4 ↳3 ⌁1"),
        "{delegating:?}"
    );
}

#[test]
fn a_working_card_keeps_its_line_2_and_gets_the_count_without_a_subagent_count() {
    let mut m = fleet(10);
    run_commands(
        &mut m,
        "payroll-fix-3",
        &[listed("c1", "cargo test")],
        FOUR_MINUTES,
    );
    let working = card(&mut m, "payroll-fix-3", WIDE);
    assert!(working[0].contains("payroll-fix-3 ⌁1"), "{working:?}");
    assert!(!working[0].contains('↳'), "{working:?}");
    assert!(working[1].contains("Edit"), "{working:?}");
}

#[test]
fn the_count_is_dim() {
    let mut m = fleet(10);
    run_commands(
        &mut m,
        "auth-refresh-2",
        &[listed("c1", "cargo test")],
        FOUR_MINUTES,
    );
    m.set_cursor(Cursor::Entry(name("auth-refresh-2")));
    let list = laid(&mut m, WIDE).list.lines;
    let line = list
        .iter()
        .find(|l| text(l).contains("auth-refresh-2"))
        .expect("a card");
    let badges: Vec<_> = line
        .spans
        .iter()
        .filter(|s| s.content.contains('⌁'))
        .collect();
    assert!(!badges.is_empty(), "{}", text(line));
    assert!(badges.iter().all(|s| s.style == dim()), "{badges:?}");
}

#[test]
fn a_long_name_never_loses_a_letter_to_the_counts_and_the_count_still_shows() {
    let mut m = fleet(10);
    run_commands(
        &mut m,
        "obs-layout-4",
        &[listed("c1", "cargo test")],
        FOUR_MINUTES,
    );
    let card = card(&mut m, "obs-layout-4", (64, 24));
    assert!(card[0].contains("obs-layout-4"), "{card:?}");
    assert!(card[0].contains("⌁1"), "{card:?}");
}

#[test]
fn an_idle_agent_names_its_command_and_how_long_it_has_run_at_least_on_line_2() {
    let mut m = fleet(10);
    run_commands(
        &mut m,
        "docs-sweep-6",
        &[listed("c1", "cargo test --workspace")],
        FOUR_MINUTES,
    );
    let card = card(&mut m, "docs-sweep-6", WIDE);
    assert!(
        card[0].contains("● docs-sweep-6") && !card[0].contains('⌁'),
        "{card:?}"
    );
    assert_eq!(card[1].trim(), "⌁ cargo test --workspace · 4m+");
}

#[test]
fn several_commands_on_an_idle_agent_say_how_many_then_the_longest_running() {
    let mut m = fleet(10);
    run_commands(
        &mut m,
        "docs-sweep-6",
        &[
            listed("c1", "cargo test --workspace"),
            listed("c2", "bin/rails s"),
        ],
        FOUR_MINUTES,
    );
    let card = card(&mut m, "docs-sweep-6", WIDE);
    assert_eq!(card[1].trim(), "⌁ 2 commands · cargo test --workspace");
    assert!(!card[0].contains('⌁'), "line 2 already says it\n{card:?}");
}

#[test]
fn a_long_command_is_cut_with_an_ellipsis_and_keeps_its_duration() {
    let mut m = fleet(10);
    let long =
        "cargo test --workspace --features alpha,beta,gamma,delta -- --nocapture --test-threads=1";
    run_commands(&mut m, "docs-sweep-6", &[listed("c1", long)], FOUR_MINUTES);
    let card = card(&mut m, "docs-sweep-6", (150, 50));
    let line = card[1].trim();
    assert!(
        line.starts_with("⌁ cargo test --workspace") && line.contains('…'),
        "{line}"
    );
    assert!(line.ends_with(" · 4m+"), "{line}");
}

#[test]
fn a_command_of_several_lines_is_named_by_its_first_line() {
    let mut m = fleet(10);
    run_commands(
        &mut m,
        "docs-sweep-6",
        &[listed("c1", "\n  cd app\ncargo test\n")],
        FOUR_MINUTES,
    );
    let card = card(&mut m, "docs-sweep-6", WIDE);
    assert_eq!(card[1].trim(), "⌁ cd app · 4m+");
}

#[test]
fn the_short_form_keeps_a_commands_first_word() {
    let mut m = fleet(10);
    run_commands(
        &mut m,
        "docs-sweep-6",
        &[listed("c1", "cargo test --workspace")],
        FOUR_MINUTES,
    );
    let card = card(&mut m, "docs-sweep-6", NARROW);
    assert_eq!(card[1].trim(), "⌁ cargo · 4m+");
}

#[test]
fn an_exited_agent_and_one_without_a_session_show_no_commands() {
    let mut m = fleet(10);
    for agent in ["leave-request-7", "triage-flow-8"] {
        run_commands(&mut m, agent, &[listed("c1", "cargo test")], FOUR_MINUTES);
    }
    let list = texts(&laid(&mut m, WIDE).list.lines).join("\n");
    assert!(!list.contains('⌁'), "{list}");
    for agent in ["leave-request-7", "triage-flow-8"] {
        let entry = m
            .snapshot()
            .and_then(|s| s.entry(&name(agent)))
            .map(|(_, e)| e.clone())
            .expect("listed");
        assert!(m.commands(&entry).is_none(), "{agent}");
    }
}

#[test]
fn commands_change_no_agents_state_glyph_or_who_needs_the_user() {
    let mut m = fleet(10);
    let entries: Vec<_> = m
        .snapshot()
        .expect("loaded")
        .entries()
        .map(|(_, e)| e.clone())
        .collect();
    let before: Vec<_> = entries.iter().map(|e| m.status(e)).collect();
    let waiting = m.needs_you();
    let attention = m.attention();
    for entry in &entries {
        run_commands(
            &mut m,
            entry.name().as_str(),
            &[listed("c1", "cargo test")],
            FOUR_MINUTES,
        );
    }
    let after: Vec<_> = entries.iter().map(|e| m.status(e)).collect();
    assert_eq!(before, after);
    assert_eq!(m.needs_you(), waiting);
    assert_eq!(m.attention(), attention);
}

#[test]
fn the_activity_lists_commands_under_their_own_header_below_the_subagents() {
    let mut m = fleet(10);
    run_commands(
        &mut m,
        "obs-layout-4",
        &[listed("c1", "cargo test --workspace")],
        FOUR_MINUTES,
    );
    run_commands(
        &mut m,
        "docs-sweep-6",
        &[
            listed("c1", "cargo test --workspace"),
            listed("c2", "bin/rails s"),
        ],
        FOUR_MINUTES,
    );
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    m.panel = Focused::activity();
    let lines = agent_lines(&laid(&mut m, WIDE));
    let header = lines
        .iter()
        .position(|l| l.trim() == "commands")
        .unwrap_or_else(|| panic!("{lines:?}"));
    assert!(
        lines[header - 1].contains('└'),
        "the subagents end first\n{lines:?}"
    );
    assert!(
        lines[header + 1].contains("└ ⌁ cargo test --workspace"),
        "{lines:?}"
    );
    assert!(lines[header + 1].trim_end().ends_with("4m+"), "{lines:?}");
    m.set_cursor(Cursor::Entry(name("docs-sweep-6")));
    let lines = agent_lines(&laid(&mut m, WIDE));
    assert!(lines[1].trim() == "commands", "{lines:?}");
    assert!(lines[2].contains("├ ⌁ cargo test --workspace"), "{lines:?}");
    assert!(lines[3].contains("└ ⌁ bin/rails s"), "{lines:?}");
}

#[test]
fn the_cursor_moves_onto_a_command_row_and_marks_it_not_the_header() {
    let mut m = fleet(10);
    run_commands(
        &mut m,
        "obs-layout-4",
        &[
            listed("c1", "cargo test --workspace"),
            listed("c2", "bin/rails s"),
        ],
        FOUR_MINUTES,
    );
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    m.panel = Focused::activity();
    m.point_at_row(|_, _| 4);
    assert_eq!(m.row_at(), 4, "three subagents, then the first command");
    let lines = agent_lines(&laid(&mut m, WIDE));
    let marked: Vec<_> = lines.iter().filter(|l| l.contains('▌')).collect();
    assert_eq!(marked.len(), 1, "{lines:?}");
    assert!(marked[0].contains("⌁ cargo test --workspace"), "{lines:?}");
    assert!(
        matches!(m.hover(), Some(crate::document::Hover::Command(_, ref id)) if id.as_str() == "c1")
    );
    m.point_at_row(|at, last| (at + 1).min(last));
    assert_eq!(m.row_at(), 5);
    m.point_at_row(|at, last| (at + 1).min(last));
    assert_eq!(m.row_at(), 5, "stops on the last command");
    m.point_at_row(|_, _| 0);
    assert!(matches!(
        m.hover(),
        Some(crate::document::Hover::Activity(_))
    ));
}

/// obs-layout-4 with its middle subagent held by the cursor after its
/// activity dropped it, and one command listed.
fn held_subagent_beside_a_command() -> (Model, agent_core::activity::AgentId) {
    let mut m = fleet(10);
    run_commands(
        &mut m,
        "obs-layout-4",
        &[listed("c1", "cargo test")],
        FOUR_MINUTES,
    );
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    m.panel = Focused::activity();
    m.point_at_row(|_, _| 2);
    let (_, held) = m.subagent_selected().expect("a subagent");
    m.activities
        .as_mut()
        .and_then(|a| a.get_mut(&name("obs-layout-4")))
        .expect("reports")
        .subagents
        .remove(&held);
    m.hold_activity_row();
    (m, held)
}

#[test]
fn a_held_subagent_beside_commands_keeps_the_highlight_and_the_clicks_on_the_row_drawn() {
    let (mut m, held) = held_subagent_beside_a_command();
    let lines = agent_lines(&laid(&mut m, WIDE));
    assert_eq!(lines.len(), 6, "{lines:?}");
    let marked: Vec<_> = lines.iter().filter(|l| l.contains('▌')).collect();
    assert_eq!(marked.len(), 1, "{lines:?}");
    assert!(
        lines[2].contains('▌'),
        "the second row, the held one\n{lines:?}"
    );
    let rows = m.areas.agent_rows.clone();
    assert_eq!(
        kinds(&rows),
        ["main", "subagent", "subagent", "subagent", "command"],
        "{rows:?}"
    );
    click(&mut m, 5, rows[2].0, left());
    assert_eq!(
        m.subagent_selected().map(|(_, id)| id),
        Some(held),
        "a click on the held row picks the held subagent"
    );
    click(&mut m, 5, rows[4].0, left());
    assert!(
        matches!(m.hover(), Some(crate::document::Hover::Command(_, ref id)) if id.as_str() == "c1"),
        "{:?}",
        m.hover()
    );
    let lines = agent_lines(&laid(&mut m, WIDE));
    let marked: Vec<_> = lines.iter().filter(|l| l.contains('▌')).collect();
    assert!(
        marked.len() == 1 && marked[0].contains("⌁ cargo test"),
        "{lines:?}"
    );
}

#[test]
fn clicking_a_command_row_picks_the_command_and_the_heading_is_no_row() {
    let mut m = fleet(10);
    run_commands(
        &mut m,
        "docs-sweep-6",
        &[listed("c1", "cargo test"), listed("c2", "bin/rails s")],
        FOUR_MINUTES,
    );
    m.set_cursor(Cursor::Entry(name("docs-sweep-6")));
    m.panel = Focused::activity();
    let lines = agent_lines(&laid(&mut m, WIDE));
    assert_eq!(lines.len(), 4, "the heading takes a line: {lines:?}");
    let rows = m.areas.agent_rows.clone();
    assert_eq!(kinds(&rows), ["main", "command", "command"], "{rows:?}");
    assert_eq!(
        rows[1].0,
        rows[0].0 + 2,
        "the first command is under the heading"
    );
    click(&mut m, 5, rows[2].0, left());
    assert!(
        matches!(m.hover(), Some(crate::document::Hover::Command(_, ref id)) if id.as_str() == "c2"),
        "{:?}",
        m.hover()
    );
}

#[test]
fn a_command_that_ends_under_the_cursor_stays_drawn_dim_and_open_until_the_cursor_leaves() {
    let mut m = fleet(10);
    run_commands(
        &mut m,
        "obs-layout-4",
        &[listed("c1", "cargo test")],
        FOUR_MINUTES,
    );
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    m.panel = Focused::activity();
    m.point_at_row(|_, last| last);
    m.focus_document();
    run_commands(&mut m, "obs-layout-4", &[], FOUR_MINUTES);
    m.hold_activity_row();
    assert!(
        matches!(m.hover(), Some(crate::document::Hover::Command(_, ref id)) if id.as_str() == "c1"),
        "the reader is not swapped out from under them"
    );
    assert_eq!(m.row_at(), 4, "the row is still there");
    let text = page(&mut m, (100, 30)).join("\n");
    assert!(
        text.contains("cargo test") && text.contains("no longer listed"),
        "{text}"
    );
    let list = laid(&mut m, WIDE).agent.expect("[2]").panel.lines;
    let row = list
        .iter()
        .find(|l| text_of(l).contains("⌁ cargo test"))
        .expect("the ended command's row");
    let name_span = row
        .spans
        .iter()
        .find(|s| s.content.contains("cargo test"))
        .expect("its name");
    assert_eq!(name_span.style, dim());
    m.panel = Focused::activity();
    m.point_at_row(|_, _| 0);
    assert!(matches!(
        m.hover(),
        Some(crate::document::Hover::Activity(_))
    ));
    let lines = agent_lines(&laid(&mut m, WIDE));
    assert!(
        lines.iter().all(|l| !l.contains("cargo test")),
        "gone once the cursor left\n{lines:?}"
    );
}

#[test]
fn a_lower_bound_age_ends_in_a_plus_on_the_card_the_row_and_the_status_line() {
    let mut m = fleet(10);
    run_commands(
        &mut m,
        "docs-sweep-6",
        &[listed("c1", "cargo test")],
        FOUR_MINUTES,
    );
    let card = card(&mut m, "docs-sweep-6", WIDE);
    assert!(card[1].trim().ends_with("· 4m+"), "{card:?}");
    m.panel = Focused::activity();
    let lines = agent_lines(&laid(&mut m, WIDE));
    assert!(
        lines
            .iter()
            .any(|l| l.contains("⌁ cargo test") && l.trim_end().ends_with("4m+")),
        "{lines:?}"
    );
    let screen = screen(&render(&mut m, (200, 50)));
    assert!(screen[0].contains("⌁ cargo test · 4m+"), "{}", screen[0]);
}

/// What [2] shows on a frame, the way the screen has it.
fn frame_of_two(m: &mut Model, size: (u16, u16)) -> Vec<String> {
    let rows = screen(&render(m, size));
    let area = m.areas.agent_panel;
    rows.into_iter()
        .skip(usize::from(area.y) + 1)
        .take(usize::from(area.height).saturating_sub(2))
        .map(|row| {
            row.chars()
                .skip(usize::from(area.x))
                .take(usize::from(area.width))
                .map(|c| {
                    if crate::view::SPINNER.iter().any(|s| s.starts_with(c)) {
                        '*'
                    } else {
                        c
                    }
                })
                .collect::<String>()
        })
        .collect()
}

#[test]
fn the_list_never_scrolls_by_itself_even_when_the_heading_is_the_top_line() {
    let six = [
        listed("c1", "one"),
        listed("c2", "two"),
        listed("c3", "three"),
        listed("c4", "four"),
        listed("c5", "five"),
        listed("c6", "six"),
    ];
    let mut heading_on_top = false;
    for size in [14, 15, 17, 24].map(|height| (100, height)) {
        let mut m = fleet(10);
        run_commands(&mut m, "obs-layout-4", &six, FOUR_MINUTES);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        m.panel = Focused::activity();
        for step in 0..m.activity_list().count() {
            m.point_at_row(|_, _| step);
            let row = m.panel.activity_row().expect("[2] has the keys").clone();
            for offset in 0..m.activity_list().count() {
                m.panel = Focused::Agent {
                    offset,
                    row: row.clone(),
                };
                let shown = frame_of_two(&mut m, size);
                heading_on_top |= shown.first().is_some_and(|l| l.contains("commands"));
                let clock = m.clock;
                crate::update::tick_at(&mut m, clock);
                assert_eq!(
                    frame_of_two(&mut m, size),
                    shown,
                    "{size:?} row {step} from offset {offset}"
                );
            }
        }
    }
    assert!(heading_on_top, "a size and row put the heading at the top");
}

#[test]
fn a_command_dropped_under_the_cursor_keeps_its_place_while_the_cursor_moves_past_it() {
    let mut m = fleet(10);
    let three = [
        listed("c1", "one"),
        listed("c2", "two"),
        listed("c3", "three"),
    ];
    run_commands(&mut m, "docs-sweep-6", &three, FOUR_MINUTES);
    m.set_cursor(Cursor::Entry(name("docs-sweep-6")));
    m.panel = Focused::activity();
    m.point_at_row(|_, _| 2);
    assert_eq!(spot_id(&m), "c2");
    let before = m.activity_list().count();
    run_commands(
        &mut m,
        "docs-sweep-6",
        &[three[0].clone(), three[2].clone()],
        FOUR_MINUTES,
    );
    m.hold_activity_row();
    let list = m.activity_list();
    assert_eq!(list.count(), before, "the count doesn't leap");
    assert_eq!(list.position(), 2, "it keeps its place between the others");
    let order: Vec<_> = list
        .commands
        .as_ref()
        .expect("commands")
        .iter()
        .map(|item| item.id.as_str().to_string())
        .collect();
    assert_eq!(order, ["c1", "c2", "c3"]);
    m.point_at_row(|at, _| at - 1);
    assert_eq!(spot_id(&m), "c1");
    m.point_at_row(|at, last| (at + 1).min(last));
    assert_eq!(
        spot_id(&m),
        "c3",
        "the held one was dropped when the cursor left it"
    );
    assert_eq!(m.activity_list().count(), before - 1);
}

#[test]
fn a_stored_command_row_does_not_resolve_against_another_agents_command_of_the_same_id() {
    let mut m = fleet(10);
    run_commands(
        &mut m,
        "docs-sweep-6",
        &[listed("c1", "cargo test")],
        FOUR_MINUTES,
    );
    run_commands(
        &mut m,
        "obs-layout-4",
        &[listed("c1", "cargo test")],
        FOUR_MINUTES,
    );
    m.set_cursor(Cursor::Entry(name("docs-sweep-6")));
    m.panel = Focused::activity();
    m.point_at_row(|_, last| last);
    assert!(matches!(
        m.hover(),
        Some(crate::document::Hover::Command(..))
    ));
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    m.panel = Focused::Agent {
        offset: 0,
        row: ActivityRow::Command {
            by: name("docs-sweep-6"),
            id: "c1".parse().expect("shows"),
        },
    };
    assert!(
        matches!(m.hover(), Some(crate::document::Hover::Activity(_))),
        "{:?}",
        m.hover()
    );
    assert_eq!(m.row_at(), 0);
}

#[test]
fn a_held_subagent_and_a_held_command_are_both_forgotten_when_the_cursor_leaves() {
    let (mut m, held) = held_subagent_beside_a_command();
    let who = name("obs-layout-4");
    let held_in = |m: &Model| {
        let tracked = m.tracked(&who).expect("tracked");
        (
            tracked
                .subagents
                .get(&held)
                .is_some_and(|w| w.held.is_some()),
            tracked.held_command.is_some(),
        )
    };
    assert_eq!(held_in(&m), (true, false));
    m.point_at_row(|_, last| last);
    assert_eq!(
        held_in(&m),
        (false, true),
        "moving to the command lets the subagent go"
    );
    m.point_at_row(|_, _| 0);
    assert_eq!(
        held_in(&m),
        (false, false),
        "moving to the activity lets the command go"
    );
}

#[test]
fn a_command_and_id_that_print_nothing_once_cleaned_are_never_drawn_or_counted() {
    let mut m = fleet(10);
    run_commands(
        &mut m,
        "docs-sweep-6",
        &[listed("\u{1b}[m", "\u{1b}[0m"), listed("c2", "cargo test")],
        FOUR_MINUTES,
    );
    let idle = card(&mut m, "docs-sweep-6", WIDE);
    assert_eq!(idle[1].trim(), "⌁ cargo test · 4m+", "one command, not two");
    m.panel = Focused::activity();
    let lines = agent_lines(&laid(&mut m, WIDE));
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert!(lines.iter().all(|l| !l.contains('\u{1b}')), "{lines:?}");
    run_commands(
        &mut m,
        "obs-layout-4",
        &[listed("\u{1b}[m", "\u{1b}[0m")],
        FOUR_MINUTES,
    );
    let delegating = card(&mut m, "obs-layout-4", WIDE);
    assert!(!delegating[0].contains('⌁'), "{delegating:?}");
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    let lines = agent_lines(&laid(&mut m, WIDE));
    assert!(lines.iter().all(|l| !l.contains("commands")), "{lines:?}");
}

#[test]
fn a_stored_command_row_neither_names_nor_stays_once_the_listing_and_the_hold_drop_it() {
    let mut m = fleet(10);
    run_commands(&mut m, "docs-sweep-6", &[listed("c2", "two")], FOUR_MINUTES);
    m.set_cursor(Cursor::Entry(name("docs-sweep-6")));
    m.panel = Focused::Agent {
        offset: 0,
        row: ActivityRow::Command {
            by: name("docs-sweep-6"),
            id: "c1".parse().expect("shows"),
        },
    };
    m.hold_activity_row();
    assert_eq!(m.panel.activity_row(), Some(&ActivityRow::Main));
    run_commands(
        &mut m,
        "docs-sweep-6",
        &[listed("c1", "one"), listed("c2", "two")],
        FOUR_MINUTES,
    );
    m.hold_activity_row();
    assert!(
        matches!(m.hover(), Some(crate::document::Hover::Activity(_))),
        "the cursor does not jump back when the command is listed again"
    );
}

#[test]
fn focus_goes_back_to_the_list_when_the_activity_under_it_vanishes() {
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    m.panel = Focused::activity();
    render(&mut m, WIDE);
    assert!(matches!(m.panel, Focused::Agent { .. }));
    m.activities
        .as_mut()
        .expect("reports")
        .remove(&name("obs-layout-4"));
    crate::fixtures::tick(&mut m);
    render(&mut m, WIDE);
    assert_eq!(
        m.panel,
        Focused::Agents,
        "[2] shows no rows to keep the keys in"
    );
}

#[test]
fn commands_that_all_print_nothing_leave_no_trace_anywhere() {
    let mut m = fleet(10);
    run_commands(
        &mut m,
        "docs-sweep-6",
        &[
            listed("\u{1b}[m", "\u{1b}[0m"),
            listed("\u{200b}\u{1b}[m", "\u{1b}[1m"),
        ],
        FOUR_MINUTES,
    );
    let idle = card(&mut m, "docs-sweep-6", WIDE);
    assert!(!idle[0].contains('⌁') && !idle[1].contains('⌁'), "{idle:?}");
    m.panel = Focused::activity();
    let lines = agent_lines(&laid(&mut m, WIDE));
    assert!(
        lines
            .iter()
            .all(|l| !l.contains("commands") && !l.contains('⌁')),
        "{lines:?}"
    );
    let list = m.activity_list();
    assert!(list.commands.is_none());
    assert_eq!((list.position() + 1, list.count()), (1, 1));
    assert_eq!(m.position(), Some((1, 1)));
}

#[test]
fn one_unnameable_command_beside_a_named_one_counts_as_one_everywhere() {
    let mut m = fleet(10);
    run_commands(
        &mut m,
        "obs-layout-4",
        &[listed("\u{1b}[m", "\u{1b}[0m"), listed("c2", "cargo test")],
        FOUR_MINUTES,
    );
    let delegating = card(&mut m, "obs-layout-4", WIDE);
    assert!(delegating[0].contains("obs-layout-4 ⌁1"), "{delegating:?}");
    m.panel = Focused::activity();
    let list = m.activity_list();
    assert_eq!(list.commands.as_ref().map(|c| c.count().get()), Some(1));
    assert_eq!(list.count(), 1 + 3 + 1);
    m.point_at_row(|_, last| last);
    assert_eq!(m.position(), Some((5, 5)));
    let now = m.clock.wall();
    m.set_activity(
        &name("obs-layout-4"),
        Ok(Some(crate::log::fixtures::activity_at(
            now,
            crate::log::fixtures::story(now),
            None,
        ))),
    );
    let text = page(&mut m, (140, 40)).join("\n");
    assert!(!text.contains("⌁2"), "{text}");
    m.point_at_row(|_, _| 0);
    let text = page(&mut m, (140, 40)).join("\n");
    assert!(text.contains("delegating · ↳3 · ⌁1"), "{text}");
}

#[test]
fn a_list_with_commands_asks_for_as_many_rows_as_it_draws() {
    let mut m = fleet(10);
    let commands = [listed("c1", "ls"), listed("c2", "pwd")];
    run_commands(&mut m, "docs-sweep-6", &commands, FOUR_MINUTES);
    m.set_cursor(Cursor::Entry(name("docs-sweep-6")));
    m.panel = Focused::activity();
    for tab in [ActivityTab::Activity, ActivityTab::Commands] {
        m.activity_tab = tab;
        let drawn = agent_lines(&laid(&mut m, (140, 90))).len();
        let entry = m.selected_entry().expect("an agent");
        assert_eq!(sidebar_content_rows(&m, 1, entry)[1], drawn, "{tab:?}");
    }
}

#[test]
fn a_command_with_an_invisible_first_line_is_named_by_its_first_line_that_shows() {
    let mut m = fleet(10);
    run_commands(
        &mut m,
        "docs-sweep-6",
        &[listed("c1", "\u{200b}\n\u{fe0f}\nls -la")],
        FOUR_MINUTES,
    );
    let card = card(&mut m, "docs-sweep-6", WIDE);
    assert_eq!(card[1].trim(), "⌁ ls -la · 4m+");
    m.panel = Focused::activity();
    let lines = agent_lines(&laid(&mut m, WIDE));
    assert!(lines.iter().any(|l| l.contains("⌁ ls -la")), "{lines:?}");
}

#[test]
fn a_command_that_prints_nothing_once_cleaned_is_named_by_its_id_made_printable() {
    let mut m = fleet(10);
    run_commands(
        &mut m,
        "docs-sweep-6",
        &[listed("job\u{1b}[31m7", "\u{1b}[31m")],
        FOUR_MINUTES,
    );
    m.set_cursor(Cursor::Entry(name("docs-sweep-6")));
    m.panel = Focused::activity();
    m.point_at_row(|_, last| last);
    let lines = agent_lines(&laid(&mut m, WIDE));
    assert!(lines.iter().any(|l| l.contains("⌁ job7")), "{lines:?}");
    let text = page(&mut m, (100, 30)).join("\n");
    assert!(
        text.contains("id job7") && !text.contains('\u{1b}'),
        "{text}"
    );
}

#[test]
fn a_command_document_shows_the_whole_command_description_age_listing_and_id() {
    let mut m = fleet(10);
    let long =
        "cargo test --workspace --features alpha,beta,gamma,delta -- --nocapture --test-threads=1";
    let mut command = listed("bash_17", long);
    command.description = Some("Run the whole suite".into());
    run_commands(&mut m, "obs-layout-4", &[command], FOUR_MINUTES);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    m.panel = Focused::activity();
    m.point_at_row(|_, last| last);
    let rows = page(&mut m, (100, 30));
    let text = rows.join("\n");
    let screen = screen(&render(&mut m, (100, 30))).join("\n");
    let wrapped = rows
        .iter()
        .filter(|r| r.contains("alpha") || r.contains("test-threads") || r.contains("--workspace"))
        .count();
    assert!(wrapped >= 2, "the command wraps whole\n{text}");
    assert!(text.contains("test-threads=1"), "{text}");
    assert!(text.contains("Run the whole suite"), "{text}");
    assert!(text.contains("running at least 4m"), "{text}");
    assert!(text.contains("as of 0s ago"), "{text}");
    assert!(text.contains("id bash_17"), "{text}");
    assert!(
        screen.contains("[0] Run the whole suite · command"),
        "{screen}"
    );
}

#[test]
fn a_command_documents_age_is_the_listings_not_the_wall_clock() {
    let mut m = fleet(10);
    run_commands(
        &mut m,
        "obs-layout-4",
        &[listed("c1", "cargo test")],
        FOUR_MINUTES,
    );
    m.clock = m.clock.after(Duration::from_secs(90));
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    m.panel = Focused::activity();
    m.point_at_row(|_, last| last);
    let text = page(&mut m, (100, 30)).join("\n");
    assert!(text.contains("running at least 4m"), "{text}");
    assert!(text.contains("as of 1m ago"), "{text}");
}

mod output {
    use agent_core::transcript::{CommandOutput, Cut};

    use super::*;
    use crate::cause::Cause;

    const SIZE: (u16, u16) = (100, 30);

    fn showing() -> Model {
        let mut m = fleet(10);
        run_commands(
            &mut m,
            "obs-layout-4",
            &[listed("c1", "cargo test")],
            FOUR_MINUTES,
        );
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        m.panel = Focused::activity();
        m.point_at_row(|_, last| last);
        m
    }

    fn hear(m: &mut Model, result: Result<CommandOutput, Cause>) {
        crate::fixtures::heard_output(m, "obs-layout-4", "c1", result);
    }

    fn text(m: &mut Model) -> String {
        page(m, SIZE).join("\n")
    }

    fn numbered(count: usize) -> String {
        let mut lines = (0..count)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        lines.push('\n');
        lines
    }

    #[test]
    fn a_command_document_says_it_is_reading_the_output_until_an_answer_comes() {
        let mut m = showing();
        let text = text(&mut m);
        assert!(
            text.contains("Output") && text.contains("reading…"),
            "{text}"
        );
    }

    #[test]
    fn an_empty_file_reads_no_output_yet() {
        let mut m = showing();
        hear(&mut m, Ok(CommandOutput::Empty));
        let text = text(&mut m);
        assert!(text.contains("no output yet"), "{text}");
    }

    #[test]
    fn a_removed_file_reads_output_file_gone() {
        let mut m = showing();
        hear(&mut m, Ok(CommandOutput::Gone));
        let text = text(&mut m);
        assert!(text.contains("output file gone"), "{text}");
    }

    #[test]
    fn a_search_that_is_not_finished_says_it_is_looking() {
        let mut m = showing();
        hear(&mut m, Ok(CommandOutput::Searching));
        let text = text(&mut m);
        assert!(text.contains("looking for the output…"), "{text}");
    }

    #[test]
    fn a_command_whose_output_is_not_located_says_so() {
        let mut m = showing();
        hear(&mut m, Ok(CommandOutput::Unlocated));
        let text = text(&mut m);
        assert!(text.contains("no output location recorded"), "{text}");
    }

    #[test]
    fn a_failed_read_shows_its_cause_in_the_section() {
        let mut m = showing();
        hear(
            &mut m,
            Err(Cause::of(&std::io::Error::other("permission denied"))),
        );
        let text = text(&mut m);
        assert!(text.contains("permission denied"), "{text}");
    }

    fn changed_minutes_ago(text: &str, minutes: u64, m: &Model) -> CommandOutput {
        CommandOutput::of(text.into(), Cut::Whole)
            .changed_at(m.clock.wall() - Duration::from_mins(minutes))
    }

    #[test]
    fn the_tail_shows_below_the_facts_with_how_long_ago_the_output_last_changed() {
        let mut m = showing();
        let output = changed_minutes_ago("compiling\nfinished\n", 4, &m);
        hear(&mut m, Ok(output));
        let rows = page(&mut m, SIZE);
        let at = |needle: &str| rows.iter().position(|row| row.contains(needle));
        let (facts, heading, first, last, age) = (
            at("running at least"),
            at("Output"),
            at("compiling"),
            at("finished"),
            at("last output 4m ago"),
        );
        assert!(
            facts < heading && heading < first && first < last && last < age,
            "{rows:#?}"
        );
    }

    #[test]
    fn the_age_counts_from_the_files_time_and_not_from_when_it_was_read() {
        let mut m = showing();
        let output = changed_minutes_ago("compiling\n", 4, &m);
        hear(&mut m, Ok(output.clone()));
        m.clock = m.clock.after(Duration::from_secs(90));
        hear(&mut m, Ok(output));
        let text = text(&mut m);
        assert!(text.contains("last output 5m ago"), "{text}");
        assert!(!text.contains("1s ago"), "{text}");
    }

    #[test]
    fn the_section_has_no_read_time_row() {
        let mut m = showing();
        let output = changed_minutes_ago("compiling\n", 4, &m);
        hear(&mut m, Ok(output));
        let rows = page(&mut m, SIZE);
        let heading = rows
            .iter()
            .position(|r| r.contains("Output"))
            .expect("shown");
        assert!(
            rows[heading..].iter().all(|row| !row.contains("as of")),
            "{rows:#?}"
        );
    }

    #[test]
    fn output_whose_time_is_unknown_shows_no_age() {
        let mut m = showing();
        hear(
            &mut m,
            Ok(CommandOutput::of("compiling\n".into(), Cut::Whole)),
        );
        let text = text(&mut m);
        assert!(
            text.contains("compiling") && !text.contains("last output"),
            "{text}"
        );
    }

    #[test]
    fn the_last_answer_stays_on_screen_while_the_read_the_tick_asked_for_is_in_flight() {
        let mut m = showing();
        hear(
            &mut m,
            Ok(CommandOutput::of("kept text\n".into(), Cut::Whole)),
        );
        m.point_at_row(|_, _| 0);
        m.point_at_row(|_, last| last);
        let later = m.clock.after(Duration::from_secs(4));
        let asked = crate::update::tick_at(&mut m, later);
        assert!(
            asked
                .iter()
                .any(|e| matches!(e, crate::update::Effect::ReadCommandOutput(_))),
            "the row shown again after the refresh asks"
        );
        let text = text(&mut m);
        assert!(
            text.contains("kept text") && !text.contains("reading…"),
            "{text}"
        );
    }

    #[test]
    fn the_section_is_dim() {
        let mut m = showing();
        m.palette = super::super::SENTINEL;
        hear(
            &mut m,
            Ok(CommandOutput::of("compiling\n".into(), Cut::Whole)),
        );
        let terminal = render(&mut m, SIZE);
        let buffer = terminal.backend().buffer();
        let row = screen(&terminal)
            .iter()
            .position(|row| row.contains("compiling"))
            .expect("shown");
        let column = screen(&terminal)[row].find("compiling").expect("shown");
        let cell = &buffer[(
            u16::try_from(screen(&terminal)[row][..column].chars().count()).expect("small"),
            u16::try_from(row).expect("small"),
        )];
        assert_eq!(cell.fg, Color::Rgb(2, 2, 2));
    }

    #[test]
    fn a_cut_tail_says_how_much_is_shown() {
        let mut m = showing();
        hear(
            &mut m,
            Ok(CommandOutput::of(
                "end\n".into(),
                Cut::Last {
                    bytes: 65536,
                    from: 0,
                },
            )),
        );
        let text = text(&mut m);
        assert!(text.contains("showing the last 64 KB"), "{text}");
    }

    #[test]
    fn a_whole_tail_does_not_claim_to_be_cut() {
        let mut m = showing();
        hear(&mut m, Ok(CommandOutput::of("end\n".into(), Cut::Whole)));
        let text = text(&mut m);
        assert!(!text.contains("showing the last"), "{text}");
    }

    #[test]
    fn escape_sequences_in_the_output_never_reach_the_screen() {
        let mut m = showing();
        let hostile = "\u{1b}[31mred\u{1b}[0m \u{1b}]0;owned\u{7}ok\u{1b}[2J\u{9b}1;1Hdone\n";
        hear(&mut m, Ok(CommandOutput::of(hostile.into(), Cut::Whole)));
        let terminal = render(&mut m, SIZE);
        let text = screen(&terminal).join("\n");
        assert!(text.contains("red ok"), "{text}");
        assert!(text.contains("done"), "{text}");
        assert!(
            !text.contains('\u{1b}') && !text.contains('\u{9b}'),
            "{text:?}"
        );
        assert!(!text.contains("owned") && !text.contains("[31m"), "{text}");
    }

    #[test]
    fn tabs_and_carriage_returns_become_printable_text() {
        let mut m = showing();
        hear(
            &mut m,
            Ok(CommandOutput::of(
                "a\tb\n10%\r50%\r100%\n".into(),
                Cut::Whole,
            )),
        );
        let text = text(&mut m);
        assert!(text.contains("a b"), "{text}");
        assert!(text.contains("100%") && !text.contains("10%"), "{text}");
    }

    #[test]
    fn blank_lines_in_the_output_are_kept() {
        let mut m = showing();
        hear(
            &mut m,
            Ok(CommandOutput::of("one\n\ntwo\n".into(), Cut::Whole)),
        );
        let rows = page(&mut m, SIZE);
        let one = rows.iter().position(|r| r.contains("one")).expect("one");
        assert!(rows[one + 1].trim().is_empty(), "{rows:#?}");
        assert!(rows[one + 2].contains("two"), "{rows:#?}");
    }

    #[test]
    fn a_long_line_wraps_inside_the_panel() {
        let mut m = showing();
        let long = "word ".repeat(60);
        hear(
            &mut m,
            Ok(CommandOutput::of(format!("{long}\n"), Cut::Whole)),
        );
        let rows = page(&mut m, SIZE);
        let words = rows.iter().filter(|r| r.contains("word word")).count();
        assert!(words >= 3, "{rows:#?}");
    }

    #[test]
    fn a_long_output_follows_its_end_until_scrolled_up_and_g_resumes() {
        let mut m = showing();
        hear(&mut m, Ok(CommandOutput::of(numbered(100), Cut::Whole)));
        let text = text(&mut m);
        assert!(
            text.contains("line 99") && !text.contains("line 10\n"),
            "{text}"
        );
        assert!(text.contains("following"), "{text}");

        m.docs.scroll_by(-5);
        let text = text_after(&mut m);
        assert!(text.contains("paused "), "{text}");
        assert!(!text.contains("following"), "{text}");

        m.docs.scroll_to_end();
        let text = text_after(&mut m);
        assert!(text.contains("following"), "G resumes\n{text}");
    }

    fn text_after(m: &mut Model) -> String {
        screen(&render(m, SIZE)).join("\n")
    }

    fn slide_to(m: &mut Model, first: usize, count: usize) {
        let text = numbered_from(first, count);
        let from: u64 = (0..first).map(|n| format!("line {n}\n").len() as u64).sum();
        let who = name("obs-layout-4");
        let ticket = m.ticket();
        let (moment, id) = (m.clock, "c1".parse().expect("shows"));
        m.track(&who)
            .command_outputs
            .entry("c1".parse().expect("shows"))
            .or_default()
            .ask(ticket, crate::model::Presence::Listed, moment.mono());
        crate::update::update(
            m,
            crate::worker::Msg::CommandOutput(crate::worker::OutputRead {
                name: who,
                id,
                ticket,
                result: Ok(CommandOutput::of(text, Cut::Last { bytes: 65536, from })),
            }),
        );
    }

    fn first_line_shown(m: &mut Model) -> String {
        page(m, SIZE)
            .iter()
            .find_map(|row| row.trim().strip_prefix("line ").map(str::to_string))
            .expect("a line of output")
    }

    fn numbered_from(first: usize, count: usize) -> String {
        let mut lines = (first..first + count)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        lines.push('\n');
        lines
    }

    #[test]
    fn a_paused_scroll_stays_on_its_text_when_the_window_drops_old_lines() {
        let mut m = showing();
        hear(
            &mut m,
            Ok(CommandOutput::of(
                numbered(100),
                Cut::Last {
                    bytes: 65536,
                    from: 0,
                },
            )),
        );
        let _ = text(&mut m);
        m.docs.scroll_by(-30);
        let before = first_line_shown(&mut m);
        slide_to(&mut m, 20, 100);
        assert_eq!(first_line_shown(&mut m), before);
    }

    #[test]
    fn a_paused_view_goes_to_the_start_of_the_text_when_nothing_of_the_old_text_is_left() {
        let mut m = showing();
        hear(
            &mut m,
            Ok(CommandOutput::of(
                numbered(100),
                Cut::Last {
                    bytes: 65536,
                    from: 0,
                },
            )),
        );
        let _ = text(&mut m);
        m.docs.scroll_by(-30);
        slide_to(&mut m, 5000, 100);
        assert_eq!(first_line_shown(&mut m), "5000");
    }

    #[test]
    fn a_followed_output_stays_at_its_end_when_the_window_drops_old_lines() {
        let mut m = showing();
        hear(
            &mut m,
            Ok(CommandOutput::of(
                numbered(100),
                Cut::Last {
                    bytes: 65536,
                    from: 0,
                },
            )),
        );
        let _ = text(&mut m);
        slide_to(&mut m, 20, 100);
        let rows = page(&mut m, SIZE);
        assert!(rows.iter().any(|row| row.trim() == "line 119"), "{rows:#?}");
    }

    fn fitted_rows(m: &Model) -> usize {
        m.command_output(&name("obs-layout-4"), &"c1".parse().expect("shows"))
            .and_then(|watch| watch.rows())
            .map(|wrapped| wrapped.rows().len())
            .expect("fitted")
    }

    #[test]
    fn a_file_of_newlines_is_one_blank_row() {
        let mut m = showing();
        hear(
            &mut m,
            Ok(CommandOutput::of(
                "\n".repeat(64 * 1024),
                Cut::Last {
                    bytes: 65536,
                    from: 0,
                },
            )),
        );
        let _ = text(&mut m);
        assert_eq!(fitted_rows(&m), 1);
    }

    #[test]
    fn the_rows_are_wrapped_again_when_the_width_changes() {
        let mut m = showing();
        let long = "word ".repeat(60);
        hear(
            &mut m,
            Ok(CommandOutput::of(format!("{long}\n"), Cut::Whole)),
        );
        let _ = page(&mut m, (140, 30));
        let wide = fitted_rows(&m);
        let _ = page(&mut m, (80, 30));
        assert!(fitted_rows(&m) > wide);
    }

    fn long_command() -> Model {
        let mut m = fleet(10);
        let command = (0..40)
            .map(|n| format!("echo step{n}"))
            .collect::<Vec<_>>()
            .join("\n");
        run_commands(
            &mut m,
            "obs-layout-4",
            &[listed("c1", &command)],
            FOUR_MINUTES,
        );
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        m.panel = Focused::activity();
        m.point_at_row(|_, last| last);
        m
    }

    fn first_row(m: &mut Model) -> String {
        page(m, SIZE)[0].trim().to_string()
    }

    #[test]
    fn a_paused_scroll_follows_the_text_when_the_note_that_it_is_cut_appears() {
        let mut m = showing();
        hear(&mut m, Ok(CommandOutput::of(numbered(100), Cut::Whole)));
        let _ = text(&mut m);
        m.docs.scroll_by(-30);
        let before = first_line_shown(&mut m);
        slide_to(&mut m, 0, 100);
        assert_eq!(first_line_shown(&mut m), before);
    }

    #[test]
    fn a_paused_scroll_follows_the_text_when_a_failure_row_appears_and_clears() {
        let mut m = showing();
        hear(&mut m, Ok(CommandOutput::of(numbered(100), Cut::Whole)));
        let _ = text(&mut m);
        m.docs.scroll_by(-30);
        let before = first_line_shown(&mut m);
        let ticket = m.ticket();
        let (moment, id) = (m.clock, "c1".parse().expect("shows"));
        let who = name("obs-layout-4");
        m.track(&who)
            .command_outputs
            .entry("c1".parse().expect("shows"))
            .or_default()
            .ask(ticket, crate::model::Presence::Listed, moment.mono());
        crate::update::update(
            &mut m,
            crate::worker::Msg::CommandOutput(crate::worker::OutputRead {
                name: who.clone(),
                id,
                ticket,
                result: Err(Cause::of(&std::io::Error::other("busy"))),
            }),
        );
        assert_eq!(first_line_shown(&mut m), before, "the failure row appeared");
        slide_to(&mut m, 0, 100);
        assert_eq!(first_line_shown(&mut m), before, "and cleared");
    }

    #[test]
    fn a_paused_scroll_inside_the_facts_stays_put_across_answers() {
        let mut m = long_command();
        hear(&mut m, Ok(CommandOutput::of(numbered(100), Cut::Whole)));
        let _ = text(&mut m);
        m.docs.scroll_to_start();
        m.docs.scroll_by(5);
        let before = first_row(&mut m);
        assert!(before.starts_with("echo step"), "{before}");
        slide_to(&mut m, 20, 100);
        assert_eq!(first_row(&mut m), before);
        slide_to(&mut m, 40, 100);
        assert_eq!(first_row(&mut m), before);
    }

    #[test]
    fn a_wait_that_has_lasted_reads_taking_long_instead_of_reading() {
        let mut m = showing();
        let who = name("obs-layout-4");
        let (ticket, moment) = (m.ticket(), m.clock);
        m.track(&who)
            .command_outputs
            .entry("c1".parse().expect("shows"))
            .or_default()
            .ask(ticket, crate::model::Presence::Listed, moment.mono());
        let text = text(&mut m);
        assert!(text.contains("reading…"), "{text}");
        m.clock = m.clock.after(crate::output::OUTPUT_STALLED);
        let text = text_after(&mut m);
        assert!(text.contains("reading is taking long"), "{text}");
    }

    #[test]
    fn a_failed_read_shows_beside_the_last_output_without_blanking_it() {
        let mut m = showing();
        hear(
            &mut m,
            Ok(CommandOutput::of("kept text\n".into(), Cut::Whole)),
        );
        hear(&mut m, Err(Cause::of(&std::io::Error::other("busy"))));
        let text = text(&mut m);
        assert!(text.contains("kept text"), "{text}");
        assert!(
            text.contains("couldn't read it") && text.contains("busy"),
            "{text}"
        );
    }

    #[test]
    fn an_ended_command_still_shows_its_last_output_marked_no_longer_listed() {
        let mut m = showing();
        m.focus_document();
        hear(
            &mut m,
            Ok(CommandOutput::of("last words\n".into(), Cut::Whole)),
        );
        run_commands(&mut m, "obs-layout-4", &[], FOUR_MINUTES);
        m.hold_activity_row();
        let text = text(&mut m);
        assert!(text.contains("no longer listed"), "{text}");
        assert!(text.contains("last words"), "{text}");
    }
}

#[test]
fn a_delegating_status_row_counts_subagents_then_commands() {
    let mut m = fleet(10);
    let who = name("obs-layout-4");
    run_commands(
        &mut m,
        "obs-layout-4",
        &[listed("c1", "cargo test")],
        FOUR_MINUTES,
    );
    let now = m.clock.wall();
    m.set_activity(
        &who,
        Ok(Some(crate::log::fixtures::activity_at(
            now,
            crate::log::fixtures::story(now),
            None,
        ))),
    );
    m.set_cursor(Cursor::Entry(who));
    m.panel = Focused::activity();
    let text = page(&mut m, (180, 40)).join("\n");
    assert!(text.contains("delegating · ↳3 · ⌁1"), "{text}");
}

#[test]
fn a_working_status_row_counts_commands() {
    let mut m = fleet(10);
    super::detail::working(&mut m, "payroll-fix-3");
    run_commands(
        &mut m,
        "payroll-fix-3",
        &[listed("c1", "cargo test")],
        FOUR_MINUTES,
    );
    m.panel = Focused::activity();
    let text = page(&mut m, (180, 40)).join("\n");
    assert!(text.contains("⌁1"), "{text}");
}

#[test]
fn the_activity_panel_says_nothing_of_commands_for_an_agent_with_none() {
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    m.panel = Focused::activity();
    let lines = agent_lines(&laid(&mut m, WIDE));
    assert!(lines.iter().all(|l| !l.contains("commands")), "{lines:?}");
}
