use super::*;

/// Of `stats`, which was started to do `title`.
fn move_screen(
    title: &str,
    size: (u16, u16),
    overlay: impl FnOnce(&mut Model) -> Overlay,
) -> String {
    let mut m = crate::fixtures::fleet_doing(8, &[("stats", Some(title))]);
    m.set_cursor(Cursor::Entry(name("stats")));
    m.overlay = overlay(&mut m);
    screen(&render(&mut m, size)).join("\n")
}

#[test]
fn the_field_of_a_move_says_where_it_goes_or_why_it_cannot_at_every_size() {
    let refused = "/src/stats already exists. Move it aside first";
    let long = format!("/{}end", "deep/".repeat(60));
    for size in [(60, 24), (40, 24)] {
        let shown = move_screen("pull stats", size, |m| move_field(m, "stats", &long));
        let says = ["Moves this agent to", "…", "deep/end", "⏎ next"];
        assert_says(&shown, &says, &format!("{size:?}"));
    }
    for size in SIZES {
        let context = format!("{size:?}");
        for (typed, enter, says) in [
            (
                "",
                false,
                ["new repo name, or one you have", " agent-tui0 "],
            ),
            (
                "ideas",
                true,
                ["▌ideas  new repo", "Moves this agent to /src/ideas"],
            ),
            ("../x", true, ["▌../x  new repo", "Moves this agent to /x"]),
            (long.as_str(), true, ["Moves this agent to", "deep/end"]),
            (
                "/a/",
                false,
                ["type a name for the new repo", "Tab complete"],
            ),
            (
                "~bob/x",
                false,
                ["only your own ~ is understood", "Esc close"],
            ),
        ] {
            let shown = move_screen("pull stats", size, |m| move_field(m, "stats", typed));
            assert_says(&shown, &["╭ pull stats ", "to › "], &context);
            assert_says(&shown, &says, &context);
            assert_eq!(shown.contains("⏎ next"), enter, "{typed}: {shown}");
        }
        let shown = move_screen("pull stats", size, |m| {
            let refused = Some(Cause::message(refused.into()));
            move_box(m, "stats", "stats", Stage::Typing { refused })
        });
        assert_says(&shown, &[refused, "⏎ next"], &context);
        assert!(!shown.contains("Moves this agent"), "{shown}");
        let shown = move_screen("pull stats", size, |m| {
            let (to, ticket) = (long.clone().into(), m.ticket());
            move_box(m, "stats", &long, Stage::Checking { to, ticket })
        });
        assert_says(&shown, &[" checking…", "deep/end", "Esc cancel"], &context);
        let shown = move_screen("pull stats", size, |m| {
            let (to, ticket) = ("/src/ideas".into(), m.ticket());
            move_box(m, "stats", "ideas", Stage::Checking { to, ticket })
        });
        assert_says(&shown, &[" checking /src/ideas…"], &context);
    }
    let mut m = crate::fixtures::fleet_doing(0, &[("stats", Some("pull stats"))]);
    m.overlay = move_field(&m, "stats", "");
    let shown = screen(&render(&mut m, (80, 24))).join("\n");
    assert_says(&shown, &["to ›  new repo path  "], "no repos");
}

#[test]
fn the_field_of_a_move_lists_the_repos_that_match_and_counts_them_at_every_size() {
    for size in SIZES {
        let context = format!("{size:?}");
        let screen_with = |typed: &str, more: usize, down: Option<isize>| {
            move_screen("pull stats", size, |m| {
                let path = |n| format!("/found/{}zoo{n}", "deep/".repeat(20));
                let found = (0..more).map(|n| agent_core::paths::RepoRoot::new(path(n).into()));
                crate::fixtures::catalogued(m, found.map(|repo| repo.expect("absolute")));
                let Overlay::Move(mut open) = move_field(m, "stats", typed) else {
                    panic!("the box");
                };
                if let Some(down) = down {
                    open.step(m, down);
                }
                Overlay::Move(open)
            })
        };
        let shown = screen_with("zoo", 2, Some(0));
        let rows = ["▌zoo  new repo", " zoo0 ", " zoo1 "];
        assert_says(&shown, &rows, &context);
        assert!(!shown.contains("deep/"), "{shown}");
        let keys = ["⏎ next", "↑↓ choose", "Esc close"];
        assert_says(&shown, &keys, &context);
        assert!(!shown.contains(" of 3"), "{shown}");
        let shown = screen_with("zoo", 2, Some(2));
        let says = ["▌zoo1", "Starts a second agent in zoo1 ", "⏎ next"];
        assert_says(&shown, &says, &context);
        let shown = screen_with("zoo", 20, Some(20));
        let says = ["▌zoo9", "21 of 21", "a second agent in zoo9 ", "⏎ next"];
        assert_says(&shown, &says, &context);
        let shown = screen_with("", 20, None);
        assert_says(&shown, &[" more", "↑↓ choose"], &context);
        for not in ["▌", "⏎", "Starts a second agent"] {
            let field = shown.split("to › ").nth(1).expect("the field");
            let field = field.split('╯').next().expect("its box");
            assert!(!field.contains(not), "{not}: {shown}");
        }
        let shown = screen_with("ideas", 0, None);
        assert_says(&shown, &["▌ideas  new repo"], &context);
        assert!(!shown.contains("choose"), "{shown}");
    }
}

