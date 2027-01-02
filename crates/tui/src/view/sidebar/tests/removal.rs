use super::*;

/// The screen while the removal of `stats` is confirmed, and the colour of
/// the box's border.
fn removal_screen(world: &agent_core::testing::World, size: (u16, u16)) -> (String, Color) {
    let mut m =
        crate::fixtures::exited_with_no_repo("stats", "pull last week's github stats and rank");
    m.overlay = removal_box(world);
    let terminal = render(&mut m, size);
    let buffer = terminal.backend().buffer();
    let rows = screen(&terminal);
    let (y, row) = rows
        .iter()
        .enumerate()
        .find(|(_, row)| row.contains(" Remove pull"))
        .expect("the box");
    let title = row[..row.find(" Remove pull").expect("the title")]
        .chars()
        .count();
    let corner = u16::try_from(title - 1).expect("on screen");
    let corner = &buffer[(corner, u16::try_from(y).expect("on screen"))];
    (rows.join("\n"), corner.fg)
}

#[test]
fn removing_an_agent_with_no_repo_says_its_folder_is_empty_at_every_size() {
    for size in SIZES {
        let (screen, border) = removal_screen(&stats_world(&[], &[]), size);
        assert_says(
            &screen,
            &[
                "Remove pull last week's github stats and rank",
                "Deletes the session and its folder, which is empty.",
                "y remove",
                "n/Esc cancel",
            ],
            &format!("{size:?}"),
        );
        assert_eq!(Some(border), crate::view::warning().fg);
    }
}

#[test]
fn removing_an_agent_with_no_repo_lists_what_is_only_in_its_folder_at_every_size() {
    let files = [
        "README.md",
        "fetch.py",
        "data/a.csv",
        ".env",
        "site/index.html",
    ];
    for size in SIZES {
        let world = stats_world(&files, &[("site", work(2, 3))]);
        let (screen, border) = removal_screen(&world, size);
        assert_says(
            &screen,
            &[
                "Deletes the session and its folder.",
                "5 files, 20 bytes, will be deleted:",
                ".env  README.md  data  fetch.py  site",
                "site has 2 uncommitted files and 3 unpushed commits",
                "Y discard and remove",
                "n/Esc cancel",
            ],
            &format!("{size:?}"),
        );
        assert_eq!(Some(border), crate::view::error().fg);
    }
}

#[test]
fn a_crowded_removal_cuts_the_names_in_the_folder_and_never_what_is_lost_or_the_keys() {
    let files: Vec<String> = (0..300).map(|n| format!("a-file-of-notes-{n}")).collect();
    let files: Vec<&str> = files.iter().map(String::as_str).collect();
    let repos: Vec<String> = (0..60)
        .map(|n| format!("deep/in/the/folder/repo-{n}"))
        .collect();
    let repos: Vec<_> = repos.iter().map(|at| (at.as_str(), work(1, 0))).collect();
    for size in SIZES {
        let world = stats_world(&files, &repos);
        world.existing_worktree("stats");
        let cwd = Some(world.own_folder("stats").path().to_path_buf());
        world.add_session("stats", agent_core::sessions::SessionStatus::Exited { cwd });
        let (screen, _) = removal_screen(&world, size);
        assert_says(
            &screen,
            &[
                "300 files, 1.2 KB, will be deleted:",
                " more",
                "repo-0 has 1 uncommitted file",
                "more repos have work only here",
                "Any scratch directory stays",
                "Y discard and remove",
                "n/Esc cancel",
            ],
            &format!("{size:?}"),
        );
    }
}

/// The screen while removing the marked `agents` of `world` is confirmed.
fn marked_removal_screen(
    world: &agent_core::testing::World,
    agents: &[(String, String)],
    skipped: usize,
    size: (u16, u16),
) -> String {
    let folders: Vec<_> = agents
        .iter()
        .map(|(agent, task)| (agent.as_str(), Some(task.as_str())))
        .collect();
    let mut m = crate::fixtures::fleet_doing(1, &folders);
    let plans = agents
        .iter()
        .map(|(agent, _)| crate::fixtures::planned_removal(world, agent).into());
    let skipped = (0..skipped).map(|n| crate::marks::Skipped {
        name: name(&format!("left-{n}")),
        why: Cause::message("git couldn't say what is there. ".repeat(20)),
    });
    let bulk = crate::marks::Bulk {
        go: crate::marks::Several::of(plans).expect("some"),
        skipped: skipped.collect(),
    };
    m.overlay = Overlay::Confirm(crate::model::Confirm::MarkedRemovals(Box::new(bulk)));
    screen(&render(&mut m, size)).join("\n")
}

