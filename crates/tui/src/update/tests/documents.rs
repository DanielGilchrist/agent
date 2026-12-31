use super::*;

fn diff_reads(effects: Vec<Effect>) -> Vec<String> {
    effects
        .into_iter()
        .filter_map(|e| match e {
            Effect::ReadDocument {
                key: Key::Diff(key),
                checkout,
                ..
            } => Some(format!(
                "{} {}",
                key.change.path.display(),
                checkout.path().display()
            )),
            _ => None,
        })
        .collect()
}

#[test]
fn the_diff_under_the_changes_cursor_is_read_once_the_cursor_rests_and_scrolls_with_j_k_and_ctrl_d()
{
    let mut m = crate::fixtures::fleet(10);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    assert_eq!(diff_reads(tick(&mut m)), [""; 0], "[3] isn't focused");
    update(&mut m, key(KeyCode::Char('3')));
    assert_eq!(crate::fixtures::on_changes_row(&m), Some(0));
    assert_eq!(
        diff_reads(tick(&mut m)),
        [""; 0],
        "the cursor hasn't rested"
    );
    let almost = m
        .clock
        .after(crate::document::REST.saturating_sub(Duration::from_millis(1)));
    assert_eq!(diff_reads(tick_at(&mut m, almost)), [""; 0], "not quite");
    let rested = m.clock.after(Duration::from_millis(1));
    assert_eq!(
        diff_reads(tick_at(&mut m, rested)),
        ["src/triage/flow.ts /w/helpcentre0/obs-layout-4"]
    );
    assert_eq!(diff_reads(tick(&mut m)), [""; 0], "asked once");

    paged(&mut m, 10);
    update(&mut m, key(KeyCode::Char('J')));
    assert_eq!(m.docs.scroll, 2);
    update(&mut m, key(KeyCode::Char('K')));
    update(&mut m, key(KeyCode::Char('K')));
    assert_eq!(m.docs.scroll, 0);
    update(&mut m, key_with(KeyCode::Char('d'), KeyModifiers::CONTROL));
    assert_eq!(m.docs.scroll, 5, "half a page of [0], not of the list");
    assert_eq!(crate::fixtures::on_changes_row(&m), Some(0));
    update(&mut m, key_with(KeyCode::Char('u'), KeyModifiers::CONTROL));
    assert_eq!(m.docs.scroll, 0);

    update(&mut m, key(KeyCode::Char('j')));
    m.settle();
    assert_eq!(m.docs.scroll, 0, "another file starts at the top");
}

#[test]
fn j_and_k_keep_moving_the_list_and_scroll_nothing_from_the_list() {
    let mut m = crate::fixtures::fleet(10);
    paged(&mut m, 10);
    let start = selected(&m);
    update(&mut m, key(KeyCode::Char('j')));
    assert_ne!(selected(&m), start, "j moves down the list");
    update(&mut m, key(KeyCode::Char('k')));
    assert_eq!(selected(&m), start, "k moves back up");
    update(&mut m, key(KeyCode::Char('J')));
    assert_eq!(m.docs.scroll, 0, "the terminal doesn't scroll from NAV");
}

