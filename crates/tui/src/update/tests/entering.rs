use super::*;
use crate::fixtures::{attach_landings, connect, fleet, sighted};
use crate::model::{Landing, Mode, Seat};
use agent_core::ops::Reached;
use agent_core::process::LaunchSpec;

const SHOWN: &str = "auth-refresh-2";
const OTHER: &str = "obs-layout-4";
const ENTER_FROM_LIST: Landing = Landing::Enter { from: Seat::Agents };

fn arrives(m: &Model, ticket: Ticket) -> Landing {
    m.arrival(ticket).into_landing()
}

fn click() -> Msg {
    Msg::Mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
        column: 50,
        row: 5,
        modifiers: KeyModifiers::NONE,
    })
}

fn in_agent(m: &Model) -> bool {
    matches!(m.focus(), Focus::Agent(_))
}

fn shown_in_nav(agent: &str) -> Model {
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name(agent)));
    connect(&mut m, agent, Mode::Nav);
    m.areas.terminal = ratatui::layout::Rect::new(40, 2, 80, 24);
    m
}

fn unconnected(agent: &str) -> Model {
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name(agent)));
    m.pane = Pane::Empty;
    m
}

fn shown(agent: &str) -> Arrived {
    Arrived {
        session: name(agent),
        spec: LaunchSpec::new("cat"),
    }
}

fn starts(m: &mut Model, agent: &str, ticket: Ticket, how: Result<Reached, StartFailed>) {
    let name = name(agent);
    assert!(update(m, Msg::Started { name, ticket, how }).is_empty());
}

pub(super) fn no_program() -> StartFailed {
    use agent_core::ports::{Began, Reason};
    let world = agent_core::testing::World::new();
    let why = Began::Failed(Reason::said("no such program"));
    world.host.listens().send(why).expect("is listened to");
    let at = world.exited(SHOWN);
    let launch = agent_core::ops::start(world.svc(), &at, world.harness(), None).expect("starts");
    launch.wait().expect_err("fails")
}

const NO_PROGRAM: &str = "auth-refresh-2 didn't start: no such program";

fn said(m: &Model) -> Option<&str> {
    m.status.as_ref().map(|status| status.text.as_str())
}

/// The agent shown in NAV, its start launched and not heard of yet.
fn starting(agent: &str) -> (Model, Ticket) {
    let mut m = unconnected(agent);
    let ticket = connecting_for(&mut m, agent, Landing::Preview);
    land(&mut m, agent, ticket);
    connect(&mut m, agent, Mode::Nav);
    (m, ticket)
}

fn waiting_ticket(m: &Model) -> Ticket {
    match &m.pane {
        Pane::Connecting { ticket, .. } => *ticket,
        _ => panic!("the pane is not connecting"),
    }
}

fn connecting_for(m: &mut Model, agent: &str, landing: Landing) -> Ticket {
    let ticket = m.ticket();
    m.set_pane(Pane::Connecting {
        name: name(agent),
        ticket,
        landing,
    });
    ticket
}

fn land(m: &mut Model, agent: &str, ticket: Ticket) -> Vec<Effect> {
    update(
        m,
        Msg::Launched {
            ticket,
            result: Ok(shown(agent)),
        },
    )
}

fn previews_once_checked(m: &mut Model, asked: &[Effect], agent: &str) {
    assert_eq!(checked_sessions(m, asked), [agent]);
    let effects = sighted(m, &[]);
    assert_eq!(attach_landings(m, &effects), [Landing::Preview]);
    assert_eq!(arrives(m, waiting_ticket(m)), Landing::Preview);
}

#[test]
fn enter_and_i_enter_an_agent_that_is_already_connected() {
    for code in [KeyCode::Enter, KeyCode::Char('i')] {
        let mut m = shown_in_nav(SHOWN);
        assert!(!in_agent(&m));
        update(&mut m, key(code));
        assert!(in_agent(&m), "{code:?}");
    }
}

