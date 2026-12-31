use super::*;

#[test]
fn blocked_agents_come_before_finished_ones() {
    use agent_core::activity::State;
    let mut m = two_live();
    m.activities
        .get_or_insert_default()
        .insert(name("web"), reported(State::Done { summary: None }, 600));
    m.activities
        .get_or_insert_default()
        .insert(name("fix"), asking("rm?", 5));
    assert_eq!(
        m.needs_you(),
        [name("fix"), name("web")],
        "asking beats an older done"
    );
    assert_eq!(m.attention().title(), "◆1 ✓1 · agent");
}

#[test]
fn an_agent_that_needs_you_stays_under_its_repo_in_the_agents_tab() {
    let mut m = two_live();
    update(&mut m, key(KeyCode::Char('[')));
    assert_eq!(m.view, View::Overview);
    let before = m.rows();
    update(
        &mut m,
        Msg::Activities(HashMap::from([(name("fix"), asking("rm?", 5))])),
    );
    assert_eq!(m.rows(), before, "no row moves when an agent needs you");
    assert!(
        m.rows().contains(&Row::Entry {
            name: name("fix"),
            place: crate::model::Placement::Nested,
        }),
        "{:?}",
        m.rows()
    );
}

#[test]
fn the_selection_stays_on_an_agent_as_it_comes_to_need_you_and_stops() {
    use agent_core::activity::State;
    let mut m = two_live();
    update(&mut m, key(KeyCode::Char('[')));
    m.set_cursor(Cursor::Entry(name("fix")));
    update(
        &mut m,
        Msg::Activities(HashMap::from([(name("fix"), asking("rm?", 5))])),
    );
    assert_eq!(m.cursor(), Some(&Cursor::Entry(name("fix"))));
    assert_eq!(m.view, View::Overview);
    update(
        &mut m,
        Msg::Activities(HashMap::from([(name("fix"), reported(State::Idle, 0))])),
    );
    assert_eq!(m.cursor(), Some(&Cursor::Entry(name("fix"))));
    assert_eq!(m.view, View::Overview);
}

#[test]
fn tab_cycles_needs_you_agents_repo_pinned_and_back() {
    use crate::model::Tab;
    let mut m = model(&["fix"]);
    m.view = View::Overview;
    update(&mut m, key(KeyCode::Char(']')));
    assert_eq!(m.view.tab(), Tab::Focus);
    update(&mut m, key(KeyCode::Char(']')));
    assert_eq!(m.view.tab(), Tab::Pinned);
    assert_eq!(
        m.cursor(),
        Some(&Cursor::Entry(name("fix"))),
        "the selected agent is pinned, so it stays selected"
    );
    update(&mut m, key(KeyCode::Char(']')));
    assert_eq!(m.view.tab(), Tab::NeedsYou);
    update(&mut m, key(KeyCode::Char(']')));
    assert_eq!(m.view.tab(), Tab::Overview);
    update(&mut m, key(KeyCode::Char('[')));
    assert_eq!(m.view.tab(), Tab::NeedsYou);
    update(&mut m, key(KeyCode::Char('[')));
    assert_eq!(m.view.tab(), Tab::Pinned);
    update(&mut m, key(KeyCode::Char('[')));
    assert_eq!(m.view.tab(), Tab::Focus);
    update(&mut m, key(KeyCode::Char('[')));
    assert_eq!(m.view.tab(), Tab::Overview);
}

#[test]
fn a_new_model_starts_on_the_agents_tab() {
    let m = crate::fixtures::model("/");
    assert_eq!(m.view, View::Overview);
}

#[test]
fn the_pinned_tab_lists_only_pins_whoever_needs_you() {
    let mut m = model(&["api"]);
    update(&mut m, key(KeyCode::Char(']')));
    let pin = Row::Entry {
        name: name("api"),
        place: crate::model::Placement::Pinned,
    };
    assert_eq!(m.rows(), vec![pin.clone()]);
    assert_eq!(
        m.cursor(),
        Some(&Cursor::Entry(name("api"))),
        "fix isn't listed here, so the first pin is selected"
    );
    update(
        &mut m,
        Msg::Activities(HashMap::from([(name("fix"), asking("rm?", 5))])),
    );
    assert_eq!(m.rows(), vec![pin]);
    assert_eq!(m.extent().rows, 1, "only the pins");
}

