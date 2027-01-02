use super::*;

#[test]
fn focusing_the_activity_puts_a_cursor_on_its_rows_and_reads_the_subagent_it_is_on() {
    let mut m = delegating();
    assert_eq!(m.subagent_rows().len(), 3);
    assert!(
        reads(tick(&mut m)).is_empty(),
        "nothing is read while [2] is unfocused"
    );

    update(&mut m, key(KeyCode::Char('2')));
    assert_eq!(m.row_at(), 0, "the activity row first");
    assert!(
        reads(tick(&mut m)).is_empty(),
        "the activity needs no transcript"
    );
    update(&mut m, key(KeyCode::Char('j')));
    assert_eq!(
        reads(tick(&mut m)),
        ["AgentId(\"s2\") /w/helpcentre0/obs-layout-4"],
        "the oldest first, as the tree lists them"
    );
    assert!(reads(tick(&mut m)).is_empty(), "once");

    update(&mut m, key(KeyCode::Char('j')));
    assert_eq!(m.row_at(), 2);
    assert_eq!(
        reads(tick(&mut m)).len(),
        1,
        "the newly selected one is read at once"
    );
    update(&mut m, key(KeyCode::Char('G')));
    assert_eq!(m.row_at(), 3);
    update(&mut m, key(KeyCode::Char('j')));
    assert_eq!(m.row_at(), 3, "stops at the end");
    update(&mut m, key(KeyCode::Char('g')));
    assert_eq!(m.row_at(), 0);
    update(&mut m, key(KeyCode::Char('k')));
    assert_eq!(m.row_at(), 0);
    assert_eq!(
        m.panel,
        Panel::activity(),
        "j moves the cursor, not a scroll"
    );
}

#[test]
fn g_and_k_walk_the_commands_below_the_subagents_and_enter_opens_one_and_esc_returns_to_its_row() {
    let mut m = delegating();
    crate::fixtures::run_commands(
        &mut m,
        "obs-layout-4",
        &[
            crate::fixtures::listed("c1", "cargo test"),
            crate::fixtures::listed("c2", "bin/rails s"),
        ],
        Duration::from_mins(4),
    );
    update(&mut m, key(KeyCode::Char('2')));
    update(&mut m, key(KeyCode::Char('G')));
    assert_eq!(m.row_at(), 5, "the activity, three subagents, two commands");
    assert!(
        reads(tick(&mut m)).is_empty(),
        "a command has no transcript to read"
    );
    update(&mut m, key(KeyCode::Char('k')));
    assert!(matches!(
        m.hover(),
        Some(crate::document::Hover::Command(_, ref id)) if id.as_str() == "c1"
    ));
    update(&mut m, key(KeyCode::Enter));
    assert!(m.main_focused());
    assert!(matches!(
        m.hover(),
        Some(crate::document::Hover::Command(..))
    ));
    update(&mut m, key(KeyCode::Esc));
    assert!(!m.main_focused());
    assert_eq!(m.row_at(), 4, "back on the command it opened");
}

#[test]
fn the_cursor_row_lives_in_the_panel_and_goes_when_the_panel_is_left_and_refocused() {
    let mut m = delegating();
    update(&mut m, key(KeyCode::Char('2')));
    assert_eq!(m.panel, Panel::activity());
    update(&mut m, key(KeyCode::Char('j')));
    let Panel::Agent {
        row: ActivityRow::Subagent { by, id },
        ..
    } = m.panel.clone()
    else {
        panic!("the cursor is on a subagent: {:?}", m.panel);
    };
    assert_eq!(by, name("obs-layout-4"));
    assert!(
        m.watched(&(by.clone(), id.clone()))
            .and_then(|w| w.held.as_ref())
            .is_some_and(|s| !s.is_finished()),
        "remembered as listed"
    );

    update(&mut m, key(KeyCode::Enter));
    assert!(m.main_focused());
    assert_eq!(
        m.panel.activity_row().and_then(|row| match row {
            ActivityRow::Subagent { id, .. } => Some(id.clone()),
            ActivityRow::Main | ActivityRow::Command { .. } => None,
        }),
        Some(id),
        "the cursor stays on its row while [0] has the keys"
    );

    update(&mut m, key(KeyCode::Esc));
    update(&mut m, key(KeyCode::Esc));
    assert_eq!(m.panel, Panel::Agents);
    assert_eq!(m.panel.activity_row(), None);
    update(&mut m, key(KeyCode::Char('2')));
    assert_eq!(
        m.panel,
        Panel::activity(),
        "refocusing starts on the activity"
    );
}