#[test]
fn enter_and_i_on_an_agent_not_yet_connected_wait_to_enter_once_checked() {
    for code in [KeyCode::Enter, KeyCode::Char('i')] {
        let mut m = unconnected(OTHER);
        let asked = update(&mut m, key(code));
        assert_eq!(checked_sessions(&m, &asked), [OTHER]);
        let effects = sighted(&mut m, &[]);
        assert_eq!(attach_landings(&m, &effects), [ENTER_FROM_LIST], "{code:?}");
        assert_eq!(arrives(&m, waiting_ticket(&m)), ENTER_FROM_LIST);
    }
}

#[test]
fn enter_then_moving_the_cursor_before_the_check_is_back_only_previews() {
    let mut m = unconnected(OTHER);
    let asked = update(&mut m, key(KeyCode::Enter));
    update(&mut m, key(KeyCode::Char('j')));
    assert_ne!(m.cursor().and_then(Cursor::entry_name), Some(&name(OTHER)));
    previews_once_checked(&mut m, &asked, OTHER);
    assert!(!in_agent(&m));
}

#[test]
fn enter_then_opening_the_peek_before_the_check_is_back_previews_and_keeps_the_peek() {
    let mut m = unconnected(OTHER);
    let asked = update(&mut m, key(KeyCode::Enter));
    update(&mut m, key(KeyCode::Char('v')));
    assert!(m.peek.is_some());
    previews_once_checked(&mut m, &asked, OTHER);
    assert!(m.peek.is_some(), "the peek is still open");
}

#[test]
fn enter_then_opening_help_before_the_check_is_back_previews_behind_it() {
    let mut m = unconnected(OTHER);
    let asked = update(&mut m, key(KeyCode::Enter));
    update(&mut m, key(KeyCode::Char('?')));
    previews_once_checked(&mut m, &asked, OTHER);
    assert!(matches!(m.overlay, Overlay::Help(_)));
    assert!(!in_agent(&m));
}

#[test]
fn zero_in_the_agent_list_shows_the_agent_in_nav_without_waiting_to_enter() {
    let mut m = unconnected(OTHER);
    let asked = update(&mut m, key(KeyCode::Char('0')));
    previews_once_checked(&mut m, &asked, OTHER);
}

#[test]
fn zero_on_the_agent_already_shown_keeps_its_connection_in_nav() {
    let mut m = shown_in_nav(SHOWN);
    update(&mut m, key(KeyCode::Char('0')));
    assert_eq!(m.pane.session(), Some(&name(SHOWN)));
    assert!(m.pane.connection().is_some_and(|c| c.mode == Mode::Nav));
}

#[test]
fn escape_in_the_agent_list_does_nothing() {
    let mut m = shown_in_nav(SHOWN);
    let effects = update(&mut m, key(KeyCode::Esc));
    assert!(effects.is_empty());
    assert!(!in_agent(&m));
    assert_eq!(m.panel, Panel::Agents);
}

#[test]
fn a_switcher_pick_selects_and_previews_without_entering() {
    let mut m = shown_in_nav(SHOWN);
    update(&mut m, key(KeyCode::Char(' ')));
    type_text(&mut m, OTHER);
    let asked = update(&mut m, key(KeyCode::Enter));
    assert!(matches!(m.overlay, Overlay::None));
    assert_eq!(m.cursor().and_then(Cursor::entry_name), Some(&name(OTHER)));
    previews_once_checked(&mut m, &asked, OTHER);
}

fn pick(m: &mut Model, agent: &str) -> Vec<Effect> {
    update(m, key(KeyCode::Char(' ')));
    type_text(m, agent);
    update(m, key(KeyCode::Enter))
}

/// The ticket of the start a switcher pick of `agent`, which isn't running,
/// asked for.
fn picked(m: &mut Model, agent: &str) -> Ticket {
    let effects = pick(m, agent);
    let [Effect::Job(Job::Start { at, ticket, .. })] = effects.as_slice() else {
        panic!("expected one start job");
    };
    assert_eq!(at.name(), name(agent));
    *ticket
}

