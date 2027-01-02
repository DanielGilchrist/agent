use super::*;

fn detached(sha: &str) -> agent_core::branches::Checkout {
    agent_core::branches::Checkout::Detached(sha.into())
}

#[test]
fn the_second_tab_is_named_for_where_the_checkout_is() {
    assert_eq!(
        second_tab(&Compared::Trunk {
            branch: branch_name("main"),
            base: crate::fixtures::origin_main()
        }),
        "Unpushed"
    );
    for other in [
        Compared::Branch {
            branch: branch_name("x"),
            base: crate::fixtures::origin_main(),
        },
        Compared::Detached {
            sha: "abc".into(),
            base: crate::fixtures::origin_main(),
        },
        Compared::NoBase {
            checkout: detached("x"),
        },
    ] {
        assert_eq!(second_tab(&other), "Branch");
    }
}

#[test]
fn changes_title_shows_all_three_tabs_while_they_fit_and_only_the_active_one_below_that() {
    let title = |tab, width| text(&Line::from(changes_tabs(tab, bold(), width)));
    assert_eq!(
        title(ChangesTab::Files, 40),
        "[3] Files · Branches · Commits"
    );
    assert_eq!(
        title(ChangesTab::Branches, 30),
        "[3] Files · Branches · Commits"
    );
    assert_eq!(title(ChangesTab::Files, 29), "[3] Files");
    assert_eq!(title(ChangesTab::Branches, 29), "[3] Branches");
    assert_eq!(title(ChangesTab::Commits, 29), "[3] Commits");
    let bold_of = |tab| {
        changes_tabs(tab, bold(), 40)
            .into_iter()
            .filter(|s| s.style.add_modifier.contains(Modifier::BOLD))
            .map(|s| s.content.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(bold_of(ChangesTab::Files), ["Files"]);
    assert_eq!(bold_of(ChangesTab::Branches), ["Branches"]);
    assert_eq!(bold_of(ChangesTab::Commits), ["Commits"]);
}

#[test]
fn each_tab_totals_its_own_files() {
    use agent_core::changes::{Change, Lines, TrackedState};
    let change = |path: &str, added, removed| {
        Change::tracked(
            path,
            Lines::Counted { added, removed },
            TrackedState::Committed,
        )
    };
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    m.changes_view = crate::tree::ChangesView::Flat;
    let Some(crate::track::FactsRead::Read(read)) = m.track(&name("obs-layout-4")).facts.as_mut()
    else {
        panic!("facts")
    };
    let facts = &mut read.inspected.facts;
    facts.ahead = 24;
    facts.compared = Compared::Branch {
        branch: branch_name("fix"),
        base: crate::fixtures::origin_main(),
    };
    facts.changed = vec![change("a.rs", 50, 5), change("b.rs", 7, 1)];
    facts.pending = vec![change("b.rs", 2, 0)];
    let mut shown = Vec::new();
    // First pass: Files (uncommitted). Second pass: drilled into HEAD branch.
    for pass in 0..2 {
        if pass == 1 {
            m.show_tab(ChangesTab::Branches);
            m.enter_changes();
            let _ = m.drill_into_selected();
        }
        let laid = laid(&mut m, (200, 50));
        let ChangesPanel { panel, title, .. } = panel_3(&laid);
        let diff = total(title).expect("git was read");
        shown.push((
            texts(&panel.lines)[0].clone(),
            diff.files,
            diff.added,
            diff.removed,
            panel.lines.len(),
        ));
    }
    assert_eq!(
        shown[0].0.trim(),
        "b.rs                                             +2"
    );
    assert_eq!(
        shown[1].0.trim_start_matches('▌').trim(),
        "a.rs                                         +50 −5"
    );
    assert_eq!(shown[0].1, 1);
    assert_eq!((shown[0].2, shown[0].3), (2, 0));
    assert_eq!(shown[0].4, 1, "one file");
    assert_eq!((shown[1].1, shown[1].2, shown[1].3), (2, 57, 6));
    assert_eq!(shown[1].4, 2, "two branch files");
}

#[test]
fn untracked_files_add_their_lines_to_each_tabs_totals_and_rows() {
    use agent_core::changes::{Added, Change, Lines, TrackedState};
    let new_file = Change::untracked("new.rs", Added::Counted(9));
    let empty_file = Change::untracked("empty.rs", Added::Counted(0));
    let edited = Change::tracked(
        "a.rs",
        Lines::Counted {
            added: 1,
            removed: 2,
        },
        TrackedState::Committed,
    );
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    m.changes_view = crate::tree::ChangesView::Flat;
    let Some(crate::track::FactsRead::Read(read)) = m.track(&name("obs-layout-4")).facts.as_mut()
    else {
        panic!("facts")
    };
    read.inspected.facts.compared = Compared::Branch {
        branch: branch_name("fix"),
        base: crate::fixtures::origin_main(),
    };
    read.inspected.facts.changed = vec![edited.clone(), new_file.clone()];
    read.inspected.facts.pending = vec![new_file, empty_file];
    let mut totals = Vec::new();
    for pass in 0..2 {
        if pass == 1 {
            m.show_tab(ChangesTab::Branches);
            m.enter_changes();
            let _ = m.drill_into_selected();
        }
        let laid = laid(&mut m, (200, 50));
        let ChangesPanel { panel, title, .. } = panel_3(&laid);
        let diff = total(title).expect("git was read");
        let rows = texts(&panel.lines).join("\n");
        assert!(rows.contains("new +9"), "a new file's row says so\n{rows}");
        if pass == 0 {
            let row = rows
                .lines()
                .find(|l| l.contains("empty.rs"))
                .expect("the uncommitted tab lists the empty file");
            assert!(row.trim_end().ends_with("new"), "{row}");
        }
        totals.push((diff.files, diff.added, diff.removed));
    }
    assert_eq!(totals, [(2, 9, 0), (2, 10, 2)]);
}

fn untracked_facts() -> WorktreeFacts {
    use agent_core::changes::{Added, Change};
    WorktreeFacts {
        changed: vec![
            Change::untracked(
                "src/payroll/deeply/nested/new_calculator.rs",
                Added::Counted(9),
            ),
            Change::untracked("assets/logo.png", Added::Binary),
        ],
        ..crate::fixtures::unchanged()
    }
}

#[test]
fn a_new_files_row_keeps_part_of_its_name_beside_new_and_its_lines() {
    let facts = untracked_facts();
    for width in [30, 24, 20] {
        let rows = texts(&changes(&flat(&facts), &HashMap::new(), width, 2, None));
        assert!(rows[0].contains("new +9"), "{width}: {:?}", rows[0]);
        assert!(rows[0].contains(".rs"), "{width}: {:?}", rows[0]);
        assert!(rows[1].contains("new bin"), "{width}: {:?}", rows[1]);
        assert!(rows[1].contains("png"), "{width}: {:?}", rows[1]);
    }
}

#[test]
fn a_folder_sums_new_files_lines_dim_and_without_saying_new() {
    let counts = Counts {
        added: 9,
        new: 1,
        ..Counts::default()
    };
    let (folder, _) = count_cells(counts, true);
    assert_eq!(folder.content, "+9");
    assert_eq!(folder.style, dim());
    let (file, _) = count_cells(counts, false);
    assert_eq!(file.content, "new +9");
    assert_eq!(file.style, success());
}

#[test]
fn changed_files_keep_their_meaningful_tail() {
    assert_eq!(
        tail("agent-tui/crates/core/src/activity.rs", 40),
        "core/src/activity.rs"
    );
    assert_eq!(
        tail("agent-tui/crates/core/src/activity.rs", 15),
        "src/activity.rs"
    );
    assert_eq!(
        tail("agent-tui/crates/core/src/activity.rs", 9),
        "…ivity.rs"
    );
    assert_eq!(tail("Cargo.toml", 20), "Cargo.toml");
}

#[test]
fn changes_line_up_their_counts_and_say_how_many_more() {
    let facts = facts();
    let none = HashMap::new();
    assert_eq!(
        texts(&changes(&flat(&facts), &none, 34, 4, None)),
        [
            " MM src/payroll/calc.ts     +98 −52",
            " A  payroll/calc.test.ts    +24    ",
            "    logo.png                bin    ",
            " ?? notes.md                new    ",
        ]
    );
    let short = changes(&flat(&facts), &none, 34, 3, None);
    assert_eq!(texts(&short)[2], " +2 more");
    let cursor = changes(&flat(&facts), &none, 34, 2, Some(3));
    assert_eq!(
        texts(&cursor),
        [
            "    logo.png                bin    ",
            "▌?? notes.md                new    ",
        ],
        "the rows scroll to keep the cursor in view"
    );
}

#[test]
fn a_conflicted_file_shows_uu_in_the_warning_colour() {
    let spans = file_marker(FileState::Conflicted);
    assert_eq!(text(&Line::from(spans.clone())), "UU ");
    assert_eq!(spans[0].style.fg, Some(palette().warning));
}

#[test]
fn markers_colour_the_staged_and_unstaged_parts() {
    let facts = facts();
    let rows = flat(&facts);
    let colours = |row: &TreeRow| -> Vec<(String, Option<Color>)> {
        marker(row)
            .into_iter()
            .map(|s| (s.content.to_string(), s.style.fg))
            .collect()
    };
    let ok = Some(palette().success);
    let err = Some(palette().error);
    assert_eq!(
        colours(&rows[0]),
        [("M".into(), ok), ("M".into(), err), (" ".into(), None)]
    );
    assert_eq!(
        colours(&rows[1]),
        [("A".into(), ok), (" ".into(), None), (" ".into(), None)]
    );
    assert_eq!(colours(&rows[3]), [("??".into(), err), (" ".into(), None)]);
}

#[test]
fn folders_mark_what_is_pending_under_them() {
    let mut facts = facts();
    facts.changed[0].path = "a/calc.ts".into();
    facts.changed[1].path = "b/new.ts".into();
    facts.changed[2].path = "c/old.png".into();
    let rows = crate::tree::build(
        &facts.changed,
        crate::tree::ChangesView::Tree,
        &HashSet::new(),
    );
    let folder = |label: &str| {
        let row = rows.iter().find(|r| r.label == label).expect("a row");
        marker(row)
            .into_iter()
            .map(|s| s.content.to_string())
            .collect::<String>()
    };
    assert_eq!(folder("a"), "●● ");
    assert_eq!(folder("b"), "●  ");
    assert_eq!(folder("c"), "   ");
}

#[test]
fn markers_never_push_a_row_past_the_width() {
    let facts = facts();
    let none = HashMap::new();
    for width in [20, 26, 34, 60] {
        for line in changes(&flat(&facts), &none, width, 4, None) {
            assert!(line.width() <= width + 1, "{width}: {:?}", text(&line));
        }
    }
}

#[test]
fn changes_says_no_repo_and_the_key_that_opens_the_folder_only_where_it_does() {
    use crate::model::{ActivityRow, Mode, Origin};
    let document = Focused::Main(
        Origin::Activity {
            offset: 0,
            row: ActivityRow::Main,
        },
        None,
    );
    let places = [
        (Focused::Agents, None),
        (Focused::activity(), None),
        (Focused::Changes, None),
        (document, None),
        (Focused::Agents, Some(Mode::Nav)),
        (Focused::Agents, Some(Mode::Agent)),
    ];
    for size in SIZES {
        let mut at_rest = None;
        for (panel, connected) in &places {
            let mut m = titled(1, "pull stats");
            m.set_cursor(Cursor::Entry(name("stats")));
            if let Some(mode) = connected {
                crate::fixtures::connect(&mut m, "stats", *mode);
            }
            m.panel = panel.clone();
            m.settle();
            let shown = screen(&render(&mut m, size)).join("\n");
            assert!(shown.contains("[3] Files"), "{shown}");
            for git in ["Branches", "Commits", "no checkout"] {
                assert!(!shown.contains(git), "{git}: {shown}");
            }
            if matches!(panel, Focused::Changes) {
                for key in ["tab:", "flat", "tree"] {
                    assert!(!shown.contains(key), "{key}: {shown}");
                }
            }
            if connected.is_none() {
                let before = *at_rest.get_or_insert(m.areas.changes_panel);
                assert_eq!(m.areas.changes_panel, before, "{panel:?}");
            }
            assert_eq!(m.areas.changes_panel.height, 3, "{panel:?}, {size:?}");
            let footer = crate::keymap::footer(
                &crate::keymap::Situation::of(&m),
                &crate::keymap::Spelling::of(&m.keys),
            );
            let offered = footer
                .iter()
                .any(|hint| hint.keys == "e" && hint.label == "edit folder");
            let context = format!("{panel:?}, {connected:?}, {size:?}\n{shown}");
            if matches!(panel, Focused::Agent { .. } | Focused::Changes) {
                assert!(offered, "{context}");
            }
        }
    }
}

#[test]
fn shared_files_are_marked_in_changes_and_named_in_the_diffs_title() {
    let mut m = fleet(8);
    m.set_cursor(Cursor::Entry(name("rate-limit-1")));
    let first = laid(&mut m, (200, 50));
    let ChangesPanel { panel, title, .. } = panel_3(&first);
    assert!(matches!(title, ChangesTitle::Files { shared: 1, .. }));
    let flow = panel
        .lines
        .iter()
        .find(|l| text(l).contains("flow.ts"))
        .expect("flow.ts is listed");
    let marker = flow
        .spans
        .iter()
        .find(|s| s.content == "∩ ")
        .expect("a shared marker");
    assert_eq!(marker.style.fg, Some(Color::Yellow));
    assert!(
        !agent_lines(&first).iter().any(|l| l.contains("overlap")),
        "[2] no longer carries git"
    );

    assert_eq!(
        others_on(&m, &name("rate-limit-1"), Path::new("src/triage/flow.ts")),
        ["auth-refresh-2", "obs-layout-4", "payroll-fix-3"].map(String::from),
        "who else changed it, for the diff's title"
    );
}

#[test]
fn changes_panel_shows_no_changes_when_clean() {
    let mut m = fleet(8);
    m.show_view(Tab::Overview);
    let done = name("auth-refresh-2");
    m.set_cursor(Cursor::Entry(done.clone()));
    m.set_test_facts(
        &done,
        Ok(WorktreeFacts {
            ahead: 0,
            ..crate::fixtures::unchanged()
        }),
    );
    let first = laid(&mut m, (200, 50));
    let ChangesPanel { panel, title, .. } = panel_3(&first);
    assert_eq!(total(title).map(|total| total.files), Some(0));
    assert_eq!(texts(&panel.lines), [" no changes"]);
    assert!(
        panel.lines[0].spans[1]
            .style
            .add_modifier
            .contains(Modifier::DIM),
        "a worktree row isn't a file"
    );
    assert_eq!(first.focus, Focused::Agents);
}

fn changes_rows(m: &mut Model) -> Vec<String> {
    let laid = laid(m, (80, 40));
    let ChangesPanel { panel, .. } = panel_3(&laid);
    texts(&panel.lines)
}

#[test]
fn changes_stays_on_screen_and_says_no_changes_for_a_clean_worktree() {
    let mut m = fleet(8);
    let who = name("auth-refresh-2");
    m.set_cursor(Cursor::Entry(who.clone()));
    m.set_test_facts(&who, Ok(crate::fixtures::unchanged()));
    assert_eq!(changes_rows(&mut m), [" no changes"]);
}

#[test]
fn changes_says_it_is_reading_git_only_while_the_facts_are_asked_for() {
    let mut m = fleet(8);
    let who = name("auth-refresh-2");
    m.set_cursor(Cursor::Entry(who.clone()));
    m.track(&who).facts = None;
    m.track(&who).inspection = None;
    assert_eq!(changes_rows(&mut m), [" git not read yet"]);
    m.track(&who).inspection = Some(crate::fixtures::inspection(m.clock.mono()));
    assert_eq!(changes_rows(&mut m), [" reading git…"]);
}

#[test]
fn changes_keeps_the_focus_when_it_becomes_vacant_under_the_cursor() {
    let mut m = fleet(8);
    let who = name("payroll-fix-3");
    m.set_cursor(Cursor::Entry(who.clone()));
    m.enter_changes_at(1);
    m.set_test_facts(&who, Ok(crate::fixtures::unchanged()));
    let laid = laid(&mut m, (80, 40));
    assert_eq!(laid.focus, Focused::Changes);
}

#[test]
fn a_failure_with_nothing_listed_asks_for_one_row() {
    let mut m = fleet(8);
    let who = name("auth-refresh-2");
    m.set_cursor(Cursor::Entry(who.clone()));
    m.set_test_facts(&who, Ok(crate::fixtures::unchanged()));
    m.set_test_facts(&who, Err(Cause::message("fatal: not a repo".into())));
    for tab in [ChangesTab::Files, ChangesTab::Commits] {
        m.show_tab(tab);
        assert_eq!(changes_rows(&mut m), [" git: fatal: not a repo"]);
        let entry = m.selected_entry().expect("an agent");
        assert_eq!(changes_content_rows(&m, entry), 1);
    }
}

#[test]
fn changes_stays_on_screen_and_gives_git_s_error_when_it_cannot_be_read() {
    let mut m = fleet(8);
    let who = name("auth-refresh-2");
    m.set_cursor(Cursor::Entry(who.clone()));
    m.track(&who).facts = None;
    m.set_test_facts(&who, Err(Cause::message("fatal: not a repo".into())));
    assert_eq!(changes_rows(&mut m), [" git: fatal: not a repo"]);
}

#[test]
fn activity_stays_on_screen_for_an_agent_that_has_reported_nothing() {
    let mut m = fleet(8);
    let who = name("auth-refresh-2");
    m.set_cursor(Cursor::Entry(who.clone()));
    m.activities.as_mut().expect("loaded").remove(&who);
    let laid = laid(&mut m, (80, 40));
    assert_eq!(agent_lines(&laid), [" no activity recorded"]);
    assert!(
        laid.agent.expect("[2] shows").rows.is_empty(),
        "there is no row to put a cursor on"
    );
}

#[test]
fn lower_panels_never_collapse_below_minimum_height() {
    for height in 10..=24 {
        let mut m = fleet(8);
        m.show_view(Tab::Overview);
        m.set_cursor(Cursor::Entry(name("payroll-fix-3")));
        m.show_tab(ChangesTab::Branches);
        let laid = laid(&mut m, (80, height));
        let Some(ChangesPanel { panel, .. }) = laid.changes.as_ref() else {
            continue;
        };
        assert!(
            usize::from(panel.area.height) >= PANEL_MIN,
            "{height} rows: [3] is {} tall",
            panel.area.height
        );
        let detail = &panel_2(&laid).panel;
        assert!(
            usize::from(detail.area.height) >= PANEL_MIN,
            "{height} rows: [2] is {} tall",
            detail.area.height
        );
    }
}

#[test]
fn border_text_needs_a_gap_beside_the_title() {
    let title = vec![Span::raw("[2] "), Span::raw("obs-layout-4")];
    assert!(fits_beside(&title, 11, 16 + 7 + 11));
    assert!(!fits_beside(&title, 11, 16 + 6 + 11));
}

#[test]
fn the_tree_compresses_chains_indents_and_sums_folder_counts() {
    let mut m = tree_fleet();
    let text = screen(&render(&mut m, (100, 50))).join("\n");
    assert!(text.contains("▼ crates/tui/src"), "{text}");
    assert!(text.contains("▼ view"), "{text}");
    assert!(text.contains("▼ docs"), "{text}");
    assert!(text.contains("+16 −3"), "the folder sums its files\n{text}");
    let rows = screen(&render(&mut m, (100, 50)));
    let indent = |needle: &str| rows.iter().find_map(|r| r.find(needle)).expect(needle);
    assert!(indent("lib.rs") > indent("crates/tui/src") - 2);
    assert!(indent("sidebar.rs") > indent("lib.rs"));
}

#[test]
fn folder_counts_are_dim_and_file_counts_are_coloured() {
    let mut m = tree_fleet();
    let terminal = render(&mut m, (100, 50));
    let buffer = terminal.backend().buffer();
    let rows = screen(&terminal);
    let sidebar = usize::from(m.areas.sidebar.width) + 2;
    let at = |needle: &str| {
        let y = rows.iter().position(|r| r.contains(needle)).expect(needle);
        let x = rows[y]
            .chars()
            .take(sidebar)
            .enumerate()
            .filter_map(|(x, c)| (c == '+').then_some(x))
            .last()
            .expect("a count");
        buffer[(u16::try_from(x).expect("x"), u16::try_from(y).expect("y"))].clone()
    };
    let folder = at("▼ crates/tui/src");
    let file = at("lib.rs");
    assert_eq!(folder.fg, dim().fg.unwrap_or(Color::Reset));
    assert!(folder.modifier.contains(dim().add_modifier));
    assert_eq!(file.fg, success().fg.unwrap_or(Color::Reset));
}

#[test]
fn a_folder_in_main_lists_the_files_under_it_with_counts() {
    let mut m = tree_fleet();
    m.enter_changes();
    let text = screen(&render(&mut m, (140, 40))).join("\n");
    assert!(text.contains("[0] crates/tui/src/"), "{text}");
    assert!(text.contains("3 files"), "{text}");
    assert!(text.contains("view/sidebar.rs"), "{text}");
    assert!(
        !text.contains("docs/design.md ") || !text.contains("design.md  +1"),
        "only its own files"
    );
}

#[test]
fn a_folder_lists_its_files_then_a_section_per_file_and_says_how_many_were_left_out() {
    use crate::document::{Doc, FolderDocs, FolderFile};
    use agent_core::changes::FileDiff;
    let mut m = tree_fleet();
    m.enter_changes();
    m.settle();
    let before = screen(&render(&mut m, (140, 40))).join("\n");
    assert!(
        before.contains("view/sidebar.rs"),
        "the list shows at once\n{before}"
    );
    assert!(!before.contains("@@"), "{before}");

    let key = m
        .docs
        .due(m.clock.mono() + crate::document::REST)
        .expect("due");
    let crate::document::Key::Folder(folder) = &key else {
        panic!("a folder is read as a folder");
    };
    let crate::document::DiffOf::Checkout { base, .. } = &folder.of else {
        panic!("it is of the checkout");
    };
    assert_eq!(
        *base,
        agent_core::changes::DiffBase::Head,
        "the Uncommitted tab reads against HEAD"
    );
    let files = folder
        .files
        .iter()
        .map(|change| FolderFile {
            change: change.clone(),
            diff: Ok(FileDiff::Text {
                lines: vec!["@@ -1 +1 @@".into(), "-old".into(), "+new".into()],
                more: 0,
            }),
        })
        .collect();
    m.docs.loaded(
        &key,
        Ok(Doc::Folder(FolderDocs {
            files,
            more_files: 4,
        })),
        m.clock.mono(),
    );
    m.settle();
    let text = screen(&render(&mut m, (140, 80))).join("\n");
    assert_eq!(text.matches("@@ -1 +1 @@").count(), 3, "{text}");
    assert!(text.contains("+new"), "{text}");
    assert!(
        text.contains("+4 more files, open one to see its diff"),
        "{text}"
    );
}
