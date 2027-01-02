use super::*;

fn with_paths(m: &mut Model, paths: &[&str]) {
    let changed: Vec<agent_core::changes::Change> = paths
        .iter()
        .map(|p| {
            agent_core::changes::Change::tracked(
                *p,
                agent_core::changes::Lines::Counted {
                    added: 2,
                    removed: 1,
                },
                agent_core::changes::TrackedState::Committed,
            )
        })
        .collect();
    m.set_test_facts(
        &name("fix"),
        Ok(agent_core::changes::WorktreeFacts {
            pending: changed.clone(),
            changed,
            ..crate::fixtures::unchanged()
        }),
    );
    m.settle();
}

const PATHS: [&str; 5] = [
    "a/b/one.rs",
    "a/b/two.rs",
    "a/c/three.rs",
    "top.rs",
    "z/deep/er/four.rs",
];

#[test]
fn the_tree_is_the_default_and_a_backtick_switches_to_the_flat_list_and_back() {
    assert_eq!(crate::fixtures::model("/").changes_view, ChangesView::Tree);
    let mut m = model(&[]);
    m.changes_view = ChangesView::Tree;
    with_paths(&mut m, &PATHS);
    m.enter_changes();
    assert_eq!(tree_labels(&m)[0], "a");
    m.enter_changes_at(8);
    assert_eq!(tree_labels(&m)[8], "top.rs");
    update(&mut m, key(KeyCode::Char('`')));
    assert_eq!(m.changes_view, ChangesView::Flat);
    assert_eq!(
        crate::fixtures::on_changes_row(&m),
        Some(3),
        "the cursor stays on top.rs"
    );
    update(&mut m, key(KeyCode::Char('`')));
    assert_eq!(m.changes_view, ChangesView::Tree);
    assert_eq!(crate::fixtures::on_changes_row(&m), Some(8));
}

#[test]
fn changes_start_on_files_tab_and_brackets_cycle_all_three_tabs() {
    let mut m = model(&[]);
    m.changes_view = ChangesView::Flat;
    with_scopes(&mut m);
    assert_eq!(m.place().tab(), ChangesTab::Files);
    assert_eq!(tree_labels(&m), ["a/hot.rs"], "only uncommitted files");
    assert_eq!(m.changes().len(), 1);
    m.enter_changes();
    update(&mut m, key(KeyCode::Char(']')));
    assert_eq!(m.place().tab(), ChangesTab::Branches);
    update(&mut m, key(KeyCode::Char(']')));
    assert_eq!(m.place().tab(), ChangesTab::Commits);
    update(&mut m, key(KeyCode::Char(']')));
    assert_eq!(m.place().tab(), ChangesTab::Files);
    update(&mut m, key(KeyCode::Char('[')));
    assert_eq!(m.place().tab(), ChangesTab::Commits);
    update(&mut m, key(KeyCode::Char('[')));
    assert_eq!(m.place().tab(), ChangesTab::Branches);
    update(&mut m, key(KeyCode::Char('1')));
    update(&mut m, key(KeyCode::Char('3')));
    assert_eq!(
        m.place().tab(),
        ChangesTab::Branches,
        "refocusing keeps the tab"
    );
}

#[test]
fn the_bracket_hint_names_the_next_changes_tab() {
    let mut m = model(&[]);
    with_scopes(&mut m);
    m.set_cursor(crate::model::Cursor::Entry(name("fix")));
    let hint = |m: &Model| crate::keymap::Situation::of(m).next_changes_tab;
    assert_eq!(hint(&m), "tab: branches");
    m.cycle_changes_tab(Direction::Forward);
    assert_eq!(hint(&m), "tab: commits");
    m.cycle_changes_tab(Direction::Forward);
    assert_eq!(hint(&m), "tab: files");
}

#[test]
fn switching_back_to_files_tab_resets_cursor_to_first_row() {
    let mut m = model(&[]);
    m.changes_view = ChangesView::Flat;
    with_scopes(&mut m);
    m.enter_changes();
    update(&mut m, key(KeyCode::Char(']')));
    update(&mut m, key(KeyCode::Char('[')));
    assert_eq!(m.place().tab(), ChangesTab::Files);
    assert_eq!(crate::fixtures::on_changes_row(&m), Some(0));
}