#[test]
fn marked_agents_with_no_repo_count_what_goes_with_each_folder_at_every_size() {
    let world = stats_world(&["a.csv", "site/index.html"], &[("site", work(2, 3))]);
    world.nested(world.own_folder("stats").path().join("odd"), None);
    world.own_folder("empty");
    world.agent("payroll-fix", Doing::Idle);
    let agents = [
        ("stats", "pull last week's github stats"),
        ("empty", "which rust crates parse ical"),
        ("payroll-fix", "fix payroll"),
    ]
    .map(|(agent, task)| (agent.to_string(), task.to_string()));
    for size in SIZES {
        let screen = marked_removal_screen(&world, &agents, 0, size);
        assert_says(
            &screen,
            &[
                "Remove 3 marked",
                "pull last week's github stats  stats  folder  ",
                "2 files · 1 repo with work only here · some can't be checked",
                "which rust crates parse ical  empty  folder  ",
                "fix payroll  payroll-fix  worktree",
                "Deletes each session, worktree and folder.",
                "Y discard and remove 3",
                "n/Esc cancel",
            ],
            &format!("{size:?}"),
        );
        assert!(!screen.contains("All 3"), "{screen}");
    }
}

#[test]
fn a_marked_agent_whose_branches_dont_fit_is_named_with_counts_at_every_size() {
    use agent_core::branches::BranchState;
    let ahead = std::num::NonZeroUsize::new(2).expect("some");
    let listed_at = |branches, others| match (branches, others) {
        (20, 0) => [true, true, false],
        (20, _) => [true, false, false],
        _ => [false; 3],
    };
    for (branches, others) in [(20, 0), (20, 2), (60, 0), (60, 2)] {
        let world = agent_core::testing::World::new();
        let names: Vec<agent_core::names::BranchName> = (0..branches)
            .map(|n| format!("fix-{n:02}").parse().expect("a branch name"))
            .collect();
        for name in &names {
            world.vcs.set_state(name, BranchState::Unmerged { ahead });
        }
        let cwd = world.agent("payroll", Doing::Idle).cwd().to_path_buf();
        world.vcs.set_created(&cwd, &names);
        let mut agents = vec![("payroll".to_string(), "fix payroll".to_string())];
        for folder in ["stats", "ical"].iter().take(others) {
            let at = world.own_folder(folder);
            std::fs::write(at.path().join("a"), "x").expect("writes");
            agents.push(((*folder).to_string(), format!("look at {folder}")));
        }
        for (size, listed) in SIZES.into_iter().zip(listed_at(branches, others)) {
            let screen = marked_removal_screen(&world, &agents, 0, size);
            let context = format!("{branches} and {others} at {size:?}");
            let row = format!("fix payroll  payroll  worktree and {branches} branches");
            assert_says(&screen, &[&row, "discard and remove"], &context);
            for (agent, task) in &agents[1..] {
                let row = format!("{task}  {agent}  folder");
                assert_says(&screen, &[&row], &context);
            }
            let named = names.iter().filter(|name| {
                let row = format!("{name}  2 unmerged commits");
                screen.contains(&row)
            });
            let counts = format!("  {branches} branches with unmerged commits");
            let (rows, says) = if listed {
                (branches, "the branches listed")
            } else {
                assert_says(&screen, &[&counts], &context);
                (0, "their branches")
            };
            assert_eq!(named.count(), rows, "{context}:\n{screen}");
            assert_says(&screen, &[says], &context);
            assert!(!screen.contains(" more"), "{context}:\n{screen}");
        }
    }
}

/// Twenty agents, the last six with a worktree and the rest with no repo,
/// where the first and the last have a background session to stop.
fn crowd(world: &agent_core::testing::World) -> Vec<(String, String)> {
    use agent_core::branches::BranchState;
    use agent_core::ports::SurvivorState;
    use agent_core::sessions::SessionStatus;
    let branch = |name: &str| name.parse().expect("a branch name");
    let ahead = std::num::NonZeroUsize::new(2).expect("some");
    world
        .vcs
        .set_state(&branch("fix"), BranchState::Unmerged { ahead });
    let agents: Vec<_> = (0..20)
        .map(|n| {
            let agent = if n < 14 {
                format!("no-repo-pull-the-github-stats-of-every-repo-{n:02}")
            } else {
                format!("payroll-fix-{n}")
            };
            (agent, format!("{n:02} {}", LONG.repeat(2)))
        })
        .collect();
    for (n, (agent, _)) in agents.iter().enumerate() {
        let cwd = if n < 14 {
            let cwd = world.own_folder(agent).path().to_path_buf();
            for file in 0..60 {
                std::fs::write(cwd.join(file.to_string()), "x").expect("writes");
            }
            for repo in 0..9 {
                world.nested(cwd.join(format!("deep/in/it/{repo}")), Some(work(1, 0)));
            }
            cwd
        } else {
            let cwd = world.agent(agent, Doing::Idle).cwd().to_path_buf();
            world.vcs.set_created(&cwd, &[branch("fix")]);
            let mut dirty = world.vcs.dirty.lock().expect("lock");
            dirty.insert(cwd.clone(), 3);
            cwd
        };
        if n == 0 || n == 19 {
            let at = Some(cwd.clone());
            world.add_session(agent, SessionStatus::Exited { cwd: at });
            world.converses(agent);
            let lurking = agent_core::testing::Lurking::Survivor(SurvivorState::Idle);
            world.harnesses.0.lurk(&cwd, lurking);
        }
    }
    world.nested(world.own_folder(&agents[13].0).path().join("odd"), None);
    agents
}