#[test]
fn a_switcher_pick_that_isnt_running_is_started_and_shown_without_entering() {
    for agent in ["idle", "api"] {
        let mut m = model(&[]);
        let ticket = picked(&mut m, agent);
        assert!(matches!(m.overlay, Overlay::None));
        assert_eq!(m.cursor().and_then(Cursor::entry_name), Some(&name(agent)));
        land(&mut m, agent, ticket);
        assert_eq!(arrives(&m, ticket), Landing::Preview, "{agent}");
    }
}

#[test]
fn enter_from_another_panel_on_a_session_still_starting_enters_from_there() {
    let mut m = model(&[]);
    m.set_cursor(Cursor::Entry(name("idle")));
    let effects = update(&mut m, key(KeyCode::Enter));
    let [Effect::Job(Job::Start { ticket, .. })] = effects.as_slice() else {
        panic!("expected one start job");
    };
    update(&mut m, key(KeyCode::Char('3')));
    assert_eq!(m.panel.seat(), Seat::Changes);
    assert!(update(&mut m, key(KeyCode::Char('i'))).is_empty());
    let from = Seat::Changes;
    assert_eq!(arrives(&m, *ticket), Landing::Enter { from });
}

#[test]
fn a_pick_after_moving_away_waits_for_the_start_already_asked_for() {
    let mut m = model(&[]);
    let ticket = picked(&mut m, "idle");
    m.set_cursor(Cursor::Entry(name("fix")));
    m.set_pane(Pane::Empty);
    pick(&mut m, "idle");
    assert_eq!(waiting_ticket(&m), ticket);
    land(&mut m, "idle", ticket);
    m.set_pane(Pane::Empty);
    let created = pick(&mut m, "idle");
    previews_once_checked(&mut m, &created, "idle");
}

#[test]
fn moving_off_a_session_still_starting_and_back_shows_it_when_it_lands() {
    let mut m = model(&[]);
    m.set_cursor(Cursor::Entry(name("idle")));
    let effects = update(&mut m, key(KeyCode::Enter));
    let [Effect::Job(Job::Start { ticket, .. })] = effects.as_slice() else {
        panic!("expected one start job");
    };
    for agent in ["fix", "idle"] {
        m.set_cursor(Cursor::Entry(name(agent)));
        let rested = m.clock.after(crate::model::PREVIEW_DEBOUNCE);
        tick_at(&mut m, rested);
    }
    assert_eq!(waiting_ticket(&m), *ticket);
    assert_eq!(arrives(&m, *ticket), Landing::Preview);
}

#[test]
fn a_session_that_started_is_not_started_again_before_a_snapshot_lists_it() {
    let mut m = model(&[]);
    let ticket = picked(&mut m, "idle");
    land(&mut m, "idle", ticket);
    m.set_pane(Pane::Empty);
    starts(&mut m, "idle", ticket, Ok(Reached::Running));
    let created = pick(&mut m, "idle");
    previews_once_checked(&mut m, &created, "idle");
    m.set_pane(Pane::Empty);
    forget_gone(&mut m);
    picked(&mut m, "idle");
}

#[test]
fn a_start_that_fails_can_be_asked_for_again() {
    let mut m = model(&[]);
    let ticket = picked(&mut m, "idle");
    let result = Err(Cause::message("boom".into()));
    update(&mut m, Msg::Launched { ticket, result });
    let again = picked(&mut m, "idle");
    land(&mut m, "idle", again);
    starts(&mut m, "idle", again, Err(no_program()));
    picked(&mut m, "idle");
}

#[test]
fn the_switcher_says_whether_a_pick_is_switched_to_or_started() {
    let m = model(&[]);
    for (query, verb) in [("fix", "switch"), ("idle", "start"), ("api", "resurrect")] {
        let mut switcher = Switcher::default();
        switcher.query.set_text(query.into());
        let rows = switcher::rows(&m, &switcher);
        assert_eq!(rows[0].verb(&m), Some(verb), "{query}");
    }
}

#[test]
fn enter_on_a_session_still_starting_enters_it_when_it_lands_and_starts_nothing() {
    let mut m = model(&[]);
    let ticket = picked(&mut m, "idle");
    assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
    land(&mut m, "idle", ticket);
    assert_eq!(arrives(&m, ticket), ENTER_FROM_LIST);
}

