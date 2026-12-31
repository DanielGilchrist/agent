use super::*;

#[test]
fn the_restart_confirmations_fit_every_size_and_name_their_keys() {
    for size in SIZES {
        let screen = |overlay: fn(&Model) -> Overlay| {
            let mut m = fleet(8);
            m.overlay = overlay(&m);
            let terminal = render(&mut m, size);
            let buffer = terminal.backend().buffer();
            (0..buffer.area.height)
                .map(|y| {
                    (0..buffer.area.width)
                        .map(|x| buffer[(x, y)].symbol().to_string())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let one = screen(restart_of_a_busy_agent);
        for wanted in [
            "Restart payroll-fix?",
            "working",
            "its window disconnects",
            "y/⏎ restart",
            "n/Esc cancel",
        ] {
            assert!(one.contains(wanted), "{wanted:?} at {size:?}\n{one}");
        }
        let switch = screen(switch_of_a_busy_agent);
        for wanted in [
            "Switch payroll-fix?",
            "working",
            "The activity stops. agy starts.",
            "its window disconnects",
            " y switch",
            "n/Esc cancel",
        ] {
            assert!(switch.contains(wanted), "{wanted:?} at {size:?}\n{switch}");
        }
        let all = screen(restart_of_the_fleet);
        for wanted in [
            "Restart 8 · stop 1 exited · 7 busy",
            "+2 more busy",
            "1 idle",
            "1 exited stop their fake",
            "y restart 9",
            "i idle only (2)",
            "n/Esc cancel",
        ] {
            assert!(all.contains(wanted), "{wanted:?} at {size:?}\n{all}");
        }
    }
}

fn kill_of_the_marked(m: &Model) -> Overlay {
    let running = |agent: &str| {
        m.snapshot()
            .and_then(|s| s.entry(&name(agent)))
            .and_then(|(_, e)| match m.reach(e) {
                crate::model::Reach::Other { kill, .. } => kill,
                _ => None,
            })
            .expect("live")
    };
    Overlay::Confirm(crate::model::Confirm::MarkedKills(crate::marks::Bulk {
        go: crate::marks::Several::of([running("payroll-fix-3"), running("obs-layout-4")])
            .expect("two"),
        skipped: vec![crate::marks::Skipped {
            name: name("leave-request-7"),
            why: Cause::message("not running".into()),
        }],
    }))
}

#[test]
fn the_bulk_boxes_fit_every_size_and_name_whom_they_act_on() {
    for size in SIZES {
        let screen = |overlay: fn(&Model) -> Overlay| {
            let mut m = fleet(8);
            for agent in ["obs-layout-4", "payroll-fix-3"] {
                m.track(&name(agent)).mark = crate::marks::Mark::Marked;
            }
            m.overlay = overlay(&m);
            screen(&render(&mut m, size)).join("\n")
        };
        let restart = screen(restart_of_the_marked);
        for wanted in [
            "Restart 2 marked?",
            "payroll-fix  working",
            "its window disconnects",
            "docs-sweep  idle",
            "  helpcentre0  skipped · this TUI runs in it",
            "y/⏎ restart 2",
            "n/Esc cancel",
            "2 marked",
        ] {
            assert!(
                restart.contains(wanted),
                "{wanted:?} at {size:?}\n{restart}"
            );
        }
        let kill = screen(kill_of_the_marked);
        for wanted in [
            "Kill 2 marked",
            "leave-request-7  skipped · not running",
            "y/⏎ kill 2",
        ] {
            assert!(kill.contains(wanted), "{wanted:?} at {size:?}\n{kill}");
        }
        let send = screen(|m| Overlay::Broadcast(m.marks().expect("two are marked")));
        assert!(
            send.contains("Send to 2 · "),
            "the box names how many at {size:?}\n{send}"
        );
        assert!(send.contains("⏎ send"), "{size:?}\n{send}");
    }
}

#[test]
fn the_send_box_names_the_marked_agents_it_would_skip() {
    let sending = |marked: &[&str], size| {
        let mut m = fleet(10);
        for agent in marked {
            m.track(&name(agent)).mark = crate::marks::Mark::Marked;
        }
        m.overlay = Overlay::Broadcast(m.marks().expect("marked"));
        screen(&render(&mut m, size)).join("\n")
    };
    for size in SIZES {
        let one = sending(&["rate-limit-1", "helpcentre0"], size);
        assert!(
            one.contains("helpcentre0 is asking · skipped"),
            "{size:?}\n{one}"
        );
        assert_eq!(one.matches("skipped").count(), 1, "{size:?}\n{one}");
        assert!(one.contains("│ › "), "{size:?}\n{one}");
    }
    let many = [
        "auth-refresh-2",
        "docs-sweep-6",
        "helpcentre0",
        "leave-request-7",
        "obs-layout-4",
        "payroll-fix-3",
        "rate-limit-1",
    ];
    let mut m = fleet(10);
    for agent in many {
        crate::fixtures::ask(&mut m, agent);
        m.track(&name(agent)).mark = crate::marks::Mark::Marked;
    }
    m.overlay = Overlay::Broadcast(m.marks().expect("marked"));
    let all = screen(&render(&mut m, (80, 24))).join("\n");
    assert_eq!(all.matches("· skipped").count(), 3, "{all}");
    assert!(all.contains("+4 more skipped"), "{all}");
    let none = sending(&["rate-limit-1", "auth-refresh-2"], (120, 40));
    assert!(!none.contains("skipped"), "{none}");
}

fn screen_of(overlay: Overlay, size: (u16, u16)) -> String {
    let mut m = fleet(8);
    m.overlay = overlay;
    let terminal = render(&mut m, size);
    screen(&terminal).join("\n")
}

#[test]
fn the_harness_picker_says_there_is_something_to_transfer_while_a_handover_waits() {
    use agent_core::handoff::{HandoffPreview, SwitchMode};
    for size in SIZES {
        for (mode, says) in [
            (SwitchMode::Transfer, "transfer an unsent conversation"),
            (
                SwitchMode::ResumeLatest,
                "resume latest (skipping an unsent conversation)",
            ),
        ] {
            let world = agent_core::testing::World::new();
            let at = world.agent("fix", agent_core::testing::Doing::Idle);
            let picker = crate::model::HarnessPicker::SwitchAgent {
                at: Box::new(at),
                shown: None,
                current: None,
                estimate: crate::model::HandoffEstimate::Available(HandoffPreview::Waiting),
                mode,
                step: crate::model::SwitchStep::ChooseHarness(crate::typed::Choice::default()),
            };
            let shown = screen_of(Overlay::HarnessPicker(picker), size);
            assert!(shown.contains(says), "{says:?} at {size:?}\n{shown}");
        }
    }
}

#[test]
fn an_idle_agent_with_a_command_says_the_restart_may_stop_it_in_yellow() {
    for size in SIZES {
        let overlay = restart_of_an_idle_agent_running(&[("b1", "cargo test --workspace")]);
        let shown = screen_of(overlay, size);
        for wanted in [
            "Restart payroll-fix?",
            "may stop ⌁ cargo test --workspace · 4m+",
            "y/⏎ restart",
        ] {
            assert!(shown.contains(wanted), "{wanted:?} at {size:?}\n{shown}");
        }
        assert!(!shown.contains("The activity stops"), "{shown}");
    }
}

#[test]
fn the_command_lines_of_the_confirm_box_are_warning_coloured() {
    let mut m = fleet(8);
    m.overlay = restart_of_an_idle_agent_running(&[("b1", "cargo test")]);
    let terminal = render(&mut m, (120, 40));
    let buffer = terminal.backend().buffer();
    let wanted = "may stop ⌁ cargo test · 4m+";
    let (y, column) = (0..buffer.area.height)
        .find_map(|y| {
            let row: String = (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect();
            Some((y, row.find(wanted).map(|at| row[..at].chars().count())?))
        })
        .unwrap_or_else(|| panic!("{wanted:?}\n{}", screen(&terminal).join("\n")));
    let column = u16::try_from(column).expect("fits");
    let width = u16::try_from(wanted.chars().count()).expect("fits");
    assert!(
        (column..column + width).all(|x| buffer[(x, y)].fg == m.palette.warning),
        "{}",
        screen(&terminal).join("\n")
    );
}

fn lines_for(commands: &[(&str, &str)]) -> Vec<String> {
    let listed: Vec<_> = commands
        .iter()
        .map(|(id, line)| agent_core::activity::ListedCommand {
            id: id.parse().expect("visible"),
            command: line.parse().expect("visible"),
            description: None,
        })
        .collect();
    let now = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000);
    let activity = agent_core::activity::testing::with_commands(
        agent_core::activity::Activity::fresh(now),
        &listed,
        std::time::Duration::from_secs(240),
        now,
    );
    super::super::super::may_stop_lines(activity.commands().expect("listed"))
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect()
        })
        .collect()
}

#[test]
fn commands_past_the_few_named_are_counted_as_more() {
    let lines = lines_for(&[
        ("b1", "one"),
        ("b2", "two"),
        ("b3", "three"),
        ("b4", "four"),
        ("b5", "five"),
    ]);
    assert_eq!(lines.last().map(String::as_str), Some("… and 2 more"));
}

#[test]
fn unnameable_commands_beside_a_named_one_are_all_counted_as_more() {
    let lines = lines_for(&[
        ("b1", "cargo test"),
        ("\u{1b}[m", "\u{1b}[0m"),
        ("\u{200b}\u{1b}[m", "\u{1b}[1m"),
    ]);
    assert_eq!(
        lines,
        ["may stop ⌁ cargo test · 4m+", "… and 2 more"],
        "two have no name, so the count is two"
    );
}

#[test]
fn commands_that_all_print_nothing_are_counted_without_a_name() {
    let lines = lines_for(&[("\u{1b}[m", "\u{1b}[0m"), ("\u{200b}\u{1b}[m", "\u{1b}[1m")]);
    assert_eq!(lines, ["may stop ⌁ 2 background commands"]);
    let one = lines_for(&[("\u{1b}[m", "\u{1b}[0m")]);
    assert_eq!(one, ["may stop ⌁ 1 background command"]);
}

fn fleet_warning_of(setup: impl FnOnce(&agent_core::testing::World)) -> &'static str {
    let world = agent_core::testing::World::new();
    setup(&world);
    super::super::super::fleet_warning(&crate::fixtures::restart_fleet(&world))
}

