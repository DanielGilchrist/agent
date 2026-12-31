use super::*;

#[test]
fn agents_with_no_repo_are_named_under_their_own_heading_after_every_repo() {
    for size in SIZES {
        for agents in [0, 1, 5] {
            let mut m = fleet_beside(agents, &["pull-stats"]);
            m.show_view(Tab::Overview);
            m.set_cursor(Cursor::Entry(name("pull-stats")));
            let listed = texts(&laid(&mut m, size).list.lines);
            let context = format!("{size:?}, {agents} agents: {listed:?}");
            let heading = listed.iter().position(|l| l.contains("▾ 1 one-off"));
            let heading = heading.expect(&context);
            assert!(listed[heading + 1].contains("pull-stats"), "{context}");
            assert!(!listed[heading + 1..].iter().any(|l| l.contains('▾')));
        }
    }
}

#[test]
fn a_group_with_no_repo_goes_by_how_many_are_in_it() {
    for size in SIZES {
        for (folders, says) in [(&["a"][..], "1 one-off"), (&["a", "b", "c"], "3 one-offs")] {
            let mut m = fleet_beside(1, folders);
            m.show_view(Tab::Overview);
            m.set_cursor(Cursor::Repo(RepoKey::NoRepo));
            let shown = screen(&render(&mut m, size));
            let context = format!("{size:?}: {shown:?}");
            assert!(shown[0].contains(&format!("[0] {says}")), "{context}");
            assert!(
                shown.iter().any(|row| row.contains(&format!("▾ {says}"))),
                "{context}"
            );
            m.show_view(Tab::Focus);
            let tabs = &screen(&render(&mut m, (200, 50)))[0];
            assert!(tabs.contains(&format!(" · {says} · ")), "{tabs}");
        }
    }
}

#[test]
fn a_closed_heading_counts_what_is_in_it_at_every_size() {
    for size in SIZES {
        let mut m = fleet_beside(1, &["a", "b", "c"]);
        m.show_view(Tab::Overview);
        crate::fixtures::ask(&mut m, "b");
        m.set_cursor(Cursor::Entry(name("a")));
        press(&mut m, crossterm::event::KeyCode::Char('-'));
        let listed = |m: &mut Model| texts(&laid(m, size).list.lines);
        let shown = listed(&mut m);
        let at = shown.iter().position(|row| row.contains("▸ 3 one-offs"));
        let at = at.expect("the heading");
        assert!(shown[at].ends_with("◆ 1  ● 2"), "{size:?}: {shown:?}");
        assert!(shown[at + 1].starts_with("▌  ● a"), "{size:?}: {shown:?}");
        assert_eq!(shown.len(), at + 2, "{size:?}: {shown:?}");
        assert_eq!(m.attention().asking, 2, "with helpcentre0");

        m.set_cursor(Cursor::Entry(name("helpcentre0")));
        let left = listed(&mut m);
        assert_eq!(left.len(), at + 1, "{size:?}: {left:?}");
        assert!(left[at].ends_with("◆ 1  ● 2"), "{size:?}: {left:?}");
    }
}

#[test]
fn agents_in_a_closed_group_take_no_second_line_from_the_ones_listed() {
    let mut m = fleet_beside(5, &["a", "b", "c"]);
    m.show_view(Tab::Overview);
    for one_off in ["a", "b", "c"] {
        crate::fixtures::ask(&mut m, one_off);
    }
    m.set_cursor(Cursor::Entry(name("a")));
    press(&mut m, crossterm::event::KeyCode::Char('-'));
    m.set_cursor(Cursor::Entry(name("payroll-fix-3")));
    let rows = m.extent().rows + 3;
    let tall = |m: &Model| {
        let snapshot = m.snapshot().expect("loaded");
        let deck = Deck::new(m, snapshot, 40, rows);
        assert_eq!(deck.tier, Tier::Waiting { spare: 3 });
        deck.has_line2(&name("auth-refresh-2"))
    };
    assert!(tall(&m), "it finished, which comes after those asking");
    m.set_cursor(Cursor::Entry(name("a")));
    assert!(tall(&m), "nor when the cursor is on one");
}