#[test]
fn a_waiting_pin_stays_in_its_place_on_the_pinned_tab() {
    let mut m = model(&["fix"]);
    update(&mut m, key(KeyCode::Char(']')));
    update(
        &mut m,
        Msg::Activities(HashMap::from([(name("fix"), asking("rm?", 5))])),
    );
    assert_eq!(
        m.rows(),
        vec![Row::Entry {
            name: name("fix"),
            place: crate::model::Placement::Pinned,
        }]
    );
    assert_eq!(m.cursor(), Some(&Cursor::Entry(name("fix"))));
}

#[test]
fn an_empty_pinned_tab_highlights_nothing_and_a_repo_pick_leaves_it() {
    let mut m = model(&[]);
    update(&mut m, key(KeyCode::Char(']')));
    assert_eq!(m.rows(), Vec::new());
    assert_eq!(m.cursor(), None, "no row to highlight");
    update(&mut m, key(KeyCode::Char('p')));
    assert!(matches!(m.overlay, Overlay::Picker(_)));
    for c in "api".chars() {
        update(&mut m, key(KeyCode::Char(c)));
    }
    update(&mut m, key(KeyCode::Enter));
    assert_eq!(m.view, View::Focus, "picking a repo leaves the pinned tab");
    assert_eq!(m.cursor(), Some(&Cursor::Entry(name("api"))));
}

#[test]
fn the_pinned_tab_highlights_nothing_when_nothing_is_pinned_whoever_needs_you() {
    let mut m = model(&[]);
    update(
        &mut m,
        Msg::Activities(HashMap::from([(name("fix"), asking("rm?", 5))])),
    );
    m.set_cursor(Cursor::Entry(name("api")));
    update(&mut m, key(KeyCode::Char(']')));
    assert_eq!(m.view, View::Pinned);
    assert_eq!(m.cursor(), None);
}

/// `fix` selected in the repo tab, shown in [0] with files in [3].
fn showing_fix(pins: &[&str]) -> Model {
    let mut m = model(pins);
    m.changes_view = ChangesView::Flat;
    with_scopes(&mut m);
    m.set_cursor(Cursor::Entry(name("fix")));
    crate::fixtures::connect(&mut m, "fix", Mode::Nav);
    m
}

fn after_the_preview(m: &mut Model) {
    let due = m.clock.after(crate::model::PREVIEW_DEBOUNCE);
    tick_at(m, due);
}

#[test]
fn an_empty_needs_you_tab_keeps_showing_the_agent_selected_before() {
    let mut m = showing_fix(&[]);
    let before = following(&m);
    assert_eq!(before.0.as_deref(), Some("fix"));
    assert_eq!(before.1.as_deref(), Some("fix"));
    assert!(!before.2.is_empty(), "[3] lists fix's files");
    update(&mut m, key(KeyCode::Char('[')));
    update(&mut m, key(KeyCode::Char('[')));
    after_the_preview(&mut m);
    assert_eq!(m.view.tab(), crate::model::Tab::NeedsYou);
    assert_eq!(m.rows(), Vec::new());
    assert_eq!(m.cursor(), None, "no row to highlight");
    assert_eq!(following(&m), before);
    update(&mut m, key(KeyCode::Char(']')));
    assert_eq!(m.cursor(), Some(&Cursor::Entry(name("fix"))));
}