#[test]
fn the_diff_under_the_cursor_is_read_against_the_tab_it_is_in() {
    use agent_core::changes::DiffBase;
    let mut m = model(&[]);
    m.changes_view = ChangesView::Flat;
    with_scopes(&mut m);
    crate::fixtures::read_refs(&mut m);
    let base = |m: &Model| match m.hovered_document() {
        Some((
            Key::Diff(DiffKey {
                of: crate::document::DiffOf::Checkout { base, .. },
                ..
            }),
            _,
        )) => base,
        other => panic!("a diff, got {other:?}"),
    };
    m.enter_changes();
    assert_eq!(base(&m), DiffBase::Head);
    update(&mut m, key(KeyCode::Char(']')));
    update(&mut m, key(KeyCode::Enter));
    assert_eq!(base(&m), DiffBase::Fork(crate::fixtures::origin_main()));
}

#[test]
fn enter_on_a_folder_folds_it_and_the_cursor_stays_on_it() {
    let mut m = model(&[]);
    m.changes_view = ChangesView::Tree;
    with_paths(&mut m, &PATHS);
    m.enter_changes_at(1);
    assert_eq!(
        tree_labels(&m),
        [
            "a",
            "b",
            "one.rs",
            "two.rs",
            "c",
            "three.rs",
            "z/deep/er",
            "four.rs",
            "top.rs"
        ]
    );
    update(&mut m, key(KeyCode::Enter));
    assert_eq!(
        crate::fixtures::on_changes_row(&m),
        Some(1),
        "Enter folds instead of opening [0]"
    );
    assert_eq!(
        tree_labels(&m),
        ["a", "b", "c", "three.rs", "z/deep/er", "four.rs", "top.rs"]
    );
    update(&mut m, key(KeyCode::Enter));
    assert_eq!(tree_labels(&m).len(), 9);
    m.enter_changes_at(2);
    update(&mut m, key(KeyCode::Enter));
    assert!(
        matches!(m.panel, Panel::Main(..)),
        "a file still opens its diff"
    );
}

#[test]
fn dash_folds_everything_equals_opens_everything_and_the_state_is_per_agent() {
    let mut m = model(&[]);
    m.changes_view = ChangesView::Tree;
    with_paths(&mut m, &PATHS);
    m.enter_changes_at(2);
    update(&mut m, key(KeyCode::Char('-')));
    assert_eq!(tree_labels(&m), ["a", "z/deep/er", "top.rs"]);
    assert_eq!(
        crate::fixtures::on_changes_row(&m),
        Some(0),
        "the cursor goes to the folder holding its row"
    );
    with_paths(&mut m, &["a/b/one.rs", "new/file.rs", "top.rs"]);
    assert_eq!(
        tree_labels(&m),
        ["a/b", "new", "file.rs", "top.rs"],
        "a closed folder stays closed while the files change and a new one starts open"
    );
    update(&mut m, key(KeyCode::Char('=')));
    assert_eq!(tree_labels(&m).len(), 5);
    let other = name("api");
    assert!(
        m.tracked(&other)
            .is_none_or(|t| t.collapsed(&TreeSource::Uncommitted).is_empty())
    );
}

#[test]
fn a_closed_chain_stays_closed_when_it_splits_and_when_it_merges_back() {
    let mut m = model(&[]);
    m.changes_view = ChangesView::Tree;
    with_paths(&mut m, &["a/b/c/x.rs", "top.rs"]);
    m.enter_changes();
    update(&mut m, key(KeyCode::Enter));
    assert_eq!(tree_labels(&m), ["a/b/c", "top.rs"]);
    assert_eq!(closed(&m), ["a/b/c"]);

    with_paths(&mut m, &["a/b/c/x.rs", "a/y.rs", "top.rs"]);
    assert_eq!(tree_labels(&m), ["a", "b/c", "y.rs", "top.rs"]);
    let rows = m.change_list();
    assert_eq!(rows[0].node, crate::tree::Node::Folder { open: true });
    assert_eq!(rows[1].node, crate::tree::Node::Folder { open: false });

    with_paths(&mut m, &["a/b/c/x.rs", "top.rs"]);
    assert_eq!(tree_labels(&m), ["a/b/c", "top.rs"], "merged and closed");
}