#[test]
fn the_footer_offers_to_collapse_an_open_group_and_expand_a_closed_one_and_only_there() {
    let offered = |m: &mut Model| {
        let wide = screen(&render(m, (300, 50))).pop().expect("a footer");
        (wide.contains("- collapse"), wide.contains("= expand"))
    };
    let mut m = fleet_beside(6, &["a", "b"]);
    m.show_view(Tab::Overview);
    m.set_cursor(Cursor::Entry(name("a")));
    assert_eq!(offered(&mut m), (true, false));
    press(&mut m, crossterm::event::KeyCode::Char('-'));
    assert_eq!(offered(&mut m), (false, true));
    m.set_cursor(Cursor::Repo(RepoKey::NoRepo));
    let narrow = screen(&render(&mut m, (80, 24))).pop().expect("a footer");
    assert!(narrow.contains("= expand"), "{narrow}");
    m.set_cursor(Cursor::Entry(name("agent-tui0")));
    assert_eq!(offered(&mut m), (false, false), "one row");
    m.set_cursor(Cursor::Entry(name("a")));
    for tab in [Tab::NeedsYou, Tab::Focus, Tab::Pinned] {
        m.show_view(tab);
        assert_eq!(offered(&mut m), (false, false), "{tab:?}");
    }
}

#[test]
fn a_long_title_is_cut_before_the_counts_time_and_marks_in_every_tab() {
    for (size, view) in SIZES
        .into_iter()
        .flat_map(|size| Tab::ALL.map(|view| (size, view)))
    {
        for task in [LONG, &"週".repeat(200), &"❤️ ".repeat(100)] {
            let mut m = titled(5, task);
            m.set_cursor(Cursor::Entry(name("stats")));
            m.show_view(view);
            m.set_cursor(Cursor::Entry(name("stats")));
            let laid = laid(&mut m, size);
            let lines = texts(&laid.list.lines);
            let context = format!("{size:?}, {view:?}: {lines:?}");
            let start: String = task.chars().take(4).collect();
            let row = lines.iter().find(|l| l.contains(&start));
            let row = row.expect(&context);
            assert!(row.contains("… ↳3 "), "{context}");
            assert!(row.contains(" 1m "), "{context}");
            assert!(row.trim_end().ends_with(MARKED), "{context}");
            assert_eq!(row.contains(PINNED), view != Tab::Pinned, "{context}");
            assert!(
                row.width() < usize::from(laid.list.area.width) - 1,
                "{context}"
            );
        }
    }
}

#[test]
fn a_title_has_no_repo_beside_it_where_others_have_their_repo() {
    for (view, whose) in [
        (Tab::NeedsYou, &["api"][..]),
        (Tab::Pinned, &["api"]),
        (Tab::Overview, &[]),
    ] {
        let task = "pull stats\nfor every repo";
        let mut m = crate::fixtures::pinned_with_and_without_a_repo(task);
        m.show_view(view);
        let lines = texts(&laid(&mut m, (200, 50)).list.lines);
        let beside = |called: &str| {
            let mut rows = lines.iter().filter_map(|line| line.split_once(called));
            let (_, right) = rows.next().expect("listed");
            let words = right.split_whitespace().filter(|word| *word != PINNED);
            words.map(str::to_string).collect::<Vec<_>>()
        };
        assert_eq!(beside("pull stats"), ["1m"], "{view:?}: {lines:?}");
        let agent = [whose, &["1m"]].concat();
        assert_eq!(beside(" auth"), agent, "{view:?}: {lines:?}");
    }
}

#[test]
fn a_title_and_a_name_are_told_apart_in_the_panes_title() {
    for (task, shown) in [(Some("pull stats"), "[0] pull stats"), (None, "[0] stats")] {
        let mut m = crate::fixtures::fleet_doing(1, &[("stats", task)]);
        m.set_cursor(Cursor::Entry(name("stats")));
        let screen = screen(&render(&mut m, (100, 30)));
        assert!(screen[0].contains(shown), "{}", screen[0]);
    }
}

