use super::*;
use crate::fixtures::{fleet, fleet_doing, fleet_with};
use crate::harnesses::Registered;
use crate::model::{Tab, Unsent};

const TASK: &str = "pull stats";
const MADE: &str = "stats";

fn asked(effects: &[Effect]) -> Vec<(String, Ticket)> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Make(making) => Some((making.task.as_str().to_string(), making.ticket)),
            _ => None,
        })
        .collect()
}

/// The start of the agent that was made, and nothing else.
fn its_start(effects: &[Effect]) -> Ticket {
    let [Effect::Job(Job::Start { at, ticket, .. })] = effects else {
        panic!("one start: {}", effects.len());
    };
    assert_eq!(at.name(), name(MADE));
    *ticket
}

fn start(m: &mut Model) -> Ticket {
    update(m, key(KeyCode::Char('N')));
    type_text(m, TASK);
    let asked = asked(&update(m, key(KeyCode::Enter)));
    let [(task, ticket)] = asked.as_slice() else {
        panic!("one making: {asked:?}");
    };
    assert_eq!(task, TASK);
    *ticket
}

fn answer(m: &mut Model, ticket: Ticket, result: Result<Startable, Cause>) -> Vec<Effect> {
    update(m, Msg::Made { ticket, result })
}

/// A refresh of a fleet of `agents` that lists the new agent too, idle.
fn lists_it(m: &mut Model, agents: usize) {
    let listed = fleet_with(agents, &[], &[(MADE, Some(TASK))]);
    let snapshot = listed.snapshot().expect("loaded").clone();
    update(m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
}

fn made() -> Startable {
    let listed = fleet_with(0, &[], &[(MADE, Some(TASK))]);
    let (_, entry) = listed
        .snapshot()
        .expect("loaded")
        .entry(&name(MADE))
        .expect("listed");
    entry.startable().expect("is idle")
}

fn makes(m: &mut Model, ticket: Ticket, agents: usize) -> Ticket {
    lists_it(m, agents);
    its_start(&answer(m, ticket, Ok(made())))
}

fn no_harness() -> Cause {
    Cause::message("Claude isn't installed".into())
}

fn mouse(kind: MouseEventKind) -> Msg {
    Msg::Mouse(MouseEvent {
        kind,
        column: 5,
        row: 4,
        modifiers: KeyModifiers::NONE,
    })
}

fn box_open(m: &Model) -> bool {
    matches!(m.overlay, Overlay::Talk(Recipient::NoRepo))
}

fn kept_text(m: &Model) -> Option<&str> {
    match &m.errand {
        Errand::Editing { text, .. } => Some(text.as_str()),
        Errand::Starting { .. } => None,
    }
}

fn chosen(m: &Model) -> Option<&str> {
    m.cursor()
        .and_then(Cursor::entry_name)
        .map(SessionName::as_str)
}

#[test]
fn it_starts_from_every_selection_and_an_empty_list_and_is_shown_without_being_entered() {
    let panels = [Panel::Agents, Panel::activity(), Panel::Changes];
    let mut cases = Vec::new();
    for (tab, agents) in Tab::ALL.into_iter().flat_map(|tab| [(tab, 0), (tab, 8)]) {
        let on = |cursor: Option<&Cursor>, panel: &Panel| {
            let mut m = fleet(agents);
            m.show_view(tab);
            if let Some(cursor) = cursor {
                m.set_cursor(cursor.clone());
            }
            m.panel = panel.clone();
            m
        };
        cases.push((on(None, &Panel::Agents), agents));
        for cursor in on(None, &Panel::Agents).items() {
            cases.extend(
                panels
                    .iter()
                    .map(|panel| (on(Some(&cursor), panel), agents)),
            );
        }
    }
    let on_a_repo = |(m, _): &(Model, usize)| matches!(m.cursor(), Some(Cursor::Repo(_)));
    assert!(cases.iter().any(on_a_repo));
    for (mut m, agents) in cases {
        let from = m.cursor().cloned();
        let ticket = start(&mut m);
        assert!(box_open(&m), "until it is made");
        makes(&mut m, ticket, agents);
        assert!(matches!(m.overlay, Overlay::None), "{from:?}");
        assert_eq!(kept_text(&m), Some(""));
        assert_eq!(chosen(&m), Some(MADE), "{from:?}");
        assert_eq!(m.called(&name(MADE)).to_string(), TASK);
        let due = m.preview_at.expect("a preview is due");
        let mut later = m.clock;
        later = later.after(due.saturating_duration_since(later.mono()));
        tick_at(&mut m, later);
        assert!(!matches!(m.focus(), Focus::Agent(_)));
        assert_eq!(m.pane.session(), Some(&name(MADE)), "{from:?}");
        assert!(matches!(
            m.pane,
            Pane::Connecting {
                landing: Landing::Preview,
                ..
            }
        ));
    }
}

#[test]
fn an_empty_box_starts_nothing_and_stays_open() {
    for typed in ["", "  "] {
        let mut m = fleet(0);
        update(&mut m, key(KeyCode::Char('N')));
        type_text(&mut m, typed);
        assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
        assert!(box_open(&m));
        assert_eq!(status(&m), "type something first · Esc closes");
        update(&mut m, key(KeyCode::Esc));
        assert_eq!(kept_text(&m), Some(""));
    }
}

#[test]
fn it_takes_lines_pastes_and_an_editor_as_the_send_box_does() {
    let mut m = fleet(8);
    update(&mut m, key(KeyCode::Char('N')));
    type_text(&mut m, "one");
    update(&mut m, key_with(KeyCode::Enter, KeyModifiers::ALT));
    update(&mut m, Msg::Paste("two\r\nthree".into()));
    assert_eq!(kept_text(&m), Some("one\ntwo\nthree"));
    let effects = update(&mut m, key_with(KeyCode::Char('e'), KeyModifiers::CONTROL));
    let [Effect::EditMessage { to, text }] = effects.as_slice() else {
        panic!("one edit");
    };
    assert_eq!(text, "one\ntwo\nthree");
    assert_eq!(message_edited(&mut m, to, Ok(Some("four".into()))), None);
    type_text(&mut m, "!");
    assert!(box_open(&m));
    let effects = update(&mut m, key(KeyCode::Enter));
    assert_eq!(asked(&effects)[0].0, "four!");
}

#[test]
fn escape_keeps_the_text_for_the_next_time_and_quitting_counts_it() {
    let mut m = fleet(8);
    update(&mut m, key(KeyCode::Char('N')));
    type_text(&mut m, TASK);
    update(&mut m, key(KeyCode::Esc));
    assert!(matches!(m.overlay, Overlay::None));
    assert!(update(&mut m, key(KeyCode::Char('q'))).is_empty());
    assert!(matches!(
        m.overlay,
        Overlay::Confirm(Confirm::Quit(Unsent { messages: 1, .. }))
    ));
    update(&mut m, key(KeyCode::Esc));
    update(&mut m, key(KeyCode::Char('N')));
    assert!(box_open(&m));
    assert_eq!(kept_text(&m), Some(TASK));
}

#[test]
fn a_second_enter_or_another_n_while_it_starts_starts_no_other() {
    let mut m = fleet(8);
    start(&mut m);
    assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
    update(&mut m, key(KeyCode::Esc));
    update(&mut m, key(KeyCode::Char('N')));
    type_text(&mut m, "x");
    assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
}

#[test]
fn a_start_that_made_no_agent_keeps_the_box_with_its_text_and_why() {
    let mut m = fleet(8);
    let ticket = start(&mut m);
    assert!(answer(&mut m, ticket, Err(no_harness())).is_empty());
    assert!(box_open(&m));
    assert_eq!(kept_text(&m), Some(TASK));
    assert!(matches!(&m.errand, Errand::Editing { failed: Some(why), .. } if *why == no_harness()));
    assert_eq!(m.follow, None);
    let again = asked(&update(&mut m, key(KeyCode::Enter)));
    assert_eq!(again.len(), 1, "it can be tried again");
    assert_ne!(again[0].1, ticket);
}

#[test]
fn a_start_that_made_no_agent_once_the_box_is_closed_says_why_and_keeps_the_text() {
    let mut m = fleet(8);
    let ticket = start(&mut m);
    update(&mut m, key(KeyCode::Esc));
    answer(&mut m, ticket, Err(no_harness()));
    assert!(
        matches!(m.overlay, Overlay::None),
        "nothing opens by itself"
    );
    assert_eq!(status(&m), "not started, N to edit: Claude isn't installed");
    update(&mut m, key(KeyCode::Char('N')));
    assert_eq!(kept_text(&m), Some(TASK));
}

#[test]
fn why_nothing_was_made_is_shown_until_the_text_changes() {
    let failed =
        |m: &Model| matches!(&m.errand, Errand::Editing { failed, .. } if failed.is_some());
    let mut m = fleet(8);
    let ticket = start(&mut m);
    answer(&mut m, ticket, Err(no_harness()));
    for stays in [
        key(KeyCode::Left),
        key(KeyCode::Up),
        key_with(KeyCode::Char('v'), KeyModifiers::CONTROL),
        key_with(KeyCode::Char('a'), KeyModifiers::CONTROL),
        Msg::Paste(String::new()),
    ] {
        update(&mut m, stays);
        assert!(failed(&m));
    }
    type_text(&mut m, "x");
    assert!(!failed(&m));
}

#[test]
fn enter_on_its_row_while_it_starts_says_so_and_starts_no_other() {
    let mut m = fleet(8);
    let ticket = start(&mut m);
    makes(&mut m, ticket, 8);
    assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
    assert_eq!(status(&m), "pull stats is still starting");
}

#[test]
fn a_start_that_fails_is_said_and_leaves_the_row_for_enter_to_start() {
    let mut m = fleet(8);
    let ticket = start(&mut m);
    let ticket = makes(&mut m, ticket, 8);
    let result = Err(Cause::message("no such host".into()));
    assert!(update(&mut m, Msg::Launched { ticket, result }).is_empty());
    assert_eq!(status(&m), "no such host");
    assert!(matches!(m.overlay, Overlay::None));
    assert_eq!(kept_text(&m), Some(""), "the row has the task");
    assert_eq!(chosen(&m), Some(MADE));
    its_start(&update(&mut m, key(KeyCode::Enter)));
}

#[test]
fn one_started_from_its_row_before_the_answer_isnt_started_again() {
    let mut m = fleet(8);
    let ticket = start(&mut m);
    update(&mut m, key(KeyCode::Esc));
    lists_it(&mut m, 8);
    m.set_cursor(Cursor::Entry(name(MADE)));
    its_start(&update(&mut m, key(KeyCode::Enter)));
    assert!(answer(&mut m, ticket, Ok(made())).is_empty());
    assert!(matches!(
        m.pane,
        Pane::Connecting {
            landing: Landing::Enter { .. },
            ..
        }
    ));
}

#[test]
fn one_no_snapshot_lists_yet_is_started_and_shown_once_one_does() {
    let mut m = fleet(8);
    let ticket = start(&mut m);
    its_start(&answer(&mut m, ticket, Ok(made())));
    assert_ne!(chosen(&m), Some(MADE));
    lists_it(&mut m, 8);
    assert_eq!(chosen(&m), Some(MADE));
}

#[test]
fn an_answer_to_an_earlier_start_changes_nothing() {
    for late in [Ok(made()), Err(no_harness())] {
        let mut m = fleet(8);
        let stale = start(&mut m);
        answer(&mut m, stale, Err(no_harness()));
        update(&mut m, key(KeyCode::Enter));
        let before = m.cursor().cloned();
        assert!(answer(&mut m, stale, late).is_empty());
        assert!(matches!(m.errand, Errand::Starting { .. }));
        assert!(box_open(&m));
        assert_eq!(m.cursor().cloned(), before);
    }
}

#[test]
fn closing_the_box_and_only_moving_the_mouse_still_shows_it() {
    let mut m = fleet(8);
    let ticket = start(&mut m);
    update(&mut m, key(KeyCode::Esc));
    update(&mut m, mouse(MouseEventKind::Moved));
    makes(&mut m, ticket, 8);
    assert_eq!(chosen(&m), Some(MADE));
}

#[test]
fn doing_anything_else_once_either_box_is_closed_keeps_the_selection() {
    let moves: [fn() -> Msg; 5] = [
        || Msg::Paste("for another agent".into()),
        || key(KeyCode::Char('j')),
        || key(KeyCode::Char('3')),
        || mouse(MouseEventKind::Down(crossterm::event::MouseButton::Left)),
        || mouse(MouseEventKind::ScrollDown),
    ];
    let keeps = |m: &mut Model, go: fn() -> Msg, shows: &dyn Fn(&mut Model)| {
        update(m, go());
        let (at, panel) = (m.cursor().cloned(), m.panel.clone());
        shows(m);
        assert_eq!((m.cursor().cloned(), m.panel.clone()), (at, panel));
    };
    for go in moves {
        let mut m = fleet(8);
        let ticket = start(&mut m);
        update(&mut m, key(KeyCode::Esc));
        keeps(&mut m, go, &|m| {
            makes(m, ticket, 8);
        });

        let mut m = fleet(8);
        let ticket = start(&mut m);
        update(&mut m, key(KeyCode::Esc));
        its_start(&answer(&mut m, ticket, Ok(made())));
        keeps(&mut m, go, &|m| lists_it(m, 8));

        let mut m = in_the_background();
        keeps(&mut m, go, &lists_the_new_one);

        let (mut m, ticket) = submitted();
        launched(&mut m, ticket);
        keeps(&mut m, go, &lists_the_new_one);
    }
}

/// A new agent in a repo, its form open while it is created.
fn submitted() -> (Model, Ticket) {
    let mut m = fleet(8);
    update(&mut m, key(KeyCode::Char('n')));
    type_text(&mut m, "add dark mode");
    let effects = update(&mut m, key(KeyCode::Enter));
    let [Effect::Job(Job::Launch { ticket, .. })] = effects.as_slice() else {
        panic!("one launch");
    };
    (m, *ticket)
}

fn launched(m: &mut Model, ticket: Ticket) {
    let shown = Arrived {
        session: name("add-dark-mode"),
        spec: agent_core::process::LaunchSpec::new("agent"),
    };
    let result = Ok(shown);
    update(m, Msg::Launched { ticket, result });
    assert!(matches!(m.overlay, Overlay::None));
}

/// The same with its form closed with `Esc`.
fn in_the_background() -> Model {
    let (mut m, _) = submitted();
    update(&mut m, key(KeyCode::Esc));
    m
}

fn lists_the_new_one(m: &mut Model) {
    let listed = fleet_doing(8, &[("add-dark-mode", None)]);
    let snapshot = listed.snapshot().expect("loaded").clone();
    update(m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
}

#[test]
fn a_form_closed_while_its_agent_is_created_shows_it_when_nothing_else_is_done() {
    let mut m = in_the_background();
    lists_the_new_one(&mut m);
    assert_eq!(chosen(&m), Some("add-dark-mode"));
    waits(&mut m);
    assert_eq!(m.pane.session(), Some(&name("add-dark-mode")));
}

#[test]
fn a_selected_agent_is_shown_once_created_though_a_key_was_pressed_since_its_form_closed() {
    let (mut m, ticket) = submitted();
    lists_it_uncreated(&mut m);
    update(&mut m, key(KeyCode::Esc));
    update(&mut m, key(KeyCode::Char('3')));
    launched(&mut m, ticket);
    lists_the_new_one(&mut m);
    waits(&mut m);
    assert_eq!(chosen(&m), Some("add-dark-mode"));
    assert_eq!(m.pane.session(), Some(&name("add-dark-mode")));
}

fn waits(m: &mut Model) {
    let later = m.clock.after(Duration::from_secs(5));
    tick_at(m, later);
}

/// The new agent's worktree is there and its session isn't yet.
fn lists_it_uncreated(m: &mut Model) {
    let listed = fleet_with(8, &[], &[("add-dark-mode", None)]);
    let snapshot = listed.snapshot().expect("loaded").clone();
    update(m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
    waits(m);
}

#[test]
fn an_agent_whose_form_closed_by_itself_is_selected_and_keeps_its_client() {
    for listed_first in [true, false] {
        let (mut m, ticket) = submitted();
        if listed_first {
            lists_it_uncreated(&mut m);
        }
        launched(&mut m, ticket);
        assert!(m.pane.awaiting(ticket).is_some());
        lists_the_new_one(&mut m);
        assert_eq!(chosen(&m), Some("add-dark-mode"));
    }
}

#[test]
fn one_a_launch_is_already_starting_isnt_started_again() {
    let mut m = fleet(8);
    let ticket = start(&mut m);
    lists_it(&mut m, 8);
    let launch = m.ticket();
    m.launching.push((launch, name(MADE)));
    assert!(answer(&mut m, ticket, Ok(made())).is_empty());
}

#[test]
fn a_box_opened_again_while_it_starts_waits_for_it() {
    for closed in [true, false] {
        let mut m = fleet(8);
        let ticket = start(&mut m);
        update(&mut m, key(KeyCode::Esc));
        update(&mut m, key(KeyCode::Char('j')));
        update(&mut m, key(KeyCode::Char('N')));
        if closed {
            update(&mut m, key(KeyCode::Esc));
        }
        makes(&mut m, ticket, 8);
        assert!(matches!(m.overlay, Overlay::None));
        assert_eq!(chosen(&m), Some(MADE));
    }
}

#[test]
fn it_leaves_another_box_open_and_the_pane_alone_when_it_is_made() {
    let mut m = fleet(8);
    let ticket = start(&mut m);
    update(&mut m, key(KeyCode::Esc));
    update(&mut m, key(KeyCode::Char('n')));
    makes(&mut m, ticket, 8);
    assert!(matches!(m.overlay, Overlay::New(_)));
    assert_ne!(chosen(&m), Some(MADE));
    assert_ne!(m.pane.session(), Some(&name(MADE)));
}

#[test]
fn picking_a_harness_for_a_one_off_does_not_overwrite_the_configured_default() {
    let mut m = fleet(8);
    let claude: agent_core::names::HarnessId = "claude".parse().expect("id");
    let agy: agent_core::names::HarnessId = "agy".parse().expect("id");
    m.harnesses.set_default(claude.clone());
    m.harnesses.register(vec![
        Registered::named(claude.clone(), "Claude".into()),
        Registered::named(agy.clone(), "agy".into()),
    ]);
    update(&mut m, key(KeyCode::Char('N')));
    update(&mut m, key(KeyCode::Tab));
    assert!(matches!(m.overlay, Overlay::HarnessPicker(_)));
    update(&mut m, key(KeyCode::Down));
    update(&mut m, key(KeyCode::Enter));
    assert!(matches!(m.overlay, Overlay::Talk(Recipient::NoRepo)));
    assert_eq!(m.harnesses.default_id(), &claude);
    assert_eq!(m.harnesses.of_errand(&m.errand), Some(&agy));
}

#[test]
fn detecting_one_harness_closes_the_harness_picker_and_clears_the_ticket() {
    let mut m = fleet(8);
    let claude: agent_core::names::HarnessId = "claude".parse().expect("id");
    let agy: agent_core::names::HarnessId = "agy".parse().expect("id");
    m.harnesses.set_default(claude.clone());
    m.harnesses.register(vec![
        Registered::named(claude.clone(), "Claude".into()),
        Registered::named(agy, "agy".into()),
    ]);
    let ticket = m.ticket();
    m.harnesses.detecting(ticket);
    update(&mut m, key(KeyCode::Char('N')));
    update(&mut m, key(KeyCode::Tab));
    assert!(matches!(m.overlay, Overlay::HarnessPicker(_)));
    update(
        &mut m,
        Msg::HarnessesDetected {
            ticket,
            installed: vec![claude],
        },
    );
    assert_eq!(
        m.harnesses.detected(ticket, Vec::new()),
        crate::model::Receipt::Stale
    );
    assert!(matches!(m.overlay, Overlay::Talk(Recipient::NoRepo)));
}

#[test]
fn switch_harness_key_opens_picker_for_main_checkout_and_emits_switch_repo_job() {
    let mut m = fleet(8);
    let claude: agent_core::names::HarnessId = "claude".parse().expect("id");
    let agy: agent_core::names::HarnessId = "agy".parse().expect("id");
    m.harnesses.set_default(claude.clone());
    m.harnesses.register(vec![
        Registered::named(claude.clone(), "Claude".into()),
        Registered::named(agy.clone(), "agy".into()),
    ]);
    for _ in 0..20 {
        if m.selected_entry()
            .is_some_and(agent_core::model::Entry::is_main)
        {
            break;
        }
        update(&mut m, key(KeyCode::Char('j')));
    }
    let main_name = m
        .selected_entry()
        .filter(|e| e.is_main())
        .expect("main entry selected")
        .name()
        .clone();

    // Own session cannot open switch picker.
    m.own_session = Some(main_name.clone());
    update(&mut m, key(KeyCode::Char('H')));
    assert!(matches!(m.overlay, Overlay::None));
    m.own_session = None;

    // Idle main checkout opens switch picker, requests handoff estimate, and Esc closes it.
    m.activities.get_or_insert_default().insert(
        main_name.clone(),
        reported(agent_core::activity::State::Idle, 5),
    );
    let effects = update(&mut m, key(KeyCode::Char('H')));
    assert!(matches!(
        m.overlay,
        Overlay::HarnessPicker(crate::model::HarnessPicker::SwitchAgent {
            mode: agent_core::handoff::SwitchMode::Transfer,
            ..
        })
    ));
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Job(Job::EstimateHandoff { .. })))
    );
    update(&mut m, key(KeyCode::Esc));
    assert!(matches!(m.overlay, Overlay::None));
}