#[test]
fn closing_an_outer_folder_keeps_a_chain_it_merges_into_closed_and_enter_opens_all_of_it() {
    let mut m = model(&[]);
    m.changes_view = ChangesView::Tree;
    with_paths(&mut m, &["a/b/c/x.rs", "a/y.rs"]);
    m.enter_changes();
    update(&mut m, key(KeyCode::Enter));
    assert_eq!(closed(&m), ["a"]);
    with_paths(&mut m, &["a/b/c/x.rs"]);
    assert_eq!(tree_labels(&m), ["a/b/c"]);
    assert_eq!(
        m.change_list()[0].node,
        crate::tree::Node::Folder { open: false },
        "the outer folder was closed"
    );
    m.enter_changes();
    update(&mut m, key(KeyCode::Enter));
    assert!(closed(&m).is_empty(), "{:?}", closed(&m));
    assert_eq!(tree_labels(&m), ["a/b/c", "x.rs"]);
}

#[test]
fn dash_closes_the_intermediate_folders_of_a_chain_too() {
    let mut m = model(&[]);
    m.changes_view = ChangesView::Tree;
    with_paths(&mut m, &["a/b/c/x.rs", "top.rs"]);
    m.enter_changes();
    update(&mut m, key(KeyCode::Char('-')));
    assert_eq!(closed(&m), ["a", "a/b", "a/b/c"]);
    with_paths(&mut m, &["a/b/c/x.rs", "a/b/y.rs", "top.rs"]);
    assert_eq!(
        tree_labels(&m),
        ["a/b", "top.rs"],
        "still closed after a split"
    );
}

#[test]
fn closed_folders_that_no_longer_exist_are_forgotten() {
    let mut m = model(&[]);
    m.changes_view = ChangesView::Tree;
    with_paths(&mut m, &["a/b/x.rs", "d/y.rs"]);
    update(&mut m, key(KeyCode::Char('3')));
    update(&mut m, key(KeyCode::Char('-')));
    assert_eq!(closed(&m), ["a", "a/b", "d"]);
    with_paths(&mut m, &["d/y.rs"]);
    assert_eq!(closed(&m), ["d"]);
}

#[test]
fn the_changes_cursor_stays_on_its_file_when_rows_appear_above_it() {
    let mut m = model(&[]);
    m.changes_view = ChangesView::Tree;
    with_paths(&mut m, &["b.rs", "c.rs"]);
    update(&mut m, key(KeyCode::Char('3')));
    update(&mut m, key(KeyCode::Char('j')));
    let on = |m: &Model| m.file_under_cursor().map(|(_, f)| f);
    assert_eq!(on(&m), Some("c.rs".into()));
    let refreshed = |m: &mut Model, paths: &[&str]| {
        let changed: Vec<agent_core::changes::Change> = paths
            .iter()
            .map(|p| agent_core::changes::Change::untracked(*p, agent_core::changes::Added::Unread))
            .collect();
        update(
            m,
            Msg::Inspected {
                name: name("fix"),
                stacking: Stacking::default(),
                read: Ok(Inspected::of(agent_core::changes::WorktreeFacts {
                    pending: changed.clone(),
                    changed,
                    ..crate::fixtures::unchanged()
                })),
                created: Ok(Vec::new()),
            },
        );
    };
    m.track(&name("fix")).inspection = Some(crate::fixtures::inspection(m.clock.mono()));
    refreshed(&mut m, &["a.rs", "aa/z.rs", "b.rs", "c.rs"]);
    assert_eq!(on(&m), Some("c.rs".into()), "rows above came and went");
    refreshed(&mut m, &["a.rs", "b.rs"]);
    assert_eq!(
        on(&m),
        Some("b.rs".into()),
        "the file is gone, so the nearest row"
    );
}