#[test]
fn the_fleet_warning_says_what_the_agents_would_stop() {
    assert_eq!(
        fleet_warning_of(|w| {
            w.agent("a", Doing::Working);
        }),
        "Busy ones stop mid-activity. Conversations resume."
    );
    assert_eq!(
        fleet_warning_of(|w| {
            w.agent("a", Doing::Idle);
            w.runs_commands("a", &[("b1", "npm run dev")]);
        }),
        "Busy ones may stop their commands. Conversations resume."
    );
    assert_eq!(
        fleet_warning_of(|w| {
            w.agent("a", Doing::Working);
            w.agent("b", Doing::Idle);
            w.runs_commands("b", &[("b1", "npm run dev")]);
        }),
        "Busy ones stop mid-activity and may stop their commands. Conversations resume."
    );
    assert_eq!(
        fleet_warning_of(|w| {
            w.agent("a", Doing::Idle);
        }),
        "Conversations resume."
    );
}

#[test]
fn an_exited_agent_whose_process_is_idle_but_has_commands_says_so_in_the_fleet_box() {
    let world = agent_core::testing::World::new();
    world.ghost("ghost-1", Lurking::Survivor(SurvivorState::Idle));
    world.runs_commands("ghost-1", &[("b1", "npm run dev")]);
    let overlay = Overlay::Confirm(crate::model::Confirm::Restarts(Box::new(
        crate::model::FleetAsk {
            fleet: crate::fixtures::restart_fleet(&world),
            elsewhere: 0,
        },
    )));
    let shown = screen_of(overlay, (120, 40));
    assert!(
        shown.contains("ghost-1  running 1 background command, stays exited"),
        "{shown}"
    );
    assert!(!shown.contains("fake working"), "{shown}");
}