#[test]
fn a_held_row_is_marked_finished_once_its_agent_stops_listing_it() {
    let mut m = delegating();
    update(&mut m, key(KeyCode::Char('2')));
    update(&mut m, key(KeyCode::Char('j')));
    let (agent, id) = m.subagent_selected().expect("a subagent is selected");
    let mut cleared = m.activities.clone().expect("reported");
    cleared
        .get_mut(&agent)
        .expect("has activity")
        .subagents
        .remove(&id);
    update(&mut m, Msg::Activities(cleared));
    let Some(ActivityRow::Subagent { by, id }) = m.panel.activity_row() else {
        panic!("the cursor stays on the row");
    };
    assert!(
        m.watched(&(by.clone(), id.clone()))
            .and_then(|w| w.held.as_ref())
            .is_some_and(agent_core::activity::Subagent::is_finished),
        "nothing will say it finished afterwards"
    );

    m.set_cursor(Cursor::Entry(name("auth-refresh-2")));
    assert_eq!(
        m.panel.activity_row(),
        None,
        "another selection drops the row"
    );
    assert_eq!(m.subagent_rows().len(), 0);
}

#[test]
fn a_result_for_an_agent_that_was_never_asked_about_is_dropped() {
    let mut m = crate::fixtures::fleet(10);
    let facts = m.facts(&name("obs-layout-4")).expect("read").clone();
    let stranger = name("removed-agent");
    update(
        &mut m,
        Msg::Inspected {
            name: stranger.clone(),
            stacking: Stacking::default(),
            read: Ok(Inspected::of(facts)),
            created: Ok(Vec::new()),
        },
    );
    assert!(m.tracked(&stranger).is_none());
}

#[test]
fn a_subagent_under_the_cursor_stays_listed_after_a_prompt_clears_it_until_the_cursor_leaves() {
    let mut m = delegating();
    update(&mut m, key(KeyCode::Char('2')));
    update(&mut m, key(KeyCode::Char('j')));
    let (agent, id) = m.subagent_selected().expect("a subagent is selected");
    assert_eq!(reads(tick(&mut m)).len(), 1);

    let mut cleared = m.activities.clone().expect("reported");
    cleared
        .get_mut(&agent)
        .expect("has activity")
        .subagents
        .remove(&id);
    update(&mut m, Msg::Activities(cleared));
    assert_eq!(m.subagent_rows().len(), 3, "the hovered row stays");
    assert_eq!(m.subagent_selected(), Some((agent.clone(), id.clone())));
    assert!(m.watched(&(agent.clone(), id.clone())).is_some());
    assert!(matches!(
        m.hover(),
        Some(crate::document::Hover::Subagent(_, ref held)) if *held == id
    ));

    update(&mut m, key(KeyCode::Char('j')));
    assert_eq!(m.subagent_rows().len(), 2, "gone once the cursor moved on");
    assert!(
        matches!(m.panel.activity_row(), Some(ActivityRow::Subagent { id: held, .. }) if *held != id)
    );
    assert!(m.watched(&(agent, id)).is_none());
}