#[test]
fn a_box_has_the_start_of_a_title_it_has_room_for_and_a_status_line_a_short_one() {
    let short = "pull last week's github…";
    let longer = "pull last week's github stats for all";
    for size in SIZES {
        let mut m = titled(1, LONG);
        m.set_cursor(Cursor::Entry(name("stats")));
        m.overlay = Overlay::Talk(Recipient::Agent(name("stats")));
        let shown = screen(&render(&mut m, size)).join("\n");
        assert!(shown.contains(&format!("Send to {longer}")), "{shown}");
        press(&mut m, crossterm::event::KeyCode::Esc);
        press(&mut m, crossterm::event::KeyCode::Char('E'));
        let said = &m.status.as_ref().expect("a status").text;
        assert_eq!(*said, format!("reading the scrollback of {short}"));
        assert_eq!(m.called(&name("stats")).ongoing(), short);
        assert_eq!(m.called(&name("gone")).ongoing(), "gone…");
    }
    let mut m = crate::fixtures::fleet_doing(1, &[("stats", Some(LONG))]);
    m.set_cursor(Cursor::Entry(name("stats")));
    press(&mut m, crossterm::event::KeyCode::Char('E'));
    let shown = screen(&render(&mut m, (246, 50)));
    let bar = shown.last().expect("a status bar");
    assert!(bar.contains(&format!("scrollback of {short}")), "{bar}");
}

#[test]
fn moving_the_selection_never_changes_a_cards_height() {
    for size in SIZES {
        for agents in FLEETS {
            let mut m = fleet(agents);
            m.show_view(Tab::Overview);
            render(&mut m, size);
            for _ in 0..agents.min(12) {
                let before = heights(&m);
                m.move_in_panel(1);
                render(&mut m, size);
                for (cursor, height) in &heights(&m) {
                    if let Some(was) = before.get(cursor) {
                        assert_eq!(was, height, "{size:?}, {agents} agents: {cursor:?}");
                    }
                }
            }
        }
    }
}

#[test]
fn the_tier_holds_while_agents_change_state() {
    for ((_, height), view) in SIZES
        .into_iter()
        .flat_map(|size| Tab::ALL.map(|view| (size, view)))
    {
        let rows = usize::from(list_room(height - 1));
        let mut m = fleet(20);
        m.show_view(view);
        let before = tier(m.extent(), rows);
        let everyone_done: HashMap<_, _> = m
            .snapshot()
            .expect("succeeds")
            .entries()
            .map(|(_, e)| (e.name().clone(), reported(State::Done { summary: None }, 5)))
            .collect();
        m.activities = Some(everyone_done);
        m.revalidate();
        assert_eq!(tier(m.extent(), rows), before, "{rows} rows, {view:?}");
    }
}

/// The selected tab of each panel, and one that isn't selected.
const TITLES: [(&str, &str, &str); 3] = [
    ("[1]", "Agents", "Pinned"),
    ("[2]", "Activity", "Commands"),
    ("[3]", "Files", "Branches"),
];

#[test]
fn only_the_selected_tab_of_the_panel_with_the_keys_has_the_accent() {
    use crate::model::Origin;
    use crate::palette::Secondary;
    use ratatui::style::Color;
    let dims = [Secondary::Faint, Secondary::Colour(Color::Rgb(1, 2, 3))];
    for dim in dims {
        let mut m = fleet(8);
        m.palette.dim = dim;
        m.show_view(Tab::Overview);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        for (focus, at) in [
            (Focused::Agents, Some("[1]")),
            (Focused::activity(), Some("[2]")),
            (Focused::Changes, Some("[3]")),
            (Focused::Main(Origin::Changes, None), None),
        ] {
            m.panel = focus;
            let terminal = render(&mut m, (200, 50));
            let look = |panel: &str, word: &str| {
                let rows = screen(&terminal);
                let (y, row) = rows
                    .iter()
                    .enumerate()
                    .find(|(_, row)| row.contains(panel))
                    .unwrap_or_else(|| panic!("{panel} in\n{}", rows.join("\n")));
                let at = row.find(word).unwrap_or_else(|| panic!("{word} in {row}"));
                let x = row[..at].width();
                let cell = &terminal.backend().buffer()[(
                    u16::try_from(x).expect("fits"),
                    u16::try_from(y).expect("fits"),
                )];
                (cell.fg, cell.modifier)
            };
            for (panel, selected, other) in TITLES {
                let expected = if at == Some(panel) {
                    m.palette.accent
                } else {
                    Color::Reset
                };
                assert_eq!(
                    look(panel, selected),
                    (expected, Modifier::BOLD),
                    "{selected} with the keys in {at:?}, {dim:?}"
                );
                let secondary = match dim {
                    Secondary::Faint => (Color::Reset, Modifier::DIM),
                    Secondary::Colour(colour) => (colour, Modifier::empty()),
                };
                assert_eq!(
                    look(panel, other),
                    secondary,
                    "{other} with the keys in {at:?}, {dim:?}"
                );
            }
        }
    }
}