#[test]
fn the_fleet_box_lists_an_idle_agent_running_commands_as_busy() {
    let world = agent_core::testing::World::new();
    world.agent("quiet", Doing::Idle);
    world.agent("serving", Doing::Idle);
    world.runs_commands("serving", &[("b1", "npm run dev"), ("b2", "cargo test")]);
    let overlay = Overlay::Confirm(crate::model::Confirm::Restarts(Box::new(
        crate::model::FleetAsk {
            fleet: crate::fixtures::restart_fleet(&world),
            elsewhere: 0,
        },
    )));
    let shown = screen_of(overlay, (120, 40));
    for wanted in [
        "Restart 2 · 1 busy",
        "⌁ serving  running 2 background commands",
        "may stop their commands",
        "i idle only (1)",
    ] {
        assert!(shown.contains(wanted), "{wanted:?}\n{shown}");
    }
}

#[test]
fn a_long_command_is_cut_so_the_box_fits_the_smallest_screen() {
    let long = format!("cargo test {}", "x".repeat(150));
    let shown = screen_of(restart_of_an_idle_agent_running(&[("b1", &long)]), (80, 24));
    assert!(shown.contains("may stop ⌁ cargo test x"), "{shown}");
    assert!(shown.contains("… · 4m+"), "{shown}");
    assert!(shown.contains("y/⏎ restart"), "{shown}");
}
