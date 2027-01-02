use super::*;
use crate::fixtures::{fleet, in_nvim, switch_approval};
use crate::harnesses::Registered;
use crate::model::{AgentStatus, Planning, StatusKind, SwitchAsk};
use agent_core::activity::Busy;
use agent_core::names::HarnessId;
use agent_core::ops::{Interrupts, Stops};
use agent_core::testing::{Doing, World};

const AGENT: &str = "auth-refresh-2";

/// `H` and `agy` chosen, on an idle agent.
fn choosing_a_model() -> Model {
    let mut m = fleet(10);
    let claude: HarnessId = "claude".parse().expect("id");
    let agy: HarnessId = "agy".parse().expect("id");
    m.harnesses.set_default(claude.clone());
    m.harnesses.register(vec![
        Registered::named(claude, "Claude".into()),
        Registered::named(agy, "agy".into()),
    ]);
    m.set_cursor(Cursor::Entry(name(AGENT)));
    m.activities
        .get_or_insert_default()
        .insert(name(AGENT), reported(State::Idle, 5));
    update(&mut m, key(KeyCode::Char('H')));
    for c in "agy".chars() {
        update(&mut m, key(KeyCode::Char(c)));
    }
    update(&mut m, key(KeyCode::Enter));
    m
}

/// No model was typed.
fn submitted() -> Model {
    let mut m = choosing_a_model();
    update(&mut m, key(KeyCode::Enter));
    m
}

fn ticket(m: &Model) -> Ticket {
    match &m.overlay {
        Overlay::Planning {
            ticket,
            planning: Planning::Switch(who),
        } if *who == name(AGENT) => *ticket,
        _ => panic!("not planning a switch"),
    }
}

fn planned(m: &mut Model, doing: Doing) -> Vec<Effect> {
    let ticket = ticket(m);
    let result = Ok(switch_approval(&mut World::new(), AGENT, doing));
    update(m, Msg::SwitchPlanned { ticket, result })
}

fn switches(effects: &[Effect]) -> bool {
    matches!(
        effects,
        [Effect::Job(Job::Switch { go, .. })]
            if go.name() == name(AGENT) && go.harness().as_str() == "agy"
    )
}

#[test]
fn choosing_a_harness_plans_the_switch_of_the_session_the_picker_opened_on() {
    let mut m = choosing_a_model();
    let session = m.selected_entry().expect("selected").session().cloned();
    assert!(session.is_some());
    let without_it = fleet(2).snapshot().expect("loaded").clone();
    update(&mut m, Msg::Snapshot(Ok((without_it, Vec::new()))));
    assert!(m.selected_entry().is_none_or(|e| e.name() != &name(AGENT)));
    let effects = update(&mut m, key(KeyCode::Enter));
    assert!(matches!(
        effects.as_slice(),
        [Effect::Job(Job::PlanSwitch(asked))]
            if asked.shown == session && asked.ticket == ticket(&m)
    ));
}

#[test]
fn an_idle_agent_is_switched_with_no_question() {
    let mut m = submitted();
    assert!(switches(&planned(&mut m, Doing::Idle)));
    assert!(matches!(m.overlay, Overlay::None));
    assert_eq!(
        m.shown_status().map(|s| s.0),
        Some(format!("switching {AGENT} to agy…"))
    );
}

#[test]
fn an_agent_busy_when_the_harness_is_chosen_is_switched_on_y_and_never_on_a_held_enter() {
    for (answer, switched) in [('n', false), ('y', true)] {
        let mut m = submitted();
        assert!(planned(&mut m, Doing::Working).is_empty());
        let Overlay::Confirm(Confirm::Switch(ask)) = &m.overlay else {
            panic!("a confirmation");
        };
        assert_eq!(
            ask.stops().and_then(Stops::activity),
            Some(Interrupts::Session(Busy::Working))
        );
        for other in [KeyCode::Enter, KeyCode::Char('x')] {
            assert!(update(&mut m, key(other)).is_empty());
            assert!(matches!(m.overlay, Overlay::Confirm(Confirm::Switch(_))));
        }
        let effects = update(&mut m, key(KeyCode::Char(answer)));
        assert_eq!(switches(&effects), switched);
        assert!(switched || effects.is_empty());
        assert!(matches!(m.overlay, Overlay::None));
    }
}