#[test]
fn a_crowded_marked_removal_counts_what_every_agent_loses_and_stops_at_every_size() {
    let world = agent_core::testing::World::new();
    let agents = crowd(&world);
    for size in SIZES {
        let screen = marked_removal_screen(&world, &agents, 9, size);
        let shown = |(agent, _): &&(String, String)| screen.contains(agent);
        let listed = agents.iter().filter(shown).count();
        assert!(listed > 1, "{listed} at {size:?}:\n{screen}");
        let in_box = screen.lines().filter_map(|row| {
            let cells = row.split('│').map(str::trim);
            cells.max_by_key(|cell| cell.len())
        });
        let words = in_box.collect::<Vec<_>>().join(" ");
        assert_says(
            &words,
            &[
                "Remove 20 marked",
                "folder · stops its background session 60 files · 9 repos with work only here",
                &format!("+{} more All 20: 858 files", 20 - listed),
                "858 files · 126 repos with work only here · 6 branches with unmerged \
                     commits · some can't be checked · stops 2 background sessions",
                "Deletes each session, worktree, folder and their branches.",
                "Y discard and remove 20",
                "n/Esc cancel",
            ],
            &format!("{size:?}\n{screen}"),
        );
        let skipped: Vec<_> = screen
            .lines()
            .filter(|row| row.contains(" skipped"))
            .collect();
        let third = usize::from(size.1 - 6) / 3;
        assert!(skipped.len() <= third, "{size:?}:\n{screen}");
        let named = (0..9)
            .filter(|n| {
                let named = format!("left-{n}  skipped · git couldn't say");
                skipped.iter().any(|row| row.contains(&named))
            })
            .count();
        if named < 9 {
            assert_says(&screen, &[&format!("+{} more skipped", 9 - named)], "cut");
        }
    }
}

#[test]
fn a_skipped_agent_with_a_long_name_still_says_it_was_skipped() {
    let agent = "no-repo-pull-the-github-stats-of-every-repo-here";
    let m = crate::fixtures::fleet_doing(1, &[(agent, Some(LONG))]);
    let skipped = crate::marks::Skipped {
        name: name(agent),
        why: Cause::message("git couldn't say what is there. ".repeat(20)),
    };
    let row = super::super::super::skipped_row(&m, &skipped, "", 74);
    assert!(row.width() <= 74, "{row}");
    let row = row.to_string();
    assert!(
        row.contains("no-repo-pull-the") && row.contains("  skipped · git"),
        "{row}"
    );
}

#[test]
fn a_repo_that_cant_be_checked_is_said_when_its_row_is_cut() {
    let repos: Vec<String> = (0..60).map(|n| format!("repo-{n:02}")).collect();
    let repos: Vec<_> = repos.iter().map(|at| (at.as_str(), work(1, 0))).collect();
    let world = stats_world(&[], &repos);
    world.nested(world.own_folder("stats").path().join("zoo"), None);
    for size in SIZES {
        let (screen, _) = removal_screen(&world, size);
        let said = "more repos have work only here or can't be checked";
        assert_says(&screen, &[said], &format!("{size:?}"));
    }
}

#[test]
fn marked_agents_that_werent_removed_are_counted_and_named_in_the_status_bar() {
    use crate::worker::{Gone, Msg};
    let mut m = crate::fixtures::fleet_beside(1, &["alpha", "beta", "gamma"]);
    let agents = ["alpha", "gamma", "beta"].map(name);
    for agent in &agents {
        let called = m.called(agent);
        m.in_flight
            .remove(agent.clone(), called, crate::marks::Mark::Marked)
            .expect("idle");
    }
    for agent in agents {
        let result = if agent == name("gamma") {
            Ok(Gone {
                background: agent_core::ops::BackgroundFate::NoneFound,
                branches: None,
                warnings: Vec::new(),
            })
        } else {
            let changed = agent_core::ops::Error::Changed(agent.clone());
            Err(Cause::of(&changed))
        };
        let name = agent;
        crate::update::update(&mut m, Msg::Removed { name, result });
    }
    let rows = screen(&render(&mut m, (80, 24)));
    let above = rows[..rows.len() - 1].join("\n");
    let said = "2 not removed: alpha, beta · alpha changed";
    assert!(above.contains(said), "{above}");
}

#[test]
fn a_name_that_could_disguise_a_file_or_draw_over_the_box_is_shown_as_text() {
    let world = stats_world(&["a\nb\u{1b}[2J", "\u{200b}"], &[]);
    let (screen, _) = removal_screen(&world, (80, 24));
    assert_says(&screen, &["a b", "\\u{200b}"], "80x24");
}