#[test]
fn switch_harness_model_step_toggles_mode_and_passes_model_override() {
    let mut m = fleet(8);
    let claude: agent_core::names::HarnessId = "claude".parse().expect("id");
    let agy: agent_core::names::HarnessId = "agy".parse().expect("id");
    m.harnesses.set_default(claude.clone());
    m.harnesses.register(vec![
        Registered::named(claude, "Claude".into()),
        Registered::named(agy.clone(), "agy".into()),
    ]);
    for _ in 0..20 {
        if m.selected_entry()
            .is_some_and(agent_core::model::Entry::is_main)
        {
            break;
        }
        update(&mut m, key(KeyCode::Char('j')));
    }
    let main_name = m
        .selected_entry()
        .filter(|e| e.is_main())
        .expect("main entry selected")
        .name()
        .clone();
    m.activities
        .get_or_insert_default()
        .insert(main_name, reported(agent_core::activity::State::Idle, 5));
    let effects = update(&mut m, key(KeyCode::Char('H')));
    let estimate_ticket = effects
        .iter()
        .find_map(|e| match e {
            Effect::Job(Job::EstimateHandoff { ticket, .. }) => Some(*ticket),
            _ => None,
        })
        .expect("estimate ticket");
    update(
        &mut m,
        Msg::HandoffEstimated {
            ticket: estimate_ticket,
            preview: Some(agent_core::handoff::HandoffPreview::Read {
                approx_tokens: 4_200,
                turns: 8,
                from_label: "Claude Code",
                truncated: false,
            }),
        },
    );
    update(&mut m, key(KeyCode::Tab));
    assert!(matches!(
        m.overlay,
        Overlay::HarnessPicker(crate::model::HarnessPicker::SwitchAgent {
            mode: agent_core::handoff::SwitchMode::ResumeLatest,
            ..
        })
    ));
    update(&mut m, key(KeyCode::Tab));
    update(&mut m, key(KeyCode::Down));
    // First Enter advances to the model step.
    let effects = update(&mut m, key(KeyCode::Enter));
    assert!(effects.is_empty());
    assert!(matches!(
        m.overlay,
        Overlay::HarnessPicker(crate::model::HarnessPicker::SwitchAgent {
                step: crate::model::SwitchStep::ChooseModel { ref target, .. },
                ..
        }) if *target == agy
    ));
    // Type a model override and confirm.
    for c in "sonnet-4".chars() {
        update(&mut m, key(KeyCode::Char(c)));
    }
    let effects = update(&mut m, key(KeyCode::Enter));
    assert!(matches!(
        m.overlay,
        Overlay::Planning {
            planning: crate::model::Planning::Switch(_),
            ..
        }
    ));
    assert!(effects.iter().any(|e| matches!(
        e,
        Effect::Job(Job::PlanSwitch(crate::worker::SwitchAsked { to, .. }))
            if to.harness == agy
                && to.model.as_ref().map(agent_core::names::ModelName::as_str) == Some("sonnet-4")
                && to.mode == agent_core::handoff::SwitchMode::Transfer
    )));
}