#[test]
fn a_switch_that_is_refused_shows_the_agent_again() {
    let mut m = submitted();
    let effects = planned(&mut m, Doing::Idle);
    let [Effect::Job(Job::Switch { ticket, .. })] = effects.as_slice() else {
        panic!("a switch");
    };
    m.preview_at = None;
    let result = Err(Cause::message("changed".into()));
    update(
        &mut m,
        Msg::Launched {
            ticket: *ticket,
            result,
        },
    );
    assert!(matches!(m.pane, Pane::Empty));
    let due = m.preview_at.expect("a preview is due");
    let later = m.clock.after(due.saturating_duration_since(m.clock.mono()));
    tick_at(&mut m, later);
    assert!(matches!(
        &m.pane,
        Pane::Checking {
            name: shown,
            then: Checked::Preview,
            ..
        } if *shown == name(AGENT)
    ));
    crate::fixtures::sighted(&mut m, &[]);
    assert!(matches!(
        &m.pane,
        Pane::Connecting {
            name: shown,
            landing: Landing::Preview,
            ..
        } if *shown == name(AGENT)
    ));
}

#[test]
fn an_agent_that_got_the_harness_since_is_left_alone_and_says_the_model_isnt_set() {
    let mut m = submitted();
    let world = World::new();
    let to = SwitchTo {
        harness: world.harness().id().clone(),
        model: Some("sonnet-4".parse().expect("model")),
        mode: agent_core::handoff::SwitchMode::Transfer,
    };
    let at = world.agent(AGENT, Doing::Working);
    let asked = agent_core::ops::Asked::ByName;
    let result = Ok(agent_core::ops::plan_switch(world.svc(), at, asked, to).expect("plans"));
    let ticket = ticket(&m);
    assert!(update(&mut m, Msg::SwitchPlanned { ticket, result }).is_empty());
    assert!(matches!(m.overlay, Overlay::None));
    assert_eq!(
        m.shown_status().map(|s| s.0),
        Some(format!(
            "{AGENT} already uses fake · model sonnet-4 not set"
        ))
    );
}

#[test]
fn switching_an_idle_agent_another_window_shows_is_still_confirmed() {
    let mut m = submitted();
    m.record_company(&name(AGENT), in_nvim());
    assert!(planned(&mut m, Doing::Idle).is_empty());
    assert!(matches!(
        &m.overlay,
        Overlay::Confirm(Confirm::Switch(ask)) if matches!(**ask, SwitchAsk::Disconnects(..))
    ));
    assert!(switches(&update(&mut m, key(KeyCode::Enter))));
}

#[test]
fn a_switch_planned_after_it_was_cancelled_is_ignored_and_a_refused_one_says_why() {
    let mut m = submitted();
    let cancelled = ticket(&m);
    update(&mut m, key(KeyCode::Esc));
    let late = Msg::SwitchPlanned {
        ticket: cancelled,
        result: Ok(switch_approval(&mut World::new(), AGENT, Doing::Idle)),
    };
    assert!(update(&mut m, late).is_empty());
    let entry = m.selected_entry().expect("selected").clone();
    assert!(!matches!(m.status(&entry), AgentStatus::Busy(_)));

    let mut m = submitted();
    let refused = Msg::SwitchPlanned {
        ticket: ticket(&m),
        result: Err(Cause::message("changed".into())),
    };
    assert!(update(&mut m, refused).is_empty());
    assert_eq!(m.status.as_ref().map(|s| s.kind), Some(StatusKind::Error));
}