#[test]
fn a_switcher_pick_of_a_session_still_starting_shows_it_and_starts_nothing() {
    let mut m = model(&[]);
    let ticket = picked(&mut m, "idle");
    update(&mut m, key(KeyCode::Enter));
    assert!(pick(&mut m, "idle").is_empty());
    assert_eq!(arrives(&m, ticket), Landing::Preview);
}

#[test]
fn the_attention_key_selects_and_previews_the_agent_that_needs_you() {
    let mut m = fleet(10);
    let urgent = m.needs_you()[0].clone();
    let other = m
        .snapshot()
        .expect("loaded")
        .entries()
        .map(|(_, e)| e.name().clone())
        .find(|n| *n != urgent && m.attachable(n))
        .expect("another live agent");
    m.set_cursor(Cursor::Entry(other));
    m.pane = Pane::Empty;
    let asked = update(&mut m, key(KeyCode::Char('a')));
    assert_eq!(m.cursor().and_then(Cursor::entry_name), Some(&urgent));
    assert!(
        m.status
            .as_ref()
            .is_some_and(|s| s.text == format!("{urgent} needs you · ⏎ enters"))
    );
    previews_once_checked(&mut m, &asked, urgent.as_str());
}

#[test]
fn a_click_on_the_terminal_does_not_enter_the_agent() {
    let mut m = shown_in_nav(SHOWN);
    let effects = update(&mut m, click());
    assert!(effects.is_empty());
    assert!(!in_agent(&m));
}

#[test]
fn a_click_on_a_document_in_the_main_pane_focuses_it_and_does_not_enter() {
    let mut m = shown_in_nav(OTHER);
    update(&mut m, key(KeyCode::Char('3')));
    assert!(m.shows_document());
    m.areas.terminal = ratatui::layout::Rect::new(40, 2, 80, 24);
    update(&mut m, click());
    assert!(m.main_focused());
    assert!(!in_agent(&m));
}

#[test]
fn a_launch_submitted_from_the_form_waits_to_preview() {
    let mut m = model(&[]);
    update(&mut m, key(KeyCode::Char('c')));
    type_text(&mut m, "feature/x");
    let effects = update(&mut m, key(KeyCode::Enter));
    let Some(Effect::Job(Job::Launch { ticket, launch, .. })) = effects.first() else {
        panic!("expected a launch job");
    };
    let (ticket, session) = (*ticket, launch.session());
    assert!(matches!(
        &m.pane,
        Pane::Connecting {
            landing: Landing::Preview,
            ..
        }
    ));
    m.set_cursor(Cursor::Entry(session.clone()));
    let landed = land(&mut m, session.as_str(), ticket);
    assert!(matches!(landed.as_slice(), [Effect::Connect { .. }]));
    assert_eq!(arrives(&m, ticket), Landing::Preview);
    assert_eq!(said(&m), None);
    starts(&mut m, session.as_str(), ticket, Ok(Reached::Running));
    let ready = format!("{session} is ready · ⏎ enters");
    assert_eq!(said(&m), Some(ready.as_str()));
}

#[test]
fn a_session_started_by_enter_enters_when_it_lands_with_the_user_still_on_its_row() {
    let mut m = model(&[]);
    m.set_cursor(Cursor::Entry(name("idle")));
    let effects = update(&mut m, key(KeyCode::Enter));
    let [Effect::Job(Job::Start { ticket, .. })] = effects.as_slice() else {
        panic!("expected one start job");
    };
    let ticket = *ticket;
    assert!(matches!(
        &m.pane,
        Pane::Connecting {
            landing: Landing::Enter { .. },
            ..
        }
    ));
    land(&mut m, "idle", ticket);
    assert!(m.status.as_ref().is_none_or(|s| !s.text.contains("ready")));
    let arrival = m.arrival(ticket);
    connect(&mut m, "idle", Mode::Nav);
    connected(&mut m, arrival);
    assert!(in_agent(&m));
}