#[test]
fn the_title_strip_follows_the_width_not_the_selection() {
    let mut m = fleet(8);
    m.set_cursor(Cursor::Entry(name("helpcentre0")));
    let text = |spans: &[Span<'_>]| spans.iter().map(|s| s.content.as_ref()).collect::<String>();
    assert_eq!(m.needs_you().len(), 3);
    assert_eq!(
        text(&super::super::super::sidebar_title(&m, bold(), 40)),
        "[1] helpcentre0"
    );
    assert_eq!(
        text(&super::super::super::sidebar_title(&m, bold(), 41)),
        "[1] Inbox 3 · Agents · helpcent… · Pinned"
    );
    assert_eq!(
        text(&super::super::super::sidebar_title(&m, bold(), 43)),
        "[1] Inbox 3 · Agents · helpcentre0 · Pinned"
    );
    m.show_view(Tab::Overview);
    assert_eq!(
        text(&super::super::super::sidebar_title(&m, bold(), 40)),
        "[1] Agents"
    );
    m.show_view(Tab::Pinned);
    assert_eq!(
        text(&super::super::super::sidebar_title(&m, bold(), 40)),
        "[1] Pinned"
    );
    m.show_view(Tab::NeedsYou);
    assert_eq!(
        text(&super::super::super::sidebar_title(&m, bold(), 40)),
        "[1] Inbox 3"
    );
    for width in [40, 41, 43] {
        let before = text(&super::super::super::sidebar_title(&m, bold(), width)).contains('·');
        m.set_cursor(Cursor::Entry(name("agent-tui1")));
        let after = text(&super::super::super::sidebar_title(&m, bold(), width)).contains('·');
        assert_eq!(before, after, "{width} wide");
    }
}

fn after_gutter(line: &str) -> String {
    line.chars().skip(1).collect()
}

#[test]
fn repo_children_are_indented_under_their_repo() {
    let mut m = fleet(8);
    m.show_view(Tab::Overview);
    let lines = texts(&laid(&mut m, (200, 50)).list.lines);
    let repo = lines
        .iter()
        .position(|l| l.contains("▾ agent-tui0"))
        .expect("succeeds");
    assert!(
        after_gutter(&lines[repo + 1]).starts_with("  ") && lines[repo + 1].contains("agent-tui0"),
        "{}",
        lines.join("\n")
    );
    assert!(
        after_gutter(&lines[repo + 2]).starts_with("    "),
        "line 2 sits under the name"
    );
    let helpcentre = lines
        .iter()
        .position(|l| l.contains("▾ helpcentre0"))
        .expect("listed under its repo, waiting or not");
    assert!(
        after_gutter(&lines[helpcentre + 1]).starts_with("  ◆ helpcentre0"),
        "{}",
        lines.join("\n")
    );
}

#[test]
fn a_subagent_nobody_has_heard_from_shows_a_frozen_spinner_not_a_turning_one() {
    use agent_core::activity::{Launch, STALE_AFTER, Waiting};
    use std::time::Duration;
    let began = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
    let subagent = agent_core::activity::Subagent::running(
        "general-purpose",
        Some("QA pass".into()),
        Launch::Background,
        began,
    );
    let row = |now| {
        let liveness = subagent.liveness(now, Waiting::Off);
        super::super::tree(&[(&subagent, liveness)], Form::Long, 60, now, None)[0].to_string()
    };
    let turning = began + Duration::from_millis(100);
    assert!(
        row(turning).contains(crate::view::SPINNER[1]),
        "{}",
        row(turning)
    );
    let quiet = began + STALE_AFTER + Duration::from_millis(1100);
    let frozen = row(quiet);
    assert!(
        frozen.contains(crate::view::SPINNER[0]) && !frozen.contains('✓'),
        "{frozen}"
    );
}

#[test]
fn a_starting_agent_says_so_on_its_second_line_and_never_thinking() {
    let now = SystemTime::now();
    let status = AgentStatus::Starting { since: now };
    let gist = Gist::of(&status, now, now, None).expect("a starting agent has a second line");
    assert_eq!(said(&gist, Form::Long, 40).0, STARTING);
    assert_eq!(gist.message().as_deref(), Some(STARTING));
}

#[test]
fn a_selected_agent_that_stops_needing_you_keeps_its_row_when_the_list_scrolls() {
    let size = (80, 24);
    let mut m = fleet(80);
    m.show_view(Tab::Overview);
    render(&mut m, size);
    let agent = name("auth-refresh-2");
    m.set_cursor(Cursor::Entry(agent.clone()));
    render(&mut m, size);
    let row = |m: &Model| {
        m.areas
            .rows
            .iter()
            .find(|(_, c)| c.entry_name() == Some(&agent))
            .map(|(y, _)| *y)
    };
    let before = row(&m);
    assert!(before.is_some());
    let mut activities = m.activities.clone().expect("succeeds");
    activities.insert(agent.clone(), reported(State::Idle, 1));
    m.activities = Some(activities);
    m.revalidate();
    assert_eq!(m.cursor(), Some(&Cursor::Entry(agent.clone())));
    render(&mut m, size);
    assert_eq!(row(&m), before);
}

#[test]
fn the_agent_panel_shows_state_tree_and_staleness() {
    let mut m = fleet(8);
    m.show_view(Tab::Overview);
    let mut activities = m.activities.clone().expect("succeeds");
    activities.insert(
        name("payroll-fix-3"),
        reported(State::Working { tools: Vec::new() }, 400),
    );
    m.activities = Some(activities);
    let list = laid(&mut m, (200, 50)).list.lines;
    let failed = texts(&list)
        .iter()
        .position(|l| l.contains("! rate-limit-1"))
        .expect("succeeds");
    assert_eq!(texts(&list)[failed + 1].trim(), "rate limited");
    let stale = list
        .iter()
        .find(|l| text(l).contains("payroll-fix-3"))
        .expect("succeeds");
    let time: Vec<_> = stale.spans.iter().rev().take(2).collect();
    assert_eq!(time[0].content, "?");
    assert_eq!(time[0].style.fg, Some(Color::Yellow));
    assert_eq!(time[1].content, "6m");

    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    let lines = agent_lines(&laid(&mut m, (200, 50)));
    assert!(
        lines[0].trim_start().starts_with("› go"),
        "the card already says what it's doing, so the prompt leads\n{}",
        lines.join("\n")
    );
    let tree: Vec<&String> = lines
        .iter()
        .filter(|l| l.trim_start().starts_with(['├', '└']))
        .collect();
    assert_eq!(tree.len(), 3, "{}", lines.join("\n"));
    assert!(
        tree[2].contains("Adversarial review: modelli…  general-purpose  30s"),
        "{}",
        tree[2]
    );
    assert!(
        tree[0].contains("general-purpose") && tree[0].trim_end().ends_with("50s"),
        "a subagent with no description shows its kind in the description column\n{}",
        tree[0]
    );
}

#[test]
fn the_keymap_reads_a_subagent_row_exactly_when_one_is_selected() {
    let reads_subagent =
        |m: &Model| crate::keymap::Situation::of(m).reading == crate::keymap::Reading::Subagent;
    let mut m = fleet(8);
    m.show_view(Tab::Overview);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    m.panel = Focused::activity();
    m.point_at_subagent("s1");
    assert!(m.subagent_selected().is_some());
    assert!(reads_subagent(&m));
    m.activities
        .as_mut()
        .expect("loaded")
        .remove(&name("obs-layout-4"));
    assert!(m.subagent_selected().is_none());
    assert!(!reads_subagent(&m));
}

#[test]
fn the_activity_panel_is_a_row_for_the_activity_then_one_per_subagent() {
    let mut m = fleet(8);
    m.show_view(Tab::Overview);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    let first = laid(&mut m, (200, 50));
    let lines = agent_lines(&first);
    assert!(
        lines[0].trim_start().starts_with("› go"),
        "{}",
        lines.join("\n")
    );
    assert!(lines[1].trim_start().starts_with('├'));
    assert!(lines[3].trim_start().starts_with('└'));
    assert_eq!(lines.len(), 4, "{}", lines.join("\n"));
    assert!(
        !lines.iter().any(|l| l.contains('▌')),
        "no cursor mark while [1] has the keys"
    );

    m.panel = Focused::activity();
    let lines = agent_lines(&laid(&mut m, (200, 50)));
    assert!(
        lines[0].starts_with('▌'),
        "the cursor starts on the activity\n{}",
        lines.join("\n")
    );
    m.point_at_subagent("s1");
    let lines = agent_lines(&laid(&mut m, (200, 50)));
    assert!(lines[2].starts_with('▌'), "{}", lines.join("\n"));
    assert_eq!(lines.iter().filter(|l| l.starts_with('▌')).count(), 1);

    m.point_at_subagent("s0");
    for height in [14, 16, 20] {
        let lines = agent_lines(&laid(&mut m, (80, height)));
        assert!(
            lines.iter().any(|l| l.starts_with('▌') && l.contains('└')),
            "{height} rows: the cursor's row stays in view\n{}",
            lines.join("\n")
        );
    }
}

#[test]
fn the_needs_you_tab_names_each_repo_and_keeps_the_pin_and_the_mark() {
    let mut m = fleet(8);
    m.show_view(Tab::NeedsYou);
    m.track(&name("rate-limit-1")).mark = crate::marks::Mark::Marked;
    let rows = screen(&render(&mut m, (200, 50)));
    let card = |agent: &str| {
        rows.iter()
            .skip(1)
            .find(|r| r.contains(agent))
            .and_then(|r| r.split("││").next())
            .map(|r| r.trim_end_matches('│').trim_end().to_string())
            .expect("listed")
    };
    assert!(rows[0].contains("Inbox 3"), "{rows:#?}");
    assert!(card("helpcentre0").ends_with(PINNED), "{rows:#?}");
    assert!(card("rate-limit-1").ends_with('+'), "{rows:#?}");
    assert!(card("auth-refresh-2").contains("helpcentre0"), "{rows:#?}");
}

#[test]
fn a_needs_you_row_whose_agent_was_seen_stays_and_is_dim() {
    let mut m = fleet(8);
    m.show_view(Tab::NeedsYou);
    let seen = name("auth-refresh-2");
    let mut activities = m.activities.clone().expect("reported");
    activities.insert(seen.clone(), reported(State::Idle, 1));
    m.activities = Some(activities);
    let lines = laid(&mut m, (200, 50)).list.lines;
    let card = lines
        .iter()
        .find(|l| text(l).contains(seen.as_str()))
        .expect("still listed");
    assert!(
        card.spans.iter().skip(1).all(|s| s.style == dim()),
        "{card:?}"
    );
    let waiting = lines
        .iter()
        .find(|l| text(l).contains("rate-limit-1"))
        .expect("listed");
    assert!(
        waiting.spans.iter().any(|s| s.style != dim()),
        "{waiting:?}"
    );
}

#[test]
fn a_collapsed_repo_counts_who_needs_you_by_glyph() {
    let mut m = fleet(80);
    m.show_view(Tab::Overview);
    m.move_to_edge(crate::model::Edge::Last);
    let lines = texts(&laid(&mut m, (80, 24)).list.lines);
    let collapsed: Vec<&String> = lines.iter().filter(|l| l.contains('▸')).collect();
    assert!(
        collapsed.iter().any(|l| l.contains("◆ 1  ! 1  ✓ 1")),
        "{}",
        lines.join("\n")
    );
    let truncated: Vec<&&String> = collapsed.iter().filter(|l| l.contains('…')).collect();
    assert!(!truncated.is_empty(), "{}", lines.join("\n"));
    assert!(
        truncated
            .iter()
            .all(|l| !l.contains('●') && !l.contains('○')),
        "the settled counts yield before the name does:\n{}",
        lines.join("\n")
    );
}

#[test]
fn a_marked_card_carries_the_mark_on_its_right() {
    let mut m = fleet(8);
    m.set_cursor(Cursor::Entry(name("rate-limit-1")));
    m.track(&name("payroll-fix-3")).mark = crate::marks::Mark::Marked;
    let rows = screen(&render(&mut m, (120, 40)));
    let card = |agent: &str| {
        rows.iter()
            .find(|r| r.contains(agent))
            .and_then(|r| r.split("││").next())
            .map(|r| r.trim_end_matches('│').trim_end().to_string())
            .expect("listed")
    };
    assert!(card("payroll-fix-3").ends_with('+'), "{rows:#?}");
    assert!(!card("auth-refresh-2").ends_with('+'), "{rows:#?}");
}

#[test]
fn a_main_checkout_on_a_branch_is_named_by_its_repo_under_its_repo() {
    let mut m = crate::fixtures::main_checkout_on_a_feature_branch();
    m.show_view(Tab::Overview);
    let lines = texts(&laid(&mut m, (120, 30)).list.lines);
    let main = lines
        .iter()
        .find(|l| l.contains("chore/enums"))
        .unwrap_or_else(|| panic!("listed\n{}", lines.join("\n")));
    assert!(main.contains("api chore/enums"), "{}", lines.join("\n"));
    assert!(after_gutter(main).starts_with("  "), "{}", lines.join("\n"));
}

#[test]
fn a_pinned_main_checkout_is_named_by_its_repo_then_its_branch() {
    let mut m = crate::fixtures::pinned_main_checkouts();
    m.show_view(Tab::Pinned);
    let rows = screen(&render(&mut m, (120, 30)));
    for repo in ["api", "web"] {
        let row = rows
            .iter()
            .skip(1)
            .find(|r| r.contains(&format!("{repo} main")))
            .unwrap_or_else(|| panic!("{repo} listed by name\n{rows:#?}"));
        let card = row.split("││").next().expect("a card");
        assert_eq!(card.matches(repo).count(), 1, "{rows:#?}");
    }
}

#[test]
fn a_pinned_card_carries_the_pin_on_its_right_outside_the_pinned_tab() {
    let mut m = fleet(8);
    let pinned: Vec<String> = m
        .snapshot()
        .expect("snapshot")
        .pinned()
        .iter()
        .map(|(_, entry)| entry.label().to_string())
        .collect();
    assert!(!pinned.is_empty(), "the fleet pins someone");
    m.show_view(Tab::Overview);
    let rows = screen(&render(&mut m, (120, 40)));
    let listed = |label: &str| {
        rows.iter()
            .find(|r| r.contains(label) && !r.contains('▾') && !r.contains('▸'))
            .and_then(|r| r.split("││").next())
            .map(|r| r.trim_end_matches('│').trim_end().to_string())
            .expect("listed")
    };
    for label in &pinned {
        assert!(listed(label).ends_with(PINNED), "{label}\n{rows:#?}");
    }
    assert!(!listed("rate-limit-1").contains(PINNED), "{rows:#?}");
}

#[test]
fn focusing_a_lower_panel_keeps_the_selected_agent_visible() {
    let mut m = fleet(20);
    m.show_view(Tab::Overview);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    let before = laid(&mut m, (80, 24));
    assert!(
        before
            .list
            .lines
            .iter()
            .any(|l| text(l).contains("obs-layout-4")),
        "selected agent shows when [1] is focused"
    );
    m.panel = Focused::activity();
    let shrunk = laid(&mut m, (80, 24));
    assert!(
        shrunk.list.area.height < before.list.area.height,
        "[1] shrinks when [2] takes focus"
    );
    assert!(
        shrunk
            .list
            .lines
            .iter()
            .any(|l| text(l).contains("obs-layout-4")),
        "selected agent stays visible in shrunk [1]"
    );
    m.panel = Focused::Agents;
    let after = laid(&mut m, (80, 24));
    assert_eq!(after.list.area.height, before.list.area.height);
    assert!(
        after
            .list
            .lines
            .iter()
            .any(|l| text(l).contains("obs-layout-4")),
        "selected agent stays visible when returning to [1]"
    );
}

#[test]
fn shared_rows_keep_the_counts_aligned_and_git_errors_are_one_row() {
    let facts = facts();
    let fleet_model = fleet(8);
    let (_, entry) = fleet_model
        .snapshot()
        .expect("loaded")
        .entry(&name("auth-refresh-2"))
        .expect("in the fleet");
    let shared = HashMap::from([(PathBuf::from("logo.png"), vec![entry])]);
    let lines = texts(&changes(&flat(&facts), &shared, 34, 4, None));
    let column = |line: &str, at: &str| {
        line.find(at)
            .map(|byte| line[..byte].chars().count())
            .expect("the count is there")
    };
    assert_eq!(
        column(&lines[0], "+98"),
        column(&lines[2], "bin"),
        "{}",
        lines.join("\n")
    );
    assert!(lines[2].contains("∩ bin") && !lines[0].contains('∩'));

    let mut m = fleet(8);
    m.set_cursor(Cursor::Entry(name("rate-limit-1")));
    m.track(&name("rate-limit-1")).facts = None;
    m.set_facts(
        &name("rate-limit-1"),
        Err(Cause::message("fatal: not a repo\nmore".into())),
    );
    let laid = laid(&mut m, (200, 50));
    let ChangesPanel { panel, title, .. } = panel_3(&laid);
    assert_eq!(texts(&panel.lines), [" git: fatal: not a repo"]);
    assert!(total(title).is_none(), "nothing was counted");
}

#[test]
fn an_empty_needs_you_tab_says_so_and_keeps_the_lower_panels_on_the_agent_before() {
    let mut m = fleet(8);
    m.activities = Some(HashMap::new());
    m.show_view(Tab::Overview);
    m.set_cursor(Cursor::Entry(name("rate-limit-1")));
    let before = laid(&mut m, (200, 50));
    m.cycle_view(crate::model::Direction::Back);
    assert!(m.needs_you().is_empty(), "nothing waits");
    let after = laid(&mut m, (200, 50));
    assert_eq!(texts(&after.list.lines), ["Nothing needs you"]);
    assert!(!agent_lines(&before).is_empty(), "[2] shows the agent");
    assert_eq!(agent_lines(&after), agent_lines(&before));
    let changes = |laid: &Laid| laid.changes.as_ref().map(|c| texts(&c.panel.lines));
    assert!(changes(&before).is_some(), "[3] shows the agent");
    assert_eq!(changes(&after), changes(&before));
}

#[test]
fn focus_lists_only_its_repo_whoever_needs_you_elsewhere() {
    let mut m = fleet(8);
    m.set_cursor(Cursor::Entry(name("agent-tui0")));
    assert!(!m.needs_you().is_empty(), "the fleet has agents waiting");
    let lines = texts(&laid(&mut m, (200, 50)).list.lines);
    assert!(
        !lines
            .iter()
            .any(|l| l.contains("Needs you") || l.contains("rate-limit-1")),
        "{}",
        lines.join("\n")
    );
}

#[test]
fn a_hidden_panel_hands_focus_back_to_the_list() {
    let mut m = fleet(8);
    m.set_cursor(Cursor::Entry(name("rate-limit-1")));
    m.enter_changes_at(9);
    let clamped = laid(&mut m, (200, 50));
    assert_eq!(clamped.focus, Focused::Changes);
    assert_eq!(m.changes_row(), Some(0), "one file, so the last row");
    let short = laid(&mut m, (80, 9));
    assert!(short.changes.is_none(), "no room for [3]");
    assert_eq!(short.focus, Focused::Agents);
}