#[test]
fn an_empty_pinned_tab_keeps_showing_the_agent_selected_before() {
    let mut m = showing_fix(&[]);
    let before = following(&m);
    update(&mut m, key(KeyCode::Char(']')));
    after_the_preview(&mut m);
    assert_eq!(m.view, View::Pinned);
    assert_eq!(m.cursor(), None, "no row to highlight");
    assert_eq!(following(&m), before);
    let snapshot = m.snapshot().expect("loaded").clone();
    update(&mut m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
    assert_eq!(following(&m), before, "survives a refresh");
}

#[test]
fn unpinning_the_last_pin_keeps_showing_it() {
    let mut m = showing_fix(&["fix"]);
    update(&mut m, key(KeyCode::Char(']')));
    assert_eq!(m.cursor(), Some(&Cursor::Entry(name("fix"))));
    let before = following(&m);
    update(
        &mut m,
        Msg::Snapshot(Ok((
            model(&[]).snapshot().expect("loaded").clone(),
            Vec::new(),
        ))),
    );
    after_the_preview(&mut m);
    assert_eq!(m.view, View::Pinned);
    assert_eq!(m.cursor(), None);
    assert_eq!(following(&m), before);
}

#[test]
fn keys_act_on_the_agent_an_empty_tab_keeps_showing() {
    let mut m = showing_fix(&[]);
    update(&mut m, key(KeyCode::Char(']')));
    let effects = update(&mut m, key(KeyCode::Char('m')));
    assert!(matches!(
        effects.as_slice(),
        [Effect::Job(Job::Pin(pinned))] if pinned.as_str() == "fix"
    ));
    update(&mut m, key(KeyCode::Char('V')));
    assert!(m.marks().is_none(), "no card to put the mark on");
}

#[test]
fn a_row_arriving_in_an_empty_needs_you_tab_waits_for_the_user_to_select_it() {
    let mut m = two_live();
    m.set_cursor(Cursor::Entry(name("web")));
    crate::fixtures::connect(&mut m, "web", Mode::Nav);
    update(&mut m, key(KeyCode::Char('[')));
    update(&mut m, key(KeyCode::Char('[')));
    let before = following(&m);
    assert_eq!(before.1.as_deref(), Some("web"));
    update(
        &mut m,
        Msg::Activities(HashMap::from([(name("fix"), asking("rm?", 5))])),
    );
    after_the_preview(&mut m);
    assert_eq!(inbox(&m), ["fix"]);
    assert_eq!(m.cursor(), None);
    assert_eq!(following(&m), before, "nothing moves on its own");
    update(&mut m, key(KeyCode::Char('j')));
    assert_eq!(m.cursor(), Some(&Cursor::Entry(name("fix"))));
    assert_eq!(
        m.selected_entry().map(|e| e.name().to_string()).as_deref(),
        Some("fix")
    );
}

#[test]
fn selecting_an_agent_the_pinned_tab_lacks_moves_to_the_agents_tab() {
    let mut m = model(&["api"]);
    update(&mut m, key(KeyCode::Char(']')));
    m.set_cursor(Cursor::Entry(name("fix")));
    assert_eq!(m.view, View::Overview);
    assert_eq!(m.cursor(), Some(&Cursor::Entry(name("fix"))));
    assert!(m.items().contains(m.cursor().expect("selected")));
    let snapshot = m.snapshot().expect("loaded").clone();
    update(&mut m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
    assert_eq!(
        m.cursor(),
        Some(&Cursor::Entry(name("fix"))),
        "survives a refresh"
    );
}

#[test]
fn an_unpinned_agent_being_seen_never_moves_the_user_off_the_pinned_tab() {
    use agent_core::activity::State;
    let mut m = model(&["api"]);
    update(
        &mut m,
        Msg::Activities(HashMap::from([(
            name("fix"),
            reported(State::Done { summary: None }, 30),
        )])),
    );
    update(&mut m, key(KeyCode::Char(']')));
    assert_eq!(m.view, View::Pinned);
    let hovered = m.cursor().cloned();
    update(
        &mut m,
        Msg::Activities(HashMap::from([(name("fix"), reported(State::Idle, 0))])),
    );
    tick(&mut m);
    assert_eq!(m.view, View::Pinned, "the tab is the user's to change");
    assert_eq!(m.cursor().cloned(), hovered, "and so is the cursor");
}

fn waiting_on_fix_and_web() -> Model {
    use agent_core::activity::State;
    let mut m = two_live();
    update(
        &mut m,
        Msg::Activities(HashMap::from([
            (name("fix"), asking("rm?", 5)),
            (name("web"), reported(State::Done { summary: None }, 600)),
        ])),
    );
    m
}

#[test]
fn the_needs_you_tab_lists_who_needs_you_in_the_order_a_visits_them() {
    let mut m = waiting_on_fix_and_web();
    update(&mut m, key(KeyCode::Char('[')));
    update(&mut m, key(KeyCode::Char('[')));
    assert_eq!(m.view.tab(), crate::model::Tab::NeedsYou);
    assert_eq!(inbox(&m), ["fix", "web"]);
    assert_eq!(m.cursor(), Some(&Cursor::Entry(name("fix"))));
}

#[test]
fn a_row_stays_put_in_the_needs_you_tab_when_its_agent_stops_needing_you() {
    use agent_core::activity::State;
    let mut m = waiting_on_fix_and_web();
    update(&mut m, key(KeyCode::Char('[')));
    update(&mut m, key(KeyCode::Char('[')));
    update(&mut m, key(KeyCode::Char('j')));
    assert_eq!(m.cursor(), Some(&Cursor::Entry(name("web"))));
    let mut seen = m.activities.clone().expect("reported");
    seen.insert(name("web"), reported(State::Idle, 0));
    seen.insert(name("fix"), reported(State::Idle, 0));
    update(&mut m, Msg::Activities(seen));
    tick(&mut m);
    assert_eq!(m.view.tab(), crate::model::Tab::NeedsYou);
    assert_eq!(inbox(&m), ["fix", "web"], "both keep their rows");
    assert_eq!(m.cursor(), Some(&Cursor::Entry(name("web"))));
    assert_eq!(m.needs_you(), Vec::<SessionName>::new());
}

#[test]
fn an_agent_that_comes_to_need_you_in_the_needs_you_tab_is_added_at_the_bottom() {
    use agent_core::activity::State;
    let mut m = two_live();
    update(
        &mut m,
        Msg::Activities(HashMap::from([(
            name("web"),
            reported(State::Done { summary: None }, 600),
        )])),
    );
    update(&mut m, key(KeyCode::Char('[')));
    update(&mut m, key(KeyCode::Char('[')));
    assert_eq!(inbox(&m), ["web"]);
    let mut next = m.activities.clone().expect("reported");
    next.insert(name("fix"), asking("rm?", 5));
    update(&mut m, Msg::Activities(next));
    assert_eq!(
        inbox(&m),
        ["web", "fix"],
        "after the rows already there, though asking comes first in `a`'s order"
    );
    assert_eq!(
        m.cursor(),
        Some(&Cursor::Entry(name("web"))),
        "the cursor stays"
    );
}

#[test]
fn leaving_the_needs_you_tab_and_coming_back_lists_it_afresh() {
    use agent_core::activity::State;
    let mut m = two_live();
    update(
        &mut m,
        Msg::Activities(HashMap::from([(
            name("web"),
            reported(State::Done { summary: None }, 600),
        )])),
    );
    update(&mut m, key(KeyCode::Char('[')));
    update(&mut m, key(KeyCode::Char('[')));
    let mut next = m.activities.clone().expect("reported");
    next.insert(name("fix"), asking("rm?", 5));
    update(&mut m, Msg::Activities(next.clone()));
    assert_eq!(inbox(&m), ["web", "fix"]);
    next.insert(name("web"), reported(State::Idle, 0));
    update(&mut m, Msg::Activities(next));
    assert_eq!(inbox(&m), ["web", "fix"]);
    update(&mut m, key(KeyCode::Char(']')));
    update(&mut m, key(KeyCode::Char('[')));
    assert_eq!(inbox(&m), ["fix"], "only who needs you now, in order");
}

#[test]
fn a_lands_in_the_needs_you_tab_on_the_most_urgent_agent() {
    let mut m = waiting_on_fix_and_web();
    assert_eq!(m.view, View::Focus);
    update(&mut m, key(KeyCode::Char('a')));
    assert_eq!(m.view.tab(), crate::model::Tab::NeedsYou);
    assert_eq!(inbox(&m), ["fix", "web"]);
    assert_eq!(m.cursor(), Some(&Cursor::Entry(name("fix"))));
}

#[test]
fn selecting_an_agent_the_needs_you_tab_lacks_moves_to_the_agents_tab() {
    let mut m = two_live();
    update(
        &mut m,
        Msg::Activities(HashMap::from([(name("fix"), asking("rm?", 5))])),
    );
    update(&mut m, key(KeyCode::Char('a')));
    assert_eq!(m.view.tab(), crate::model::Tab::NeedsYou);
    m.set_cursor(Cursor::Entry(name("web")));
    assert_eq!(m.view, View::Overview);
    assert_eq!(m.cursor(), Some(&Cursor::Entry(name("web"))));
}

#[test]
fn a_full_tab_cycle_comes_back_to_the_agent_the_pinned_tab_lacked() {
    let mut m = model(&["api"]);
    assert_eq!(m.cursor(), Some(&Cursor::Entry(name("fix"))));
    update(&mut m, key(KeyCode::Char(']')));
    assert_eq!(m.cursor(), Some(&Cursor::Entry(name("api"))));
    update(&mut m, key(KeyCode::Char(']')));
    update(&mut m, key(KeyCode::Char(']')));
    update(&mut m, key(KeyCode::Char(']')));
    assert_eq!(m.view, View::Focus);
    assert_eq!(m.cursor(), Some(&Cursor::Entry(name("fix"))));

    update(&mut m, key(KeyCode::Char('[')));
    m.set_cursor(Cursor::Entry(name("api")));
    update(&mut m, key(KeyCode::Char(']')));
    update(&mut m, key(KeyCode::Char(']')));
    assert_eq!(
        m.cursor(),
        Some(&Cursor::Entry(name("api"))),
        "moving on the pinned tab is kept"
    );
}

#[test]
fn the_pinned_tab_opens_on_its_first_pin() {
    let mut m = model(&["web"]);
    update(
        &mut m,
        Msg::Activities(HashMap::from([(name("fix"), asking("rm?", 5))])),
    );
    m.set_cursor(Cursor::Entry(name("idle")));
    update(&mut m, key(KeyCode::Char(']')));
    assert_eq!(m.view, View::Pinned);
    assert_eq!(m.cursor(), Some(&Cursor::Entry(name("web"))));
}

fn snapshot_with_tools(with_tools: bool) -> agent_core::model::Snapshot {
    let mut repos = vec![
        (
            root("/src/api"),
            RepoWorktrees {
                main: wt("/src/api"),
                linked: vec![wt("/w/api/fix"), wt("/w/api/idle")],
            },
        ),
        (
            root("/src/web"),
            RepoWorktrees {
                main: wt("/src/web"),
                linked: Vec::new(),
            },
        ),
    ];
    if with_tools {
        repos.push((
            root("/src/tools"),
            RepoWorktrees {
                main: wt("/src/tools"),
                linked: Vec::new(),
            },
        ));
    }
    let obs = Observation {
        sessions: agent_core::testing::standing(vec![SessionInfo {
            name: name("fix"),
            status: SessionStatus::Live {
                cwd: Some("/w/api/fix".into()),
            },
            identity: Identity::Unidentified,
        }]),
        repos,
        ..Observation::default()
    };
    let pins = [name("api")];
    assemble(
        &obs,
        &Layout::new("/w".into()).expect("absolute"),
        &pins,
        agent_core::testing::NAME_LIMIT,
    )
    .0
}

#[test]
fn a_displaced_agent_that_has_gone_does_not_drag_the_selection() {
    let mut m = crate::fixtures::model("/w/api/fix/src");
    m.view = crate::model::View::Focus;
    m.visibility = Visibility::All;
    update(
        &mut m,
        Msg::Snapshot(Ok((snapshot_with_tools(true), Vec::new()))),
    );
    update(
        &mut m,
        Msg::Activities(HashMap::from([(name("fix"), asking("rm?", 5))])),
    );
    m.set_cursor(Cursor::Entry(name("tools")));
    update(&mut m, key(KeyCode::Char(']')));
    let pin = Cursor::Entry(name("api"));
    assert_eq!(
        m.cursor(),
        Some(&pin),
        "tools isn't pinned, so the first pin"
    );
    update(
        &mut m,
        Msg::Snapshot(Ok((snapshot_with_tools(false), Vec::new()))),
    );
    assert_eq!(m.cursor(), Some(&pin));
    update(&mut m, key(KeyCode::Char(']')));
    update(&mut m, key(KeyCode::Char(']')));
    update(&mut m, key(KeyCode::Char(']')));
    assert_eq!(m.view, View::Focus);
    assert_eq!(m.cursor(), Some(&pin), "the gone agent is forgotten");
}

#[test]
fn a_goes_to_the_most_urgent_agent_and_says_when_nothing_waits() {
    use agent_core::activity::State;
    let mut m = two_live();
    update(&mut m, key(KeyCode::Char('a')));
    assert!(
        m.status
            .as_ref()
            .is_some_and(|s| s.text == "Nothing needs you")
    );
    m.activities.get_or_insert_default().insert(
        name("web"),
        reported(
            State::Failed {
                reason: "rate limit".into(),
            },
            30,
        ),
    );
    let effects = update(&mut m, key(KeyCode::Char('a')));
    assert_eq!(checked_sessions(&m, &effects), ["web"]);
    let effects = crate::fixtures::sighted(&mut m, &[]);
    assert!(matches!(effects.as_slice(), [Effect::Attach { name, .. }] if name.as_str() == "web"));
    assert_eq!(
        crate::fixtures::attach_landings(&m, &effects),
        [Landing::Preview]
    );
}

#[test]
fn a_long_activity_finishing_elsewhere_rings_once() {
    use agent_core::activity::State;
    let mut m = two_live();
    m.activities.get_or_insert_default().insert(
        name("fix"),
        reported(State::Working { tools: Vec::new() }, 120),
    );
    let mut next = m.activities.clone().unwrap_or_default();
    next.insert(name("fix"), reported(State::Done { summary: None }, 0));
    update(&mut m, Msg::Activities(next.clone()));
    assert!(tick(&mut m).iter().any(|e| matches!(e, Effect::Bell)));
    update(&mut m, Msg::Activities(next));
    assert!(
        !tick(&mut m).iter().any(|e| matches!(e, Effect::Bell)),
        "already done"
    );
}