#[test]
fn the_changes_cursor_on_a_folder_follows_it_when_its_chain_changes() {
    let mut m = model(&[]);
    m.changes_view = ChangesView::Tree;
    with_paths(&mut m, &["a/b/x.rs", "top.rs"]);
    m.enter_changes();
    m.settle();
    with_paths(&mut m, &["a/b/x.rs", "a/y.rs", "top.rs"]);
    assert_eq!(
        m.folder_under_cursor().map(|r| r.label),
        Some("b".into()),
        "the chain split and the cursor stays on the same folder, a/b"
    );
}

#[test]
fn the_tree_is_built_once_per_epoch_view_and_fold_state() {
    let mut m = model(&[]);
    m.changes_view = ChangesView::Tree;
    with_paths(&mut m, &PATHS);
    let first = m.change_list();
    assert!(std::sync::Arc::ptr_eq(&first, &m.change_list()));
    m.enter_changes();
    m.toggle_folder();
    m.settle();
    let folded = m.change_list();
    assert!(
        !std::sync::Arc::ptr_eq(&first, &folded),
        "fold state changed"
    );
    assert!(std::sync::Arc::ptr_eq(&folded, &m.change_list()));
    m.toggle_changes_view();
    m.settle();
    assert!(!std::sync::Arc::ptr_eq(&folded, &m.change_list()), "view");
    m.toggle_changes_view();
    m.settle();
    let before = m.change_list();
    with_paths(&mut m, &PATHS);
    assert!(!std::sync::Arc::ptr_eq(&before, &m.change_list()), "facts");
}

#[test]
fn changing_the_folds_or_facts_builds_the_tree_once_before_anything_reads_it() {
    let mut m = model(&[]);
    m.changes_view = ChangesView::Tree;
    with_paths(&mut m, &PATHS);
    m.enter_changes();
    let first = m.change_list();
    m.toggle_folder();
    let folded = m.change_list();
    assert!(!std::sync::Arc::ptr_eq(&first, &folded));
    assert!(std::sync::Arc::ptr_eq(&folded, &m.change_list()));
    m.fold_all(false);
    m.settle();
    let opened = m.change_list();
    assert!(std::sync::Arc::ptr_eq(&opened, &m.change_list()));
    with_paths(&mut m, &PATHS);
    m.settle();
    let reread = m.change_list();
    assert!(std::sync::Arc::ptr_eq(&reread, &m.change_list()));
}

#[test]
fn resizing_gives_the_terminal_pane_its_new_room_before_the_next_draw() {
    let mut m = model(&[]);
    let size = ratatui::layout::Rect::new(0, 0, 150, 40);
    resized(&mut m, size);
    assert_eq!(
        m.areas.terminal,
        crate::view::geometry(size, m.screen).terminal
    );
}

#[test]
fn dash_in_the_flat_list_says_there_are_no_folders() {
    let mut m = model(&[]);
    with_paths(&mut m, &PATHS);
    m.enter_changes();
    update(&mut m, key(KeyCode::Char('-')));
    assert!(
        m.status
            .as_ref()
            .is_some_and(|s| s.text.contains("no folders"))
    );
}

#[test]
fn a_folder_row_is_not_a_file_for_e_and_reads_as_a_folder_in_main() {
    let mut m = model(&[]);
    m.changes_view = ChangesView::Tree;
    with_paths(&mut m, &PATHS);
    m.enter_changes();
    assert!(m.file_under_cursor().is_none());
    assert!(
        matches!(m.hover(), Some(crate::document::Hover::Folder(k)) if k.path == std::path::Path::new("a"))
    );
    let effects = update(&mut m, key(KeyCode::Char('e')));
    assert!(
        matches!(effects.as_slice(), [Effect::Edit(Open::Checkout(dir))] if dir.ends_with("a")),
        "the runner reports a folder missing from disk"
    );
    m.enter_changes_at(2);
    assert!(m.file_under_cursor().is_some());
}
