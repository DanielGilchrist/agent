use super::*;

#[test]
fn number_keys_focus_panels_and_esc_returns_to_the_list() {
    let mut m = model(&[]);
    with_changes(&mut m, 3);
    with_activity(&mut m);
    update(&mut m, key(KeyCode::Char('2')));
    assert_eq!(m.panel, Panel::activity());
    update(&mut m, key(KeyCode::Char('3')));
    assert_eq!(crate::fixtures::on_changes_row(&m), Some(0));
    assert!(update(&mut m, key(KeyCode::Esc)).is_empty());
    assert_eq!(
        m.panel,
        Panel::Agents,
        "Esc leaves [3] before it leaves NAV"
    );
    update(&mut m, key(KeyCode::Char('2')));
    update(&mut m, key(KeyCode::Char('1')));
    assert_eq!(m.panel, Panel::Agents);
    with_changes(&mut m, 0);
    update(&mut m, key(KeyCode::Char('3')));
    assert_eq!(
        crate::fixtures::on_changes_row(&m),
        Some(0),
        "[3] takes focus even with nothing to list"
    );
    update(&mut m, key(KeyCode::Char('j')));
    update(&mut m, key(KeyCode::Char('k')));
    assert_eq!(crate::fixtures::on_changes_row(&m), Some(0));
}

#[test]
fn j_and_k_move_within_the_focused_panel() {
    let mut m = model(&[]);
    with_changes(&mut m, 3);
    with_activity(&mut m);
    update(&mut m, key(KeyCode::Char('3')));
    for _ in 0..5 {
        update(&mut m, key(KeyCode::Char('j')));
    }
    assert_eq!(
        crate::fixtures::on_changes_row(&m),
        Some(2),
        "the cursor stops at the last file"
    );
    assert_eq!(selected(&m).as_deref(), Some("fix"), "the selection stays");
    update(&mut m, key(KeyCode::Char('g')));
    assert_eq!(crate::fixtures::on_changes_row(&m), Some(0));
    update(&mut m, key(KeyCode::Char('G')));
    update(&mut m, key(KeyCode::Char('k')));
    assert_eq!(crate::fixtures::on_changes_row(&m), Some(1));
    let effects = update(&mut m, key(KeyCode::Char('e')));
    assert!(
        matches!(effects.as_slice(), [Effect::Edit(Open::File { root, file })] if root.ends_with("w/api/fix") && file == std::path::Path::new("src/f1.rs")),
        "e opens the file under the cursor"
    );
    update(&mut m, key(KeyCode::Char('2')));
    update(&mut m, key(KeyCode::Char('j')));
    update(&mut m, key(KeyCode::Char('j')));
    assert_eq!(m.panel, Panel::activity());
    assert_eq!(m.row_at(), 0, "[2] has only its activity row");
    update(&mut m, key(KeyCode::Char('1')));
    update(&mut m, key(KeyCode::Char('j')));
    assert_eq!(
        selected(&m).as_deref(),
        Some("idle"),
        "[1] moves the selection"
    );
}

#[test]
fn panels_fall_back_to_the_list() {
    let mut m = model(&[]);
    with_changes(&mut m, 3);
    with_activity(&mut m);
    update(&mut m, key(KeyCode::Char('3')));
    update(&mut m, key(KeyCode::Char('}')));
    assert_eq!(m.panel, Panel::Agents, "a new selection starts in [1]");
    update(&mut m, key(KeyCode::Char('{')));
    update(&mut m, key(KeyCode::Char('2')));
    m.revalidate();
    assert_eq!(m.panel, Panel::activity(), "the same agent keeps [2]");
    update(&mut m, key(KeyCode::Esc));
    update(&mut m, key(KeyCode::Char('[')));
    update(&mut m, key(KeyCode::Char('g')));
    assert!(matches!(m.cursor(), Some(Cursor::Repo(_))));
    update(&mut m, key(KeyCode::Char('2')));
    assert_eq!(m.panel, Panel::Agents, "a repo row has no [2]");
}

#[test]
fn tab_cycles_the_panels_and_wraps() {
    let mut m = model(&[]);
    with_changes(&mut m, 3);
    with_activity(&mut m);
    update(&mut m, key(KeyCode::Tab));
    assert_eq!(m.panel, Panel::activity());
    update(&mut m, key(KeyCode::Tab));
    assert_eq!(crate::fixtures::on_changes_row(&m), Some(0));
    update(&mut m, key(KeyCode::Tab));
    assert_eq!(m.panel, Panel::Agents);
    update(&mut m, key(KeyCode::BackTab));
    assert_eq!(crate::fixtures::on_changes_row(&m), Some(0));
    update(&mut m, key(KeyCode::BackTab));
    assert_eq!(m.panel, Panel::activity());
}