/// The box with `zoo` typed or nothing, over 20 repos named after it,
/// `down` rows from the top.
fn move_among_zoos(size: (u16, u16), typed: &str, down: Option<isize>) -> String {
    move_screen("pull stats", size, |m| {
        crate::fixtures::catalogued(m, repos(20));
        let Overlay::Move(mut open) = move_field(m, "stats", typed) else {
            panic!("the box");
        };
        if let Some(down) = down {
            open.step(m, down);
        }
        Overlay::Move(open)
    })
}

#[test]
fn the_box_of_a_move_keeps_its_height_as_the_highlight_moves() {
    for size in [(200, 50), (80, 24), (80, 16), (80, 12)] {
        for typed in ["", "zoo"] {
            let edges = |down| {
                let shown = move_among_zoos(size, typed, down);
                let at = |edge: &str| shown.lines().position(|line| line.contains(edge));
                (at("╭ pull stats "), at("Esc close"))
            };
            let untouched = edges(None);
            for down in [0, 1, 5, 20] {
                assert_eq!(edges(Some(down)), untouched, "{typed:?} {down} at {size:?}");
            }
        }
    }
}

#[test]
fn a_short_window_shows_the_highlight_and_all_of_what_it_leads_to() {
    for size in [(80, 16), (80, 12)] {
        let shown = move_among_zoos(size, "zoo", Some(5));
        let says = ["▌zoo12", "Starts a second agent in zoo12 "];
        assert_says(&shown, &says, &format!("{size:?}"));
        let shown = move_among_zoos(size, "zoo", Some(0));
        let says = ["▌zoo  new repo", "Moves this agent to /src/zoo"];
        assert_says(&shown, &says, &format!("{size:?}"));
    }
}

#[test]
fn a_long_new_path_keeps_its_name_on_its_row() {
    let long = format!("/{}ideas", "deep/".repeat(60));
    for size in SIZES {
        let shown = move_screen("pull stats", size, |m| move_field(m, "stats", &long));
        let says = ["▌…", "deep/ideas  new repo"];
        assert_says(&shown, &says, &format!("{size:?}"));
    }
}

#[test]
fn repos_that_share_a_name_are_the_only_rows_that_show_their_paths() {
    for size in SIZES {
        let shown = move_screen("pull stats", size, |m| {
            let paths = ["/far/zoo", "/near/zoo", "/near/zebra"];
            let found = paths.map(|path| agent_core::paths::RepoRoot::new(path.into()));
            crate::fixtures::catalogued(m, found.map(|repo| repo.expect("absolute")));
            let Overlay::Move(mut open) = move_field(m, "stats", "z") else {
                panic!("the box");
            };
            open.step(m, 2);
            Overlay::Move(open)
        });
        let says = [
            "▌zoo  /far/zoo",
            " zoo  /near/zoo",
            " zebra ",
            "Starts a second agent in /far/zoo ",
        ];
        assert_says(&shown, &says, &format!("{size:?}"));
        assert!(!shown.contains("/near/zebra"), "{shown}");
    }
}

#[test]
fn the_highlighted_folder_of_a_move_shows_in_a_short_window() {
    let names = (10..40).map(|n| format!("rep{n}")).collect::<Vec<_>>();
    for size in [(80, 16), (80, 12)] {
        let shown = move_screen("pull stats", size, |m| {
            let field = move_field(m, "stats", "/a/re");
            let mut overlay = with_folders(m, field, "/a/re", Some(Ok(names.clone())));
            let Overlay::Move(open) = &mut overlay else {
                panic!("the box");
            };
            let down = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
            for _ in 0..9 {
                open.folders.press(&down, "/a/re", None);
            }
            overlay
        });
        assert_says(&shown, &["▌rep19/", " 10 of 30"], &format!("{size:?}"));
    }
}