#[test]
fn a_session_started_by_enter_only_previews_when_the_cursor_moved_on_and_says_nothing() {
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name(OTHER)));
    let ticket = connecting_for(&mut m, OTHER, ENTER_FROM_LIST);
    m.set_cursor(Cursor::Entry(name(SHOWN)));
    land(&mut m, OTHER, ticket);
    assert_eq!(arrives(&m, ticket), Landing::Preview);
    assert!(m.status.as_ref().is_none_or(|s| !s.text.contains("ready")));
}

#[test]
fn a_session_started_by_enter_only_previews_when_something_is_open_over_the_list() {
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name(OTHER)));
    let ticket = connecting_for(&mut m, OTHER, ENTER_FROM_LIST);
    update(&mut m, key(KeyCode::Char(' ')));
    land(&mut m, OTHER, ticket);
    assert_eq!(arrives(&m, ticket), Landing::Preview);
}

#[test]
fn a_launch_that_lands_after_another_launch_took_the_pane_only_previews() {
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name(OTHER)));
    let first = connecting_for(&mut m, OTHER, ENTER_FROM_LIST);
    connecting_for(&mut m, OTHER, ENTER_FROM_LIST);
    land(&mut m, OTHER, first);
    assert_eq!(arrives(&m, first), Landing::Preview);
}

#[test]
fn selecting_the_agent_enter_is_starting_keeps_the_pane_waiting_for_it() {
    let sessions_keys = [KeyCode::Char('0')];
    for code in sessions_keys {
        let mut m = model(&[]);
        m.set_cursor(Cursor::Entry(name("idle")));
        update(&mut m, key(KeyCode::Enter));
        let ticket = waiting_ticket(&m);
        update(&mut m, key(code));
        assert_eq!(waiting_ticket(&m), ticket, "{code:?}");
    }
    let mut m = model(&[]);
    m.set_cursor(Cursor::Entry(name("idle")));
    update(&mut m, key(KeyCode::Enter));
    let ticket = waiting_ticket(&m);
    update(&mut m, key(KeyCode::Char(' ')));
    type_text(&mut m, "idle");
    update(&mut m, key(KeyCode::Enter));
    assert_eq!(waiting_ticket(&m), ticket, "the switcher");
}

#[test]
fn a_later_selection_of_the_agent_enter_is_starting_downgrades_the_entry_to_a_preview() {
    for pick in ["0", "switcher"] {
        let mut m = model(&[]);
        m.set_cursor(Cursor::Entry(name("idle")));
        update(&mut m, key(KeyCode::Enter));
        let ticket = waiting_ticket(&m);
        assert_eq!(arrives(&m, ticket), ENTER_FROM_LIST, "{pick}");
        if pick == "0" {
            update(&mut m, key(KeyCode::Char('0')));
        } else {
            update(&mut m, key(KeyCode::Char(' ')));
            type_text(&mut m, "idle");
            update(&mut m, key(KeyCode::Enter));
        }
        assert_eq!(arrives(&m, ticket), Landing::Preview, "{pick}");
    }
}

#[test]
fn a_switcher_pick_of_the_agent_enter_is_checking_does_not_enter_once_checked() {
    let mut m = unconnected(OTHER);
    let asked = update(&mut m, key(KeyCode::Enter));
    update(&mut m, key(KeyCode::Char(' ')));
    type_text(&mut m, OTHER);
    update(&mut m, key(KeyCode::Enter));
    previews_once_checked(&mut m, &asked, OTHER);
}

#[test]
fn a_start_landing_after_the_keys_moved_to_another_panel_only_previews() {
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name(OTHER)));
    let ticket = connecting_for(&mut m, OTHER, ENTER_FROM_LIST);
    m.panel = Panel::activity();
    land(&mut m, OTHER, ticket);
    assert_eq!(arrives(&m, ticket), Landing::Preview);
}

#[test]
fn a_start_landing_with_the_keys_still_in_the_panel_that_asked_enters() {
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name(OTHER)));
    m.panel = Panel::Changes { file: 0 };
    let from = Landing::Enter {
        from: Seat::Changes,
    };
    let ticket = connecting_for(&mut m, OTHER, from.clone());
    m.panel = Panel::Changes { file: 1 };
    land(&mut m, OTHER, ticket);
    assert_eq!(arrives(&m, ticket), from);
}