#[test]
fn h_and_l_move_between_the_left_panels_like_shift_tab_and_tab() {
    let mut m = model(&[]);
    with_changes(&mut m, 3);
    with_activity(&mut m);
    update(&mut m, key(KeyCode::Char('l')));
    assert_eq!(m.panel, Panel::activity());
    update(&mut m, key(KeyCode::Char('l')));
    assert_eq!(crate::fixtures::on_changes_row(&m), Some(0));
    update(&mut m, key(KeyCode::Char('l')));
    assert_eq!(m.panel, Panel::Agents);
    update(&mut m, key(KeyCode::Char('h')));
    assert_eq!(crate::fixtures::on_changes_row(&m), Some(0));
    update(&mut m, key(KeyCode::Char('h')));
    assert_eq!(m.panel, Panel::activity());
    m.panel = Panel::Main(
        crate::model::Origin::Activity {
            offset: 0,
            row: crate::model::ActivityRow::Main,
        },
        None,
    );
    update(&mut m, key(KeyCode::Char('l')));
    assert_eq!(crate::fixtures::on_changes_row(&m), Some(0));
}

#[test]
fn l_no_longer_attaches_and_t_says_send_moved() {
    let mut m = model(&[]);
    let effects = update(&mut m, key(KeyCode::Char('l')));
    assert!(effects.is_empty());
    update(&mut m, key(KeyCode::Char('t')));
    assert_eq!(
        m.status.as_ref().map(|s| s.text.as_str()),
        Some("send is s now")
    );
}

#[test]
fn tab_skips_panels_that_have_nothing_to_focus() {
    let mut m = model(&[]);
    with_changes(&mut m, 3);
    update(&mut m, key(KeyCode::Tab));
    assert_eq!(
        crate::fixtures::on_changes_row(&m),
        Some(0),
        "no activity recorded"
    );
    update(&mut m, key(KeyCode::Tab));
    assert_eq!(m.panel, Panel::Agents);
    with_changes(&mut m, 0);
    with_activity(&mut m);
    update(&mut m, key(KeyCode::BackTab));
    assert_eq!(m.panel, Panel::activity(), "no files");
    m.work_room = WorkRoom::TooShort;
    with_changes(&mut m, 3);
    update(&mut m, key(KeyCode::Tab));
    assert_eq!(m.panel, Panel::Agents, "no room for [3]");
}

#[test]
fn tab_from_a_document_goes_to_the_panel_after_its_origin() {
    let mut m = model(&[]);
    with_changes(&mut m, 3);
    with_activity(&mut m);
    m.panel = Panel::Main(
        crate::model::Origin::Activity {
            offset: 0,
            row: crate::model::ActivityRow::Main,
        },
        None,
    );
    update(&mut m, key(KeyCode::Tab));
    assert_eq!(crate::fixtures::on_changes_row(&m), Some(0));
    m.panel = Panel::Main(crate::model::Origin::Changes, None);
    update(&mut m, key(KeyCode::Tab));
    assert_eq!(m.panel, Panel::Agents);
}

#[test]
fn a_tab_switch_reschedules_the_preview_so_the_pane_never_sticks() {
    let mut m = model(&["fix"]);
    m.pane = Pane::Empty;
    m.preview_at = None;
    update(&mut m, key(KeyCode::Char(']')));
    assert!(
        m.preview_at.is_some(),
        "the selection may have changed under the tab"
    );
}

#[test]
fn brackets_cycle_the_tabs_of_the_list_only() {
    let mut m = model(&["fix"]);
    with_changes(&mut m, 3);
    with_activity(&mut m);
    update(&mut m, key(KeyCode::Char('[')));
    assert_eq!(m.view, View::Overview);
    update(&mut m, key(KeyCode::Char(']')));
    assert_eq!(m.view, View::Focus);
    update(&mut m, key(KeyCode::Char('2')));
    update(&mut m, key(KeyCode::Char(']')));
    assert_eq!(m.view, View::Focus, "[2] switches its own tabs, not [1]'s");
    assert_eq!(m.activity_tab, crate::model::ActivityTab::Commands);
    assert_eq!(m.panel, Panel::activity());
}

#[test]
fn e_with_no_file_under_the_cursor_falls_through() {
    let mut m = model(&[]);
    with_changes(&mut m, 3);
    update(&mut m, key(KeyCode::Char('3')));
    update(&mut m, key(KeyCode::Char('G')));
    with_changes(&mut m, 1);
    let effects = update(&mut m, key(KeyCode::Char('e')));
    assert!(
        matches!(effects.as_slice(), [Effect::Edit(Open::File { file, .. })] if file == std::path::Path::new("src/f0.rs")),
        "the cursor is clamped to the files left"
    );
    with_changes(&mut m, 0);
    let effects = update(&mut m, key(KeyCode::Enter));
    assert!(
        !effects.iter().any(|e| matches!(e, Effect::Edit(_))),
        "with nothing under the cursor, ⏎ enters as in [1]"
    );
}