#[test]
fn a_long_path_in_the_sentence_keeps_its_end() {
    let far = format!("/{}zoo", "deep/".repeat(30));
    for size in SIZES {
        let shown = move_screen("pull stats", size, |m| {
            let paths = [far.as_str(), "/near/zoo"];
            let found = paths.map(|path| agent_core::paths::RepoRoot::new(path.into()));
            crate::fixtures::catalogued(m, found.map(|repo| repo.expect("absolute")));
            let Overlay::Move(mut open) = move_field(m, "stats", "z") else {
                panic!("the box");
            };
            open.step(m, 1);
            Overlay::Move(open)
        });
        assert_says(&shown, &["▌zoo", "deep/zoo "], &format!("{size:?}"));
    }
}

#[test]
fn the_chosen_folder_shows_however_little_room_a_long_prompt_leaves() {
    let names = (10..40).map(|n| format!("rep{n}")).collect::<Vec<_>>();
    for size in [(80, 24), (80, 20), (80, 16), (14, 24)] {
        let shown = move_screen("pull stats", size, |m| {
            let Overlay::New(mut form) = continuing_form(m) else {
                panic!("the form");
            };
            form.task = ["line"; 12].join("\n");
            let found = Some(Ok(names.clone()));
            let mut overlay = with_folders(m, Overlay::New(form), "/a/re", found);
            let Overlay::New(form) = &mut overlay else {
                panic!("the form");
            };
            let down = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
            for _ in 0..9 {
                form.repo.press(&down, &m.start_dir, None);
            }
            overlay
        });
        if size.0 == 80 {
            assert_says(&shown, &["▌rep19/", " 10 of 30"], &format!("{size:?}"));
        }
    }
}

#[test]
fn the_folders_of_a_typed_path_are_the_only_rows_while_they_are_listed() {
    use crate::folders::NoFolders;
    let named = |n: usize| (10..10 + n).map(|n| format!("rep{n}")).collect::<Vec<_>>();
    let gone = NoFolders::Unreadable(std::io::ErrorKind::NotFound);
    let denied = NoFolders::Unreadable(std::io::ErrorKind::PermissionDenied);
    let long = format!("/{}re", "deep/".repeat(40));
    for size in SIZES {
        let context = format!("{size:?}");
        for form in [false, true] {
            let shown = |typed: &str, found| {
                move_screen("pull stats", size, |m| {
                    let overlay = if form {
                        continuing_form(m)
                    } else {
                        move_field(m, "stats", typed)
                    };
                    with_folders(m, overlay, typed, found)
                })
            };
            let two = shown("/a/re", Some(Ok(named(2))));
            let keys = [
                "▌rep10/",
                " rep11/",
                "⏎/Tab complete",
                "↑↓ choose",
                "Esc back",
            ];
            assert_says(&two, &keys, &context);
            for not in [
                "new repo",
                "Moves this",
                "⏎ next",
                "no such directory",
                "⏎ create",
            ] {
                assert!(!two.contains(not), "{not}: {two}");
            }
            let many = shown("/a/re", Some(Ok(named(30))));
            assert_says(&many, &["▌rep10/", " rep17/", " 1 of 30"], &context);
            let reading = shown("/a/re", None);
            assert_says(&reading, &[" reading /a/", "Esc cancel"], &context);
            assert!(!reading.contains("⏎ next"), "{reading}");
            for (why, says) in [
                (NoFolders::NoMatch, "no folder matches"),
                (NoFolders::TooMany, "too many folders to list"),
                (NoFolders::Slow, "/a/ took too long to read"),
                (NoFolders::StillReading, "/a/ is still being read"),
                (gone, "/a/ doesn't exist"),
                (denied, "can't read /a/: permission denied"),
            ] {
                let shown = shown("/a/re", Some(Err(why)));
                assert_says(&shown, &[says, "Tab complete", "Esc c"], &context);
                assert_eq!(shown.contains("⇧Tab back"), form, "{shown}");
            }
            let empty = shown("/a/", Some(Ok(Vec::new())));
            assert_says(&empty, &["no folders in /a/"], &context);
            assert_eq!(empty.contains("type a name"), !form, "{empty}");
            let gone = shown("/a/", Some(Err(gone)));
            assert_says(&gone, &["/a/ doesn't exist"], &context);
            assert!(!gone.contains("type a name"), "{gone}");
            let long = shown(&long, Some(Err(denied)));
            assert_says(&long, &["deep/: permission denied"], &context);
        }
    }
}

