use super::*;

#[test]
fn the_diff_cursor_starts_on_a_line_that_shows_when_the_diff_was_scrolled_before_it_got_the_keys() {
    use crossterm::event::KeyCode;
    let lines: Vec<String> = std::iter::once("@@ -1,60 +1,60 @@".to_string())
        .chain((0..60).map(|n| format!("+line {n}")))
        .collect();
    let mut m = with_a_loaded_diff(&lines);
    m.docs.scroll_by(30);
    render(&mut m, (140, 24));
    m.focus_document();
    let top = m.areas.main.as_ref().expect("a document").top(&m.docs);
    let line = &m.docs.lines()[m.diff_view.cursor];
    assert!(
        line.row >= top && line.row < top + 10,
        "the cursor is on row {} and the screen starts at {top}",
        line.row
    );
    press(&mut m, KeyCode::Char('j'));
    render(&mut m, (140, 24));
    let after = m.areas.main.as_ref().expect("a document").top(&m.docs);
    assert!(
        after.abs_diff(top) <= 1,
        "the screen stays: {top} to {after}"
    );
}

#[test]
fn the_diff_cursor_walks_lines_jumps_hunks_and_edits_at_the_line() {
    use crossterm::event::KeyCode;
    let mut m = on_a_loaded_diff();
    let text = screen(&render(&mut m, (140, 40))).join("\n");
    assert!(text.contains("▌ ctx"), "{text}");
    press(&mut m, KeyCode::Char('j'));
    press(&mut m, KeyCode::Char('j'));
    let effects = press(&mut m, KeyCode::Char('e'));
    assert!(
        matches!(effects.as_slice(), [crate::update::Effect::Edit(crate::update::Open::At { file, line, .. })]
            if file.ends_with("sidebar.rs") && line.get() == 21),
        "the added line opens at its place in the new file"
    );
    press(&mut m, KeyCode::Char('k'));
    let effects = press(&mut m, KeyCode::Char('e'));
    assert!(
        matches!(
            effects.as_slice(),
            [crate::update::Effect::Edit(crate::update::Open::At { line, .. })]
                if line.get() == 21
        ),
        "a removed line opens where it was"
    );
    press(&mut m, KeyCode::Char(']'));
    let text = screen(&render(&mut m, (140, 40))).join("\n");
    assert!(
        text.contains("▌+far"),
        "] lands on the next hunk's first line\n{text}"
    );
    press(&mut m, KeyCode::Char('['));
    press(&mut m, KeyCode::Char('['));
    let text = screen(&render(&mut m, (140, 40))).join("\n");
    assert!(text.contains("▌ ctx"), "[ goes back a hunk\n{text}");
    press(&mut m, KeyCode::Char('G'));
    let text = screen(&render(&mut m, (140, 40))).join("\n");
    assert!(text.contains("▌+far"), "{text}");
}

#[test]
fn c_drafts_a_comment_on_the_line_and_the_footer_fits_the_diff_keys_at_100_columns() {
    use crossterm::event::KeyCode;
    let mut m = on_a_loaded_diff();
    let footer = footer_of(&mut m, (100, 30));
    for hint in ["c comment", "e edit line", "[/] hunk", "Esc back"] {
        assert!(footer.contains(hint), "{hint}: {footer}");
    }
    press(&mut m, KeyCode::Char('j'));
    press(&mut m, KeyCode::Char('c'));
    assert!(matches!(m.overlay, crate::model::Overlay::Comment(_)));
    let text = screen(&render(&mut m, (140, 40))).join("\n");
    assert!(
        text.contains("Comment · crates/tui/src/view/sidebar.rs:"),
        "{text}"
    );
    for c in "Why?".chars() {
        press(&mut m, KeyCode::Char(c));
    }
    press(&mut m, KeyCode::Enter);
    assert!(matches!(m.overlay, crate::model::Overlay::None));
    assert_eq!(m.drafted(), 1);
    press(&mut m, KeyCode::Char('k'));
    let text = screen(&render(&mut m, (140, 40))).join("\n");
    assert!(text.contains("✎"), "a commented line is marked\n{text}");
    assert!(text.contains("1 comment"), "{text}");
}