#[test]
fn a_subagent_is_read_again_soon_after_its_agent_reports_but_not_every_tick() {
    let mut m = delegating();
    update(&mut m, key(KeyCode::Char('2')));
    update(&mut m, key(KeyCode::Char('j')));
    assert_eq!(reads(tick(&mut m)).len(), 1);
    let (name, id) = m.subagent_selected().expect("a subagent is selected");

    let mut more = m.activities.clone().expect("reported");
    more.get_mut(&name).expect("has activity").events += 1;
    update(&mut m, Msg::Activities(more));
    assert!(
        reads(tick(&mut m)).is_empty(),
        "within the refresh interval"
    );
    for read in m
        .agents
        .values_mut()
        .flat_map(|t| t.subagents.values_mut())
        .filter_map(|w| w.watch.read.as_mut())
    {
        read.at -= LOG_REFRESH;
    }
    assert_eq!(reads(tick(&mut m)).len(), 1, "after it");

    let detail = agent_core::transcript::Log {
        prompt: Some("do it".into()),
        ..crate::log::fixtures::detail(Vec::new())
    };
    update(
        &mut m,
        Msg::Subagent {
            name: name.clone(),
            id: id.clone(),
            detail: Ok(Some(detail.clone())),
        },
    );
    assert_eq!(
        m.watched(&(name.clone(), id.clone()))
            .and_then(|w| w.watch.log.as_ref()),
        Some(&Ok(Some(detail.clone())))
    );

    let mut gone = m.activities.clone().expect("reported");
    gone.get_mut(&name).expect("has activity").subagents.clear();
    update(&mut m, Msg::Activities(gone));
    update(&mut m, key(KeyCode::Char('g')));
    assert_eq!(m.watching(), 0);
    update(
        &mut m,
        Msg::Subagent {
            name,
            id,
            detail: Ok(Some(detail)),
        },
    );
    assert!(
        m.watching() == 0,
        "a late answer for an unwatched subagent is dropped"
    );
}

#[test]
fn with_only_an_activity_there_is_one_row_and_zero_or_enter_open_its_document() {
    let mut m = crate::fixtures::fleet(10);
    m.set_cursor(Cursor::Entry(name("rate-limit-1")));
    update(&mut m, key(KeyCode::Char('2')));
    update(&mut m, key(KeyCode::Char('j')));
    assert_eq!(m.row_at(), 0, "nowhere to go");
    assert!(matches!(
        m.hover(),
        Some(crate::document::Hover::Activity(_))
    ));
    assert_eq!(reads(tick(&mut m)), [""; 0]);
    update(&mut m, key(KeyCode::Enter));
    assert!(m.main_focused());
}

#[test]
fn j_and_k_in_the_activity_pick_what_zero_opens() {
    let mut m = delegating();
    update(&mut m, key(KeyCode::Char('2')));
    assert!(matches!(
        m.hover(),
        Some(crate::document::Hover::Activity(_))
    ));
    update(&mut m, key(KeyCode::Char('j')));
    assert!(matches!(
        m.hover(),
        Some(crate::document::Hover::Subagent(..))
    ));
    update(&mut m, key(KeyCode::Char('J')));
    assert_eq!(m.docs.scroll, 2, "J scrolls [0] from [2] too");
    update(&mut m, key(KeyCode::Char('0')));
    assert!(m.main_focused());
    update(&mut m, key(KeyCode::Esc));
    assert!(matches!(m.panel, Panel::Agent { .. }), "back to [2]");
}

#[test]
fn an_agent_with_no_report_has_no_activity_to_focus() {
    let mut m = crate::fixtures::fleet(10);
    m.set_cursor(Cursor::Entry(name("payroll-fix-11")));
    let live_without_report = m
        .selected_entry()
        .is_some_and(|e| m.activity(e.name()).is_none());
    if live_without_report {
        update(&mut m, key(KeyCode::Char('2')));
        assert_eq!(m.panel, Panel::Agents);
        assert!(
            m.status
                .as_ref()
                .is_some_and(|s| s.text.contains("no activity recorded"))
        );
    }
}