#[test]
fn a_session_whose_worktree_is_gone_asks_for_no_document() {
    let mut m = on_changes("obs-layout-4");
    let observation = agent_core::discover::Observation {
        sessions: agent_core::testing::standing(vec![crate::fixtures::live(
            "obs-layout-4",
            "/w/helpcentre0/obs-layout-4",
        )]),
        repos: Vec::new(),
        ..Observation::default()
    };
    let layout = agent_core::paths::Layout::new("/w".into()).expect("absolute");
    let (snapshot, _) =
        agent_core::discover::assemble(&observation, &layout, &[], agent_core::testing::NAME_LIMIT);
    update(&mut m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
    let entry = m.selected_entry().expect("still listed");
    assert!(matches!(
        entry.kind(),
        agent_core::model::EntryKind::Orphan { .. }
    ));
    assert!(m.facts(entry.name()).is_some(), "facts read before it went");
    let rested = m.clock.after(crate::document::REST);
    assert_eq!(diff_reads(tick_at(&mut m, rested)), [""; 0]);
}

fn on_changes(name_of: &str) -> Model {
    let mut m = crate::fixtures::fleet(10);
    m.set_cursor(Cursor::Entry(name(name_of)));
    update(&mut m, key(KeyCode::Char('3')));
    paged(&mut m, 10);
    m
}

#[test]
fn enter_in_changes_focuses_the_document_and_escape_goes_back_one_level_at_a_time() {
    let mut m = on_changes("obs-layout-4");
    assert!(!m.main_focused());
    let effects = update(&mut m, key(KeyCode::Enter));
    assert_eq!(edits(&effects), 0, "enter no longer opens the editor");
    assert!(m.main_focused());

    update(&mut m, key(KeyCode::Char('j')));
    update(&mut m, key(KeyCode::Char('j')));
    assert_eq!(
        m.docs.scroll, 2,
        "j scrolls the document, not the file list"
    );
    assert!(matches!(m.panel.list(), Listed::Changes));
    update(&mut m, key(KeyCode::Char('G')));
    assert_eq!(m.docs.scroll, usize::MAX);
    update(&mut m, key(KeyCode::Char('g')));
    assert_eq!(m.docs.scroll, 0);
    update(&mut m, key(KeyCode::PageDown));
    assert_eq!(m.docs.scroll, 10, "a page of [0]");

    update(&mut m, key(KeyCode::Esc));
    assert!(!m.main_focused());
    assert_eq!(crate::fixtures::on_changes_row(&m), Some(0), "back to [3]");
    update(&mut m, key(KeyCode::Char('j')));
    assert_eq!(
        crate::fixtures::on_changes_row(&m),
        Some(1),
        "j moves the files again"
    );
    update(&mut m, key(KeyCode::Esc));
    assert_eq!(m.panel, Panel::Agents, "then to [1]");
}

#[test]
fn zero_focuses_the_document_from_changes_and_one_gives_the_terminal_back() {
    let mut m = on_changes("obs-layout-4");
    update(&mut m, key(KeyCode::Char('0')));
    assert!(m.main_focused());
    update(&mut m, key(KeyCode::Char('0')));
    assert!(m.main_focused(), "nothing more to focus");
    update(&mut m, key(KeyCode::Char('1')));
    assert!(!m.main_focused());
    assert_eq!(m.panel, Panel::Agents);
    assert!(m.terminal_visible());

    let mut m = on_changes("obs-layout-4");
    update(&mut m, key(KeyCode::Enter));
    update(&mut m, key(KeyCode::Char('3')));
    assert!(!m.main_focused(), "choosing a panel leaves the document");
    assert!(matches!(m.panel, Panel::Changes));
}

#[test]
fn e_still_opens_the_file_from_changes_and_from_its_document() {
    let mut m = on_changes("obs-layout-4");
    assert_eq!(edits(&update(&mut m, key(KeyCode::Char('e')))), 1);
    update(&mut m, key(KeyCode::Enter));
    assert_eq!(edits(&update(&mut m, key(KeyCode::Char('e')))), 1);
}

#[test]
fn i_types_to_the_selected_agent_from_anywhere_and_keeps_the_place_it_left() {
    let mut m = on_changes("obs-layout-4");
    update(&mut m, key(KeyCode::Enter));
    let effects = update(&mut m, key(KeyCode::Char('i')));
    assert_eq!(checked_sessions(&m, &effects), ["obs-layout-4"]);
    let effects = crate::fixtures::sighted(&mut m, &[]);
    assert_eq!(
        crate::fixtures::attach_landings(&m, &effects),
        [Landing::Enter {
            from: crate::model::Seat::Document
        }],
        "i goes to AGENT on the selected agent"
    );
    assert!(
        m.main_focused(),
        "and the diff is where escape from AGENT returns to"
    );

    let mut m = crate::fixtures::fleet(10);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    let effects = update(&mut m, key(KeyCode::Char('0')));
    assert_eq!(checked_sessions(&m, &effects), ["obs-layout-4"]);
    let effects = crate::fixtures::sighted(&mut m, &[]);
    assert!(
        effects.iter().any(|e| matches!(e, Effect::Attach { .. })),
        "0 in [1] is AGENT"
    );
}

#[test]
fn an_agents_terminal_counts_as_in_the_pane_only_while_it_shows() {
    let mut m = crate::fixtures::fleet(10);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    m.pane = Pane::Connecting {
        name: name("obs-layout-4"),
        ticket: m.ticket(),
        landing: Landing::Preview,
    };
    assert_eq!(m.visible_session(), Some(&name("obs-layout-4")));
    update(&mut m, key(KeyCode::Char('3')));
    assert_eq!(m.visible_session(), None, "its diff is on screen instead");
}

#[test]
fn the_branches_tab_reads_the_branch_and_drills_into_files() {
    let mut m = crate::fixtures::fleet(10);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    update(&mut m, key(KeyCode::Char('3')));
    assert!(matches!(m.hover(), Some(crate::document::Hover::Diff(_))));
    update(&mut m, key(KeyCode::Char(']')));
    assert_eq!(m.place().tab(), ChangesTab::Branches);
    assert!(matches!(m.hover(), Some(crate::document::Hover::Branch(_))));
    assert_eq!(
        tick(&mut m)
            .iter()
            .filter(|e| matches!(e, Effect::ReadDocument { .. }))
            .count(),
        0
    );
    let rested = m.clock.after(crate::document::REST);
    let asked: Vec<_> = tick_at(&mut m, rested)
        .into_iter()
        .filter(|e| {
            matches!(
                e,
                Effect::ReadDocument {
                    key: Key::Branch(_),
                    ..
                }
            )
        })
        .collect();
    assert_eq!(asked.len(), 1, "the branch log is read like a diff");

    update(&mut m, key(KeyCode::Enter));
    assert!(
        m.place().drill().is_some(),
        "Enter drills into branch files"
    );
    assert!(matches!(m.hover(), Some(crate::document::Hover::Diff(_))));
    update(&mut m, key(KeyCode::Char('G')));
    assert_eq!(
        crate::fixtures::on_changes_row(&m),
        Some(m.change_rows() - 1)
    );
}