fn a_commits_lines_are_not_edited_and_comments_name_the_commit(m: &mut Model) {
    use crossterm::event::KeyCode;
    let effects = press(m, KeyCode::Char('e'));
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, crate::update::Effect::Edit(_))),
        "e doesn't open the working tree's file for a commit's line"
    );
    assert!(
        m.status
            .as_ref()
            .is_some_and(|s| s.text.contains("e opens the checkout")),
        "and says why"
    );
    press(m, KeyCode::Char('c'));
    press(m, KeyCode::Char('x'));
    press(m, KeyCode::Enter);
    let draft: Vec<_> = m.agents.values().flat_map(|t| &t.draft).collect();
    assert_eq!(draft.len(), 1);
    assert!(
        draft[0].label().starts_with("src/a.rs@abc1234:"),
        "{}",
        draft[0].label()
    );
}

#[test]
fn enter_on_a_commit_in_the_branch_opens_its_files_and_escape_goes_back() {
    use crate::document::{Doc, FolderDocs, FolderFile, Hover, Key};
    use agent_core::changes::{BranchLog, Change, FileDiff, FileState, Lines, TrackedState};
    use crossterm::event::KeyCode;
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    m.show_tab(ChangesTab::Branches);
    m.enter_changes();
    let key = due_after_rest(&mut m);
    m.docs.loaded(
        &key,
        Ok(Doc::Branch(BranchLog {
            base: None,
            commits: vec![
                commit("abc1234", "Fix the rounding"),
                commit("def5678", "Add tests"),
            ],
            uncommitted: vec![agent_core::changes::Uncommitted {
                path: "src/a.rs".into(),
                state: FileState::Unstaged(Edit::Modified),
            }],
        })),
        m.clock.mono(),
    );
    render(&mut m, (140, 40));
    m.focus_document();
    let text = screen(&render(&mut m, (140, 40))).join("\n");
    assert!(
        text.contains("▌abc1234"),
        "the cursor starts on the first commit\n{text}"
    );
    press(&mut m, KeyCode::Char('j'));
    press(&mut m, KeyCode::Char('k'));
    let effects = press(&mut m, KeyCode::Enter);
    let _ = effects;
    let Some(Hover::Commit(commit)) = m.hover() else {
        panic!("a commit opens");
    };
    assert_eq!(
        commit.commit,
        agent_core::testing::commit("abc1234", "Fix the rounding")
    );
    m.settle();
    let key = m
        .docs
        .due(m.clock.mono() + crate::document::REST)
        .expect("the commit is read");
    assert!(matches!(key, Key::Commit(_)));
    let change = Change::tracked(
        "src/a.rs",
        Lines::Counted {
            added: 1,
            removed: 0,
        },
        TrackedState::Committed,
    );
    m.docs.loaded(
        &key,
        Ok(Doc::Folder(FolderDocs {
            files: vec![FolderFile {
                change,
                diff: Ok(FileDiff::Text {
                    lines: vec!["@@ -1 +1,2 @@".into(), " a".into(), "+b".into()],
                    more: 0,
                }),
            }],
            more_files: 0,
        })),
        m.clock.mono(),
    );
    m.settle();
    let text = screen(&render(&mut m, (140, 40))).join("\n");
    assert!(
        text.contains("[0] commit abc1234 Fix the rounding"),
        "{text}"
    );
    assert!(text.contains("+b"), "{text}");
    a_commits_lines_are_not_edited_and_comments_name_the_commit(&mut m);
    press(&mut m, KeyCode::Char('j'));
    press(&mut m, KeyCode::Esc);
    assert!(
        matches!(m.hover(), Some(Hover::Branch(_))),
        "Esc goes back one level"
    );
    assert!(m.main_focused(), "and [0] keeps the keys");
    press(&mut m, KeyCode::Esc);
    assert!(!m.main_focused());
}