#[test]
fn a_path_in_the_form_shows_its_end_and_the_cursor_and_one_reason_it_cannot_be_used() {
    use crate::folders::NoFolders;
    use crate::model::{DirCheck, Found};
    let long = format!("/{}end", "deep/".repeat(40));
    let gone = NoFolders::Unreadable(std::io::ErrorKind::NotFound);
    for size in SIZES {
        for (asked, says) in [
            (None, "deep/end█  no such directory"),
            (Some(gone), "deep/end█ "),
        ] {
            let shown = move_screen("pull stats", size, |m| {
                let form = continuing_form(m);
                let mut overlay = with_folders(m, form, &long, asked.map(Err));
                if let Overlay::New(form) = &mut overlay {
                    form.dir = DirCheck::Answered {
                        path: long.clone().into(),
                        found: Found::Nothing,
                    };
                    if asked.is_none() {
                        form.repo.put_away();
                    }
                }
                overlay
            });
            assert_says(&shown, &["repo    …", says], &format!("{size:?}"));
            assert_eq!(shown.contains("no such directory"), asked.is_none());
        }
    }
}

#[test]
fn the_form_for_continuing_names_the_agent_and_the_repo_at_every_size() {
    for size in SIZES {
        let context = format!("{size:?}");
        let mut repo = String::new();
        let shown = move_screen("pull the stats", size, |m| {
            let overlay = continuing_form(m);
            if let Overlay::New(form) = &overlay {
                repo = form.default_repo.as_ref().expect("a repo").name().into();
            }
            overlay
        });
        let says = [
            "Continue pull the stats",
            "what to do in the repo (optional)",
            "pull-stats",
            "from its task",
            "⏎ create",
            &repo,
        ];
        assert_says(&shown, &says, &context);
        let shown = move_screen("pull the stats", size, |m| {
            let mut overlay = continuing_form(m);
            if let Overlay::New(form) = &mut overlay {
                form.name = "stats".into();
            }
            overlay
        });
        assert_says(&shown, &["already an agent: choose another name"], &context);
        assert!(!shown.contains("⏎ create"), "{shown}");
    }
}

#[test]
fn a_move_says_that_a_repo_is_made_and_what_it_stops_at_every_size() {
    for size in SIZES {
        for title in [
            "pull stats",
            "先週の統計をまとめて順位をつける先週の統計をまとめて順位をつける",
        ] {
            let shown = move_screen(title, size, |m| {
                let plan = crate::fixtures::planned_move(
                    &stats_world(&[], &[]),
                    "stats",
                    "ideas",
                    |cwd| agent_core::sessions::SessionStatus::Exited { cwd },
                );
                move_box(m, "stats", "ideas", Stage::Planned(plan))
            });
            let start: String = title.chars().take(4).filter(|c| *c != ' ').collect();
            assert_says(&shown, &["Its folder becomes a repo."], title);
            let joined = shown.replace(' ', "");
            assert!(joined.contains(&format!("Move{start}")), "{shown}");
            assert!(!shown.contains("Stops its session"), "{shown}");
        }
        let shown = move_screen("pull stats", size, |m| {
            m.track(&name("stats")).company = crate::fixtures::in_nvim();
            let world = stats_world(&[], &[]);
            let plan = move_plan(&world, "stats", "ideas");
            move_box(m, "stats", "ideas", Stage::Planned(plan))
        });
        assert_says(
            &shown,
            &[
                "Move pull stats",
                "/repos/ideas",
                "Its folder becomes a repo.",
                "Stops its session.",
                "its window disconnects",
                "Its conversation continues there as ideas.",
                "⏎ move",
                "Esc back",
            ],
            &format!("{size:?}"),
        );
    }
}

#[test]
fn a_move_of_an_agent_with_no_known_conversation_says_its_task_is_sent_again() {
    for size in SIZES {
        let shown = move_screen("pull stats", size, |m| {
            let world = stats_world(&[], &[]);
            let record = crate::fixtures::unlaunched(&world);
            let plan = crate::fixtures::planned_move_of(
                &world,
                "stats",
                "ideas",
                |cwd| agent_core::sessions::SessionStatus::Exited { cwd },
                record,
            );
            move_box(m, "stats", "ideas", Stage::Planned(plan))
        });
        let context = format!("{size:?}");
        let says = ["It starts there as ideas, with its task sent again."];
        assert_says(&shown, &says, &context);
        assert!(!shown.contains("conversation"), "{shown}");
    }
}

