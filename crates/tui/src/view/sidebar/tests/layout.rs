use super::*;

#[test]
fn accordion_heights_at_48_and_24_rows() {
    // Sparse content: all panels fit their defaults, so switching focus never jumps.
    let sparse = [3, 1, 1];
    assert_eq!(sidebar_heights(47, 0, false, sparse), [19, 10, 18]);
    assert_eq!(sidebar_heights(47, 1, false, sparse), [19, 10, 18]);
    assert_eq!(sidebar_heights(47, 2, false, sparse), [19, 10, 18]);

    assert_eq!(sidebar_heights(23, 0, false, sparse), [9, 5, 9]);
    assert_eq!(sidebar_heights(23, 1, false, sparse), [9, 5, 9]);
    assert_eq!(sidebar_heights(23, 2, false, sparse), [9, 5, 9]);

    // Overflowing focused panel expands up to ~48%, borrowing spare space first.
    assert_eq!(sidebar_heights(47, 2, false, [3, 1, 25]), [14, 10, 23]);
    assert_eq!(sidebar_heights(47, 0, false, [22, 2, 1]), [23, 10, 14]);
    assert_eq!(sidebar_heights(23, 2, false, [3, 1, 12]), [7, 5, 11]);

    for h in 9..=80 {
        for focused in 0..3 {
            for no_repo in [false, true] {
                for content in [[1, 1, 1], [30, 20, 30], [2, 20, 2]] {
                    let got = sidebar_heights(h, focused, no_repo, content);
                    assert_eq!(
                        got.iter().sum::<usize>(),
                        h,
                        "h={h} focused={focused} no_repo={no_repo}: {got:?}"
                    );
                    assert!(
                        got.iter().all(|&p| p >= PANEL_MIN),
                        "h={h} focused={focused} no_repo={no_repo}: {got:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn accordion_heights_for_no_repo_compact_git_panel_to_three_rows() {
    let sparse = [3, 1, 1];
    assert_eq!(sidebar_heights(47, 0, true, sparse), [26, 18, 3]);
    assert_eq!(sidebar_heights(47, 1, true, sparse), [26, 18, 3]);

    // When [2] overflows its 18-row share, focusing [2] borrows from [1]'s spare space.
    let busy_activity = sidebar_heights(47, 1, true, [3, 24, 1]);
    assert_eq!(busy_activity[2], 3);
    assert_eq!(busy_activity[0] + busy_activity[1], 44);
    assert_eq!(busy_activity[1], 26);

    let h23 = sidebar_heights(23, 0, true, sparse);
    assert_eq!(h23, [12, 8, 3]);
}

#[test]
fn tiny_screens_never_panic_and_fill_height() {
    for h in 0..9 {
        for focused in 0..3 {
            for no_repo in [false, true] {
                let got = sidebar_heights(h, focused, no_repo, [5, 5, 5]);
                assert_eq!(got.iter().sum::<usize>(), h, "h={h}: {got:?}");
            }
        }
    }
}

#[test]
fn stepping_into_main_preserves_origin_panel_height() {
    use crate::model::{ActivityRow, Origin};

    let mut m = fleet(8);
    m.set_cursor(Cursor::Entry(name("payroll-fix-3")));

    let cases = [
        (
            Focused::activity(),
            Focused::Main(
                Origin::Activity {
                    offset: 0,
                    row: ActivityRow::Main,
                },
                None,
            ),
        ),
        (Focused::Changes, Focused::Main(Origin::Changes, None)),
    ];

    for (panel, main) in cases {
        let on = format!("{panel:?}");
        m.panel = panel;
        let before = laid(&mut m, (120, 48));
        let before_h = [
            usize::from(before.list.area.height),
            usize::from(panel_2(&before).panel.area.height),
            usize::from(panel_3(&before).panel.area.height),
        ];
        assert_eq!(before_h.iter().sum::<usize>(), 47, "{on}");

        m.panel = main;
        let after = laid(&mut m, (120, 48));
        let after_h = [
            usize::from(after.list.area.height),
            usize::from(panel_2(&after).panel.area.height),
            usize::from(panel_3(&after).panel.area.height),
        ];
        assert_eq!(
            after_h, before_h,
            "entering [0] from {on} must not jump the sidebar"
        );
    }
}

#[test]
fn every_sidebar_panel_renders_bottom_right_position_counter() {
    let mut m = fleet(8);
    let who = name("auth-refresh-2");
    m.set_cursor(Cursor::Entry(who.clone()));
    m.set_test_facts(&who, Ok(crate::fixtures::unchanged()));

    let shown = screen(&render(&mut m, (120, 48))).join("\n");
    assert!(shown.contains("2 of 5─╯"), "agents:\n{shown}");
    assert!(shown.contains("1 of 1─╯"), "activity:\n{shown}");
    assert!(
        shown.contains("0 of 0─╯"),
        "empty [3] shows 0 of 0:\n{shown}"
    );

    let mut with_changes = fleet(8);
    let who2 = name("payroll-fix-3");
    with_changes.set_cursor(Cursor::Entry(who2));
    with_changes.enter_changes_at(1);
    let laid_c = laid(&mut with_changes, (120, 48));
    assert_eq!(panel_2(&laid_c).count, Count::of(1, 1));
    assert!(panel_3(&laid_c).count.total >= 2);
    assert_eq!(panel_3(&laid_c).count.pos, 2);
    let shown2 = screen(&render(&mut with_changes, (120, 48))).join("\n");
    assert!(
        shown2.contains(&format!(
            "{} of {}─╯",
            panel_3(&laid_c).count.pos,
            panel_3(&laid_c).count.total
        )),
        "{shown2}"
    );

    let mut one_off = fleet_beside(2, &["solo"]);
    one_off.show_view(Tab::Overview);
    one_off.set_cursor(Cursor::Entry(name("solo")));
    let laid_one_off = laid(&mut one_off, (120, 48));
    assert_eq!(panel_3(&laid_one_off).count, Count::EMPTY);
    assert_eq!(panel_3(&laid_one_off).panel.area.height, 3);
}

#[test]
fn the_tier_gives_second_lines_while_the_list_fits() {
    assert_eq!(tier(Extent { rows: 19, live: 7 }, 36), Tier::Two);
    assert_eq!(
        tier(Extent { rows: 31, live: 18 }, 41),
        Tier::Waiting { spare: 10 }
    );
    assert_eq!(tier(Extent { rows: 41, live: 3 }, 41), Tier::One);
    assert_eq!(tier(Extent { rows: 0, live: 0 }, 4), Tier::Two);
}

#[test]
fn the_list_room_matches_focused_accordion_height() {
    assert_eq!(list_room(47), 17);
    assert_eq!(list_room(23), 7);
    assert_eq!(list_room(10), 2);
    assert_eq!(list_room(4), 2);
}

#[test]
fn second_lines_keep_a_paths_end_and_a_commands_start() {
    let path = Target::Path("src/payroll/rules/calc.ts".into());
    let edit = Gist::Tool {
        name: "Edit",
        target: Some(&path),
    };
    assert_eq!(
        said(&edit, Form::Long, 20),
        ("Edit  …rules/calc.ts".to_string(), Shown::Cut)
    );
    assert_eq!(
        said(&edit, Form::Short, 20),
        ("Edit calc.ts".to_string(), Shown::Cut)
    );
    let command = Target::Text("pnpm test --filter triage".into());
    let bash = Gist::Tool {
        name: "Bash",
        target: Some(&command),
    };
    assert_eq!(
        said(&bash, Form::Long, 20),
        ("Bash  pnpm test --f…".to_string(), Shown::Cut)
    );
    let delegating = Gist::Delegating {
        subagents: n(1),
        quiet: "22s".into(),
    };
    assert_eq!(
        said(&delegating, Form::Long, 40).0,
        "↳1 subagent · quiet 22s"
    );
    assert_eq!(delegating.message(), None, "the tree says more");
}

#[test]
fn a_finished_activity_reads_its_first_line_and_says_all_of_it() {
    let done = Gist::Done(Some("## **Done**\n\nAdded `retry`.\nTests pass."));
    assert_eq!(
        said(&done, Form::Long, 40),
        ("Done".to_string(), Shown::Cut)
    );
    assert_eq!(
        done.message().as_deref(),
        Some("Done\n\nAdded retry.\nTests pass."),
        "[0] shows all of it"
    );
    assert_eq!(
        said(&Gist::Failed(&Failure::RateLimit), Form::Short, 24),
        ("rate limited".to_string(), Shown::Whole)
    );
}

#[test]
fn every_size_and_fleet_fits_its_column() {
    let panels = || [Focused::Agents, Focused::activity(), Focused::Changes];
    for size in SIZES {
        for (agents, folders) in FLEETS
            .into_iter()
            .flat_map(|agents| [(agents, &[][..]), (agents, &["pull-stats"][..])])
        {
            for (view, panel) in Tab::ALL
                .into_iter()
                .flat_map(|view| panels().map(|panel| (view, panel)))
            {
                let mut m = fleet_beside(agents, folders);
                m.show_view(view);
                m.panel = panel.clone();
                let context =
                    format!("{size:?}, {agents} agents, {folders:?}, {view:?}, {panel:?}");
                let laid = laid(&mut m, size);
                let column = column(&m, size);
                let mut panels = vec![&laid.list];
                panels.extend(laid.agent.as_ref().map(|a| &a.panel));
                panels.extend(laid.changes.as_ref().map(|c| &c.panel));
                let focused_lower = match laid.focus {
                    Focused::Agents | Focused::Main(..) => None,
                    Focused::Agent { .. } => Some(1),
                    Focused::Changes => Some(2),
                };
                let mut y = column.y;
                for (i, panel) in panels.into_iter().enumerate() {
                    let may_collapse = i > 0 && focused_lower != Some(i);
                    assert!(
                        may_collapse || panel.area.height >= 2,
                        "{context}: panel {i} is {} tall",
                        panel.area.height
                    );
                    assert_eq!(panel.area.y, y, "{context}: panels stack");
                    let collapsed = panel.area.height == 1 && panel.lines.is_empty();
                    assert!(
                        collapsed || panel.lines.len() + 2 <= usize::from(panel.area.height),
                        "{context}: {} lines in {:?}",
                        panel.lines.len(),
                        panel.area
                    );
                    for line in &panel.lines {
                        assert!(
                            line.width() < usize::from(column.width) - 1,
                            "{context}: {:?} is too wide",
                            text(line)
                        );
                    }
                    y += panel.area.height;
                }
                assert_eq!(y, column.y + column.height, "{context}: the panels fill it");
                if agents > 0 {
                    assert!(
                        texts(&laid.list.lines).iter().any(|l| l.starts_with('▌')),
                        "{context}: the selection shows"
                    );
                }
            }
        }
    }
}