#[test]
fn enter_then_moving_the_keys_to_the_activity_before_the_check_is_back_only_previews() {
    let mut m = unconnected(OTHER);
    let asked = update(&mut m, key(KeyCode::Enter));
    m.panel = Panel::activity();
    previews_once_checked(&mut m, &asked, OTHER);
    assert!(!in_agent(&m));
}

#[test]
fn selecting_an_agent_the_form_is_still_launching_is_refused_and_keeps_its_pane() {
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name(OTHER)));
    let ticket = connecting_for(&mut m, OTHER, Landing::Preview);
    m.launching.push((ticket, name(OTHER)));
    let effects = update(&mut m, key(KeyCode::Char('0')));
    assert!(effects.is_empty());
    assert_eq!(waiting_ticket(&m), ticket);
    assert!(
        m.status
            .as_ref()
            .is_some_and(|s| s.text.contains("still starting"))
    );
}

#[test]
fn an_agent_is_said_to_be_ready_only_once_it_runs_and_only_while_it_is_previewed() {
    let (mut m, ticket) = starting(SHOWN);
    assert_eq!(said(&m), None);
    starts(&mut m, SHOWN, ticket, Ok(Reached::Running));
    let ready = format!("{SHOWN} is ready · ⏎ enters");
    assert_eq!(said(&m), Some(ready.as_str()));

    let (mut m, ticket) = starting(SHOWN);
    m.pane.connection_mut().expect("connected").mode = Mode::Agent;
    starts(&mut m, SHOWN, ticket, Ok(Reached::Running));
    assert_eq!(said(&m), None);
}

#[test]
fn a_start_that_timed_out_doesnt_say_to_attach() {
    let (mut m, ticket) = starting(SHOWN);
    starts(&mut m, SHOWN, ticket, Ok(Reached::Late));
    let waiting = format!("{SHOWN} hasn't started yet");
    assert_eq!(said(&m), Some(waiting.as_str()));
}

#[test]
fn a_failed_start_empties_the_pane_so_its_client_ending_doesnt_hide_why() {
    let (mut m, ticket) = starting(SHOWN);
    starts(&mut m, SHOWN, ticket, Err(no_program()));
    assert!(matches!(m.pane, Pane::Empty));
    connection_ended(&mut m);
    assert_eq!(said(&m), Some(NO_PROGRAM));
}

#[test]
fn a_failure_that_comes_before_the_client_leaves_nothing_to_connect() {
    let mut m = unconnected(SHOWN);
    let ticket = connecting_for(&mut m, SHOWN, Landing::Preview);
    land(&mut m, SHOWN, ticket);
    starts(&mut m, SHOWN, ticket, Err(no_program()));
    assert!(m.pane.awaiting(ticket).is_none());
    assert_eq!(said(&m), Some(NO_PROGRAM));
}

#[test]
fn a_failure_is_dropped_once_its_agent_was_removed_or_started_again() {
    let (mut m, ticket) = starting(SHOWN);
    m.agents.remove(&name(SHOWN));
    starts(&mut m, SHOWN, ticket, Err(no_program()));
    assert_eq!(said(&m), None);

    let (mut m, first) = starting(SHOWN);
    let second = connecting_for(&mut m, SHOWN, Landing::Preview);
    land(&mut m, SHOWN, second);
    starts(&mut m, SHOWN, first, Err(no_program()));
    assert_eq!(said(&m), None);
    starts(&mut m, SHOWN, second, Err(no_program()));
    assert_eq!(said(&m), Some(NO_PROGRAM));
}

#[test]
fn a_start_cut_short_by_a_kill_is_not_a_failed_one() {
    let (mut m, ticket) = starting(SHOWN);
    update(&mut m, key(KeyCode::Char('d')));
    let effects = update(&mut m, key(KeyCode::Char('y')));
    assert!(matches!(effects.as_slice(), [Effect::Job(Job::Kill(_))]));
    starts(&mut m, SHOWN, ticket, Err(no_program()));
    assert_eq!(said(&m), None);
}