#[test]
fn the_agent_this_runs_in_is_refused_only_on_the_row_of_a_new_repo() {
    let refused = "session this runs in";
    for size in SIZES {
        let listed = {
            let m = crate::fixtures::fleet(8);
            let repos = crate::model::repo_matches(m.snapshot(), m.catalogue.searched(), "");
            repos[0].path().display().to_string()
        };
        let shown = |typed: &str| {
            move_screen("pull stats", size, |m| {
                m.own_session = Some(name("stats"));
                move_field(m, "stats", typed)
            })
        };
        let context = format!("{size:?}");
        let empty = shown("");
        let says = ["to ›  a repo you have  ", " agent-tui0 ", "↑↓ choose"];
        assert_says(&empty, &says, &context);
        assert_says(&shown("/a/"), &[refused], &context);
        let new = shown("ideas");
        assert_says(&new, &[refused, "new repo", "Esc close"], &context);
        let repo = shown(&listed);
        assert_says(&repo, &["⏎ next"], &context);
        assert!(!repo.contains(refused), "{repo}");
        assert!(!empty.contains(refused), "{empty}");
        assert!(!new.contains("⏎"), "{new}");
    }
}

#[test]
fn the_footer_offers_no_pin_on_an_agent_that_is_moving() {
    let mut m = crate::fixtures::fleet_beside(8, &["stats"]);
    m.set_cursor(Cursor::Entry(name("stats")));
    let footer = |m: &mut Model| screen(&render(m, (200, 50))).pop().expect("a footer");
    assert!(footer(&mut m).contains("m unpin") || footer(&mut m).contains("m pin"));
    let ticket = m.ticket();
    let moving = crate::moving::Moving {
        from: name("stats"),
        to: name("ideas"),
        called: crate::model::Mention::Title("stats".into()),
        ticket,
    };
    m.in_flight.start_move(moving).expect("idle");
    let shown = footer(&mut m);
    assert!(
        !shown.contains("m unpin") && !shown.contains("m pin"),
        "{shown}"
    );
}

#[test]
fn a_repo_already_is_said_to_be_one_and_a_move_cut_short_only_that_it_finishes() {
    for size in SIZES {
        let context = format!("{size:?}");
        let shown = move_screen("pull stats", size, |m| {
            let world = stats_world(&["a"], &[]);
            world.nested(world.own_folder("stats").path().into(), Some(work(2, 3)));
            let plan = move_plan(&world, "stats", "ideas");
            move_box(m, "stats", "ideas", Stage::Planned(plan))
        });
        let repo = "Its folder is a repo already.";
        assert_says(&shown, &[repo], &context);
        let shown = move_screen("pull stats", size, |m| {
            move_box(m, "stats", "ideas", Stage::Planned(move_cut_short()))
        });
        let says = ["Move pull stats", "Finishes its move to ", "⏎ finish"];
        assert_says(&shown, &says, &context);
        assert!(!shown.contains("repo.") && !shown.contains("conversation"));
    }
}

/// The plan for a move that got as far as moving the folder.
fn move_cut_short() -> agent_core::ops::MovePlan {
    let world = stats_world(&["a"], &[]);
    let plan = move_plan(&world, "stats", "ideas");
    let to = plan.destination().path().to_path_buf();
    let folder = world.layout.own_folder("stats".parse().expect("parses"));
    let from = folder.path().to_path_buf();
    world.journal().meanwhile(move |_| {
        if !from.exists() {
            std::panic::resume_unwind(Box::new(()));
        }
    });
    let go = std::panic::AssertUnwindSafe(|| agent_core::ops::move_to_repo(world.svc(), plan));
    assert!(std::panic::catch_unwind(go).is_err());
    world.journal().alone();
    let again = agent_core::ops::plan_move(world.svc(), &folder, &to).expect("plans");
    again.elsewhere().expect("not own")
}

#[test]
fn the_footer_offers_a_move_only_on_an_agent_with_no_repo_and_never_beside_marks() {
    let offered = |m: &mut Model| {
        let shown = screen(&render(m, (200, 50)));
        shown.last().expect("a footer").contains("M move")
    };
    let mut m = crate::fixtures::fleet_beside(8, &["stats"]);
    m.set_cursor(Cursor::Entry(name("stats")));
    assert!(offered(&mut m));
    m.track(&name("payroll-fix-3")).mark = crate::marks::Mark::Marked;
    assert!(!offered(&mut m), "marked");
    m.track(&name("payroll-fix-3")).mark = crate::marks::Mark::Unmarked;
    m.own_session = Some(name("stats"));
    assert!(offered(&mut m), "its own can still be continued");
    m.own_session = None;
    m.set_cursor(Cursor::Entry(name("payroll-fix-3")));
    assert!(!offered(&mut m), "has a repo");
}