#[test]
fn v_selects_a_range_for_one_comment_and_j_and_k_in_capitals_change_file() {
    use crossterm::event::KeyCode;
    let mut m = on_a_loaded_diff();
    press(&mut m, KeyCode::Char('V'));
    press(&mut m, KeyCode::Char('j'));
    press(&mut m, KeyCode::Char('j'));
    let text = screen(&render(&mut m, (140, 40))).join("\n");
    assert!(text.matches('▌').count() >= 3, "{text}");
    press(&mut m, KeyCode::Char('c'));
    for c in "range".chars() {
        press(&mut m, KeyCode::Char(c));
    }
    press(&mut m, KeyCode::Enter);
    let draft: Vec<_> = m.agents.values().flat_map(|t| &t.draft).collect();
    assert_eq!(draft.len(), 1);
    assert!(draft[0].label().ends_with(":20-21"), "{}", draft[0].label());
    assert_eq!(draft[0].quoted.len(), 3);

    press(&mut m, KeyCode::Char('V'));
    press(&mut m, KeyCode::Esc);
    assert!(
        m.main_focused(),
        "Esc drops a selection before it leaves [0]"
    );
    press(&mut m, KeyCode::Esc);
    assert!(!m.main_focused());

    let mut m = on_a_loaded_diff();
    let file = |m: &Model| m.changes_row().expect("[3] has the keys");
    let before = file(&m);
    press(&mut m, KeyCode::Char('J'));
    assert_ne!(file(&m), before, "J moves [3]'s cursor to the next file");
    assert!(m.main_focused());
    press(&mut m, KeyCode::Char('K'));
    assert_eq!(file(&m), before);
}

#[test]
fn y_copies_the_place_the_selected_lines_a_sha_and_a_log_entry() {
    use crate::update::Effect;
    use crossterm::event::KeyCode;
    let copied = |effects: Vec<Effect>| match effects.as_slice() {
        [Effect::Copy(text)] => text.clone(),
        other => panic!("expected one copy, got {} effects", other.len()),
    };
    let mut m = on_a_loaded_diff();
    press(&mut m, KeyCode::Char('j'));
    press(&mut m, KeyCode::Char('j'));
    assert_eq!(
        copied(press(&mut m, KeyCode::Char('y'))),
        "crates/tui/src/view/sidebar.rs:21"
    );
    press(&mut m, KeyCode::Char('V'));
    press(&mut m, KeyCode::Char('j'));
    assert_eq!(copied(press(&mut m, KeyCode::Char('y'))), "one\ntwo");
    assert!(m.diff_view.anchor.is_none());
}

#[test]
fn clicks_and_the_wheel_work_on_tree_rows() {
    let mut m = tree_fleet();
    render(&mut m, (100, 50));
    let (y, row) = m.areas.change_rows[2];
    assert_eq!(row, 2);
    click(&mut m, 5, y, left());
    assert_eq!(crate::fixtures::on_changes_row(&m), Some(2));
    assert_eq!(
        m.change_row(2).map(|r| r.label),
        Some("sidebar.rs".to_string())
    );
    assert!(matches!(m.hover(), Some(crate::document::Hover::Diff(_))));
    let (y, _) = m.areas.change_rows[0];
    click(&mut m, 5, y, left());
    assert!(matches!(m.hover(), Some(crate::document::Hover::Folder(_))));
    click(&mut m, 5, y, crossterm::event::MouseEventKind::ScrollDown);
    assert_eq!(crate::fixtures::on_changes_row(&m), Some(1));
}

#[test]
fn a_folded_folder_shows_a_closed_arrow_and_the_rows_below_move_up() {
    let mut m = tree_fleet();
    m.enter_changes();
    crate::update::update(
        &mut m,
        crate::worker::Msg::Key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        )),
    );
    let rows = screen(&render(&mut m, (100, 50)));
    let text = rows
        .iter()
        .map(|r| r.chars().take(30).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("▶ crates/tui/src"), "{text}");
    assert!(!text.contains("lib.rs"), "{text}");
    assert!(text.contains("▼ docs"), "{text}");
}
