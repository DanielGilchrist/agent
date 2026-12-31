use super::*;

#[test]
fn plus_and_underscore_switch_the_screen_mode_and_the_panels_keep_the_keys() {
    let mut m = crate::fixtures::fleet(10);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    update(&mut m, key(KeyCode::Char('3')));
    update(&mut m, key(KeyCode::Char('+')));
    assert_eq!(m.screen, Screen::Full);
    assert!(matches!(m.panel, Panel::Changes), "the focus stays");
    update(&mut m, key(KeyCode::Char('j')));
    assert_eq!(crate::fixtures::on_changes_row(&m), Some(1));
    update(&mut m, key(KeyCode::Char('_')));
    assert_eq!(m.screen, Screen::Split);
}

#[test]
fn t_opens_the_message_box_from_every_panel_whatever_the_agent_is_doing() {
    let mut m = crate::fixtures::fleet(10);
    m.set_cursor(Cursor::Entry(name("auth-refresh-2")));
    set_state(&mut m, "auth-refresh-2", working(), 1);
    for panel in [None, Some('2'), Some('3')] {
        if let Some(panel) = panel {
            update(&mut m, key(KeyCode::Char(panel)));
        }
        update(&mut m, key(KeyCode::Char('s')));
        assert!(
            matches!(&m.overlay, Overlay::Talk(Recipient::Agent(to)) if to.as_str() == "auth-refresh-2"),
            "{:?}",
            m.panel
        );
        update(&mut m, key(KeyCode::Esc));
    }
    update(&mut m, key(KeyCode::Char('z')));
    assert!(matches!(m.overlay, Overlay::None), "z is free");
}

#[test]
fn t_refuses_agents_that_report_nothing_or_are_not_running() {
    let mut m = two_live();
    m.set_cursor(Cursor::Entry(name("fix")));
    update(&mut m, key(KeyCode::Char('s')));
    assert!(matches!(m.overlay, Overlay::None));
    assert!(
        m.status
            .as_ref()
            .is_some_and(|s| s.text.contains("hasn't reported through hooks")),
        "says why"
    );
    let mut m = model(&[]);
    m.set_cursor(Cursor::Entry(name("api")));
    update(&mut m, key(KeyCode::Char('s')));
    assert!(matches!(m.overlay, Overlay::None), "exited");
}

#[test]
fn a_message_to_a_finished_agent_is_sent_now() {
    let mut m = crate::fixtures::fleet(10);
    set_state(&mut m, "auth-refresh-2", done(), 1);
    let effects = talk_to(&mut m, "auth-refresh-2", "rebase");
    assert_eq!(replies(&effects), ["rebase"]);
    assert!(matches!(m.overlay, Overlay::None));
}

#[test]
fn a_message_to_a_working_agent_is_typed_at_once() {
    let mut m = crate::fixtures::fleet(10);
    set_state(&mut m, "auth-refresh-2", working(), 1);
    let effects = talk_to(&mut m, "auth-refresh-2", "rebase");
    assert_eq!(replies(&effects), ["rebase"], "the harness queues it");
}

#[test]
fn a_message_to_a_delegating_agent_is_typed_at_once() {
    let mut m = crate::fixtures::fleet(10);
    set_state(
        &mut m,
        "auth-refresh-2",
        agent_core::activity::State::Delegating,
        1,
    );
    assert_eq!(
        replies(&talk_to(&mut m, "auth-refresh-2", "rebase")),
        ["rebase"]
    );
}

#[test]
fn a_message_to_an_asking_agent_is_refused_and_keeps_its_text_in_the_box() {
    let mut m = crate::fixtures::fleet(10);
    crate::fixtures::ask(&mut m, AGENT);
    let effects = talk_to(&mut m, AGENT, "rebase");
    assert_eq!(replies(&effects), Vec::<String>::new(), "a prompt is open");
    assert!(matches!(m.overlay, Overlay::Talk(_)), "the box stays open");
    assert_eq!(composing(&m, AGENT), Some((None, "rebase".into())));
    assert_eq!(status(&m), format!("{AGENT} is asking · attach to answer"));
}

#[test]
fn a_refused_message_is_not_sent_later_when_the_question_is_answered() {
    let mut m = crate::fixtures::fleet(10);
    crate::fixtures::ask(&mut m, AGENT);
    talk_to(&mut m, AGENT, "rebase");
    update(&mut m, key(KeyCode::Esc));
    let mut answered = reported(working(), 0);
    answered.events = 2;
    let effects = update(
        &mut m,
        Msg::Activities(HashMap::from([(name(AGENT), answered)])),
    );
    assert_eq!(replies(&effects), Vec::<String>::new());
    assert_eq!(replies(&tick(&mut m)), Vec::<String>::new());
}

#[test]
fn enter_in_the_box_again_sends_once_the_question_is_answered() {
    let mut m = crate::fixtures::fleet(10);
    crate::fixtures::ask(&mut m, AGENT);
    talk_to(&mut m, AGENT, "rebase");
    let mut answered = reported(working(), 0);
    answered.events = 2;
    update(
        &mut m,
        Msg::Activities(HashMap::from([(name(AGENT), answered)])),
    );
    assert_eq!(replies(&update(&mut m, key(KeyCode::Enter))), ["rebase"]);
    assert!(matches!(m.overlay, Overlay::None));
}

#[test]
fn a_message_goes_at_once_while_a_tool_has_just_started() {
    let mut m = crate::fixtures::fleet(10);
    let mut activity = reported(working(), 5);
    activity.state = State::Working {
        tools: vec![agent_core::activity::Tool {
            id: agent_core::activity::ToolId::new("t1"),
            name: "Bash".into(),
            target: None,
            since: m.clock.wall(),
        }],
    };
    m.activities
        .get_or_insert_default()
        .insert(name(AGENT), activity);
    assert_eq!(replies(&talk_to(&mut m, AGENT, "rebase")), ["rebase"]);
}

#[test]
fn messages_in_a_row_each_go_at_once_commands_included() {
    let mut m = crate::fixtures::fleet(10);
    set_state(&mut m, AGENT, working(), 1);
    for text in ["first", "/model", "second"] {
        assert_eq!(replies(&talk_to(&mut m, AGENT, text)), [text]);
        delivered(&mut m, AGENT);
    }
}

#[test]
fn enter_in_the_box_always_says_what_happened() {
    let mut m = crate::fixtures::fleet(10);
    set_state(&mut m, AGENT, working(), 1);
    let effects = talk_to(&mut m, AGENT, "rebase");
    worker_says(&mut m, &effects, Ok(()));
    assert_eq!(status(&m), format!("sent to {AGENT}"));
    assert_eq!(
        composing(&m, AGENT),
        None,
        "nothing is kept once it is typed"
    );

    let mut m = crate::fixtures::fleet(10);
    crate::fixtures::ask(&mut m, AGENT);
    talk_to(&mut m, AGENT, "rebase");
    assert_eq!(status(&m), format!("{AGENT} is asking · attach to answer"));

    let mut m = crate::fixtures::fleet(10);
    set_state(&mut m, AGENT, done(), 1);
    let effects = talk_to(&mut m, AGENT, "");
    assert!(effects.is_empty());
    assert!(matches!(m.overlay, Overlay::Talk(_)), "the box stays");
    assert!(status(&m).contains("type something"));
}

#[test]
fn pasted_text_lands_in_the_message_box() {
    let mut m = crate::fixtures::fleet(10);
    set_state(&mut m, AGENT, done(), 1);
    m.set_cursor(Cursor::Entry(name(AGENT)));
    update(&mut m, key(KeyCode::Char('s')));
    update(&mut m, Msg::Paste("rebase\r\nonto main".into()));
    let effects = update(&mut m, key(KeyCode::Enter));
    assert_eq!(replies(&effects), ["rebase\nonto main"]);
}

#[test]
fn a_booting_record_is_refused_within_the_quiet_time() {
    let mut m = crate::fixtures::fleet(10);
    let mut a = reported(done(), 1);
    a.session = crate::fixtures::launched(Duration::from_secs(1));
    report(&mut m, a);
    assert_eq!(
        replies(&talk_to(&mut m, AGENT, "rebase")),
        Vec::<String>::new()
    );
    assert_eq!(replies(&tick(&mut m)), Vec::<String>::new());
}

#[test]
fn a_launched_agent_shows_as_starting_until_it_reports_or_the_launch_is_given_up_on() {
    use crate::model::AgentStatus;
    use agent_core::activity::{Launched, MainEvent, Reported};
    let status_of = |m: &Model| {
        let (_, entry) = m
            .snapshot()
            .and_then(|s| s.entry(&name(AGENT)))
            .expect("listed");
        m.status(entry)
    };
    let mut m = crate::fixtures::fleet(10);
    let mut launched = Activity::next(
        None,
        Reported::main(MainEvent::Launched(Launched::Marked)),
        m.clock.wall() - Duration::from_secs(1),
    );
    launched.events = 1;
    report(&mut m, launched);
    assert!(
        matches!(status_of(&m), AgentStatus::Starting { .. }),
        "{:?}",
        status_of(&m)
    );

    let expired = m.clock.after(agent_core::activity::LAUNCH_GRACE);
    tick_at(&mut m, expired);
    assert_eq!(
        status_of(&m),
        AgentStatus::Idle,
        "a launch that reported nothing isn't working"
    );
}

#[test]
fn the_card_and_the_send_refusal_agree_on_a_session_that_just_reported_starting() {
    use crate::model::AgentStatus;
    let mut m = crate::fixtures::fleet(10);
    let mut booted = reported(State::Idle, 1);
    booted.session = crate::fixtures::booting();
    booted.heard = m.clock.wall();
    report(&mut m, booted);
    let (_, entry) = m
        .snapshot()
        .and_then(|s| s.entry(&name(AGENT)))
        .expect("listed");
    assert!(matches!(m.status(entry), AgentStatus::Starting { .. }));
    assert_eq!(
        m.hold(&name(AGENT)),
        Some(agent_core::activity::Hold::Booting)
    );

    let quiet = m.clock.after(agent_core::activity::BOOT_QUIET);
    tick_at(&mut m, quiet);
    let (_, entry) = m
        .snapshot()
        .and_then(|s| s.entry(&name(AGENT)))
        .expect("listed");
    assert_eq!(m.status(entry), AgentStatus::Idle);
    assert_eq!(m.hold(&name(AGENT)), None);
}

#[test]
fn an_agent_delegating_to_subagents_that_all_went_quiet_says_so_not_handing_back() {
    use crate::model::{AgentStatus, Doing};
    use agent_core::activity::{Launch, Subagent};
    let mut m = crate::fixtures::fleet(10);
    let mut a = reported(State::Delegating, 700);
    a.subagents.insert(
        AgentId::new("s"),
        Subagent::running(
            "general-purpose",
            None,
            Launch::Background,
            m.clock.wall() - Duration::from_secs(600),
        ),
    );
    report(&mut m, a);
    let (_, entry) = m
        .snapshot()
        .and_then(|s| s.entry(&name(AGENT)))
        .expect("listed");
    let AgentStatus::Working { doing, .. } = m.status(entry) else {
        panic!("working");
    };
    assert!(matches!(doing, Doing::Lost(n) if n.get() == 1), "{doing:?}");
}

#[test]
fn a_failed_send_keeps_the_text_for_the_next_s_and_says_why_as_an_error() {
    let mut m = crate::fixtures::fleet(10);
    set_state(&mut m, AGENT, done(), 1);
    let effects = talk_to(&mut m, AGENT, "rebase onto main");
    worker_says(
        &mut m,
        &effects,
        Err(SendError::Failed(Cause::message("no pty".into()))),
    );
    assert!(
        matches!(m.overlay, Overlay::None),
        "nothing reopens on its own"
    );
    assert_eq!(
        composing(&m, AGENT),
        Some((None, "rebase onto main".into()))
    );
    let said = m.status.as_ref().expect("a status");
    assert_eq!(said.kind, StatusKind::Error);
    assert!(said.text.contains("no pty") && said.text.contains("s to edit"));
    update(&mut m, key(KeyCode::Char('s')));
    assert_eq!(talk_of(&m), Some((None, "rebase onto main")));
}

#[test]
fn a_refusal_from_the_worker_opens_nothing_and_is_an_info_not_an_error() {
    let mut m = crate::fixtures::fleet(10);
    set_state(&mut m, AGENT, done(), 1);
    let effects = talk_to(&mut m, AGENT, "rebase");
    assert!(matches!(m.overlay, Overlay::None));
    worker_says(&mut m, &effects, Err(SendError::Held(Hold::Asking)));
    assert!(matches!(m.overlay, Overlay::None));
    let said = m.status.as_ref().expect("a status");
    assert_eq!(said.kind, StatusKind::Info);
    assert_eq!(
        said.text,
        format!("{AGENT} is asking · not sent, s to edit")
    );
    assert_eq!(composing(&m, AGENT), Some((None, "rebase".into())));
}

#[test]
fn a_refusal_while_another_overlay_is_open_leaves_it_and_keeps_the_text_for_the_next_s() {
    let mut m = crate::fixtures::fleet(10);
    set_state(&mut m, AGENT, done(), 1);
    let effects = talk_to(&mut m, AGENT, "rebase");
    m.overlay = Overlay::Help(HelpState::default());
    worker_says(&mut m, &effects, Err(SendError::Held(Hold::Asking)));
    assert!(matches!(m.overlay, Overlay::Help(_)), "left alone");
    update(&mut m, key(KeyCode::Esc));
    m.set_cursor(Cursor::Entry(name(AGENT)));
    update(&mut m, key(KeyCode::Char('s')));
    assert_eq!(talk_of(&m), Some((None, "rebase")));
}

#[test]
fn s_while_a_message_is_with_the_worker_shows_it_sending_and_a_stale_answer_is_ignored() {
    let mut m = crate::fixtures::fleet(10);
    set_state(&mut m, AGENT, working(), 1);
    let first = talk_to(&mut m, AGENT, "one");
    update(&mut m, key(KeyCode::Char('s')));
    assert!(
        matches!(m.overlay, Overlay::Talk(_)),
        "the box shows it sending"
    );
    update(&mut m, key(KeyCode::Char('x')));
    assert!(
        matches!(m.tracked(&name(AGENT)).and_then(|t| t.compose.as_ref()), Some(Compose::Sending { content, .. }) if content.text().as_str() == "one"),
        "typing changes nothing while it is with the worker"
    );

    let other = m.ticket();
    update(
        &mut m,
        Msg::Sent {
            to: name(AGENT),
            ticket: other,
            result: Err(SendError::Held(Hold::Asking)),
        },
    );
    assert!(matches!(
        m.tracked(&name(AGENT)).and_then(|t| t.compose.as_ref()),
        Some(Compose::Sending { .. })
    ));
    worker_says(&mut m, &first, Ok(()));
    update(&mut m, key(KeyCode::Esc));

    assert_eq!(replies(&talk_to(&mut m, AGENT, "two")), ["two"]);
}

#[test]
fn ctrl_u_cannot_cancel_a_message_that_may_still_be_typed_and_its_answer_closes_the_box() {
    let mut m = crate::fixtures::fleet(10);
    set_state(&mut m, AGENT, working(), 1);
    m.track(&name(AGENT)).draft = vec![drafted("a.rs", "+x")];
    let effects = talk_to(&mut m, AGENT, "one");
    update(&mut m, key(KeyCode::Char('s')));
    update(&mut m, key_with(KeyCode::Char('u'), KeyModifiers::CONTROL));
    assert_eq!(status(&m), "sending · can't cancel");
    assert!(matches!(m.overlay, Overlay::Talk(_)), "still showing it");
    assert!(matches!(
        m.tracked(&name(AGENT)).and_then(|t| t.compose.as_ref()),
        Some(Compose::Sending { comments, .. }) if comments.len() == 1
    ));
    worker_says(&mut m, &effects, Ok(()));
    assert!(matches!(m.overlay, Overlay::None), "it was typed");
    assert_eq!(m.drafted(), 0);
}

#[test]
fn alt_enter_ctrl_j_and_shift_enter_add_a_line_and_plain_enter_sends() {
    for (code, modifiers) in [
        (KeyCode::Enter, KeyModifiers::ALT),
        (KeyCode::Char('j'), KeyModifiers::CONTROL),
        (KeyCode::Enter, KeyModifiers::SHIFT),
    ] {
        let mut m = crate::fixtures::fleet(10);
        open_box(&mut m);
        type_text(&mut m, "one");
        assert!(
            update(&mut m, key_with(code, modifiers)).is_empty(),
            "{code:?}"
        );
        type_text(&mut m, "two");
        assert_eq!(
            talk_of(&m),
            Some((None, "one\ntwo")),
            "{code:?} {modifiers:?}"
        );
        assert!(matches!(m.overlay, Overlay::Talk(_)), "still writing");
        let sent = update(&mut m, key(KeyCode::Enter));
        assert_eq!(replies(&sent), ["one\ntwo"], "{code:?} {modifiers:?}");
    }
}

#[test]
fn a_message_of_several_lines_is_sent_with_its_newlines() {
    let mut m = crate::fixtures::fleet(10);
    open_box(&mut m);
    update(&mut m, Msg::Paste("a\r\nb\rc".into()));
    update(&mut m, key_with(KeyCode::Enter, KeyModifiers::ALT));
    type_text(&mut m, "d");
    assert_eq!(
        replies(&update(&mut m, key(KeyCode::Enter))),
        ["a\nb\nc\nd"]
    );
}

#[test]
fn the_caret_moves_through_the_message_and_typing_and_backspace_act_at_it() {
    let mut m = crate::fixtures::fleet(10);
    open_box(&mut m);
    type_text(&mut m, "ac");
    update(&mut m, key(KeyCode::Left));
    type_text(&mut m, "b");
    assert_eq!(talk_of(&m), Some((None, "abc")));
    update(&mut m, key(KeyCode::Right));
    update(&mut m, key(KeyCode::Right));
    update(&mut m, key(KeyCode::Left));
    update(&mut m, key(KeyCode::Backspace));
    assert_eq!(talk_of(&m), Some((None, "ac")));
    update(&mut m, Msg::Paste("X\nY".into()));
    assert_eq!(talk_of(&m), Some((None, "aX\nYc")));
}

#[test]
fn backspace_at_the_start_of_a_line_joins_it_to_the_one_above() {
    let mut m = crate::fixtures::fleet(10);
    open_box(&mut m);
    type_text(&mut m, "one");
    update(&mut m, key_with(KeyCode::Enter, KeyModifiers::ALT));
    type_text(&mut m, "two");
    for _ in 0..3 {
        update(&mut m, key(KeyCode::Left));
    }
    update(&mut m, key(KeyCode::Backspace));
    assert_eq!(talk_of(&m), Some((None, "onetwo")));
}

#[test]
fn up_and_down_move_the_caret_between_wrapped_rows_of_the_box() {
    let mut m = crate::fixtures::fleet(10);
    m.size = ratatui::layout::Rect::new(0, 0, 40, 30);
    open_box(&mut m);
    assert_eq!(
        crate::view::talk_room(m.size).map(|room| room.columns),
        crate::typed::Columns::new(30)
    );
    let first = "a".repeat(29);
    type_text(&mut m, &format!("{first} bcd"));
    update(&mut m, key(KeyCode::Up));
    type_text(&mut m, "X");
    assert_eq!(
        talk_of(&m),
        Some((None, format!("aaaX{} bcd", &first[3..]).as_str()))
    );
    update(&mut m, key(KeyCode::Down));
    type_text(&mut m, "Y");
    assert_eq!(
        talk_of(&m),
        Some((None, format!("aaaX{} bcdY", &first[3..]).as_str()))
    );
}

#[test]
fn up_inside_the_rows_in_view_moves_the_caret_and_scrolls_only_at_the_edge() {
    let mut m = crate::fixtures::fleet(10);
    m.size = ratatui::layout::Rect::new(0, 0, 100, 24);
    open_box(&mut m);
    let lines: Vec<String> = (1..=20).map(|n| n.to_string()).collect();
    update(&mut m, Msg::Paste(lines.join("\n")));
    let top = |m: &Model| match m.tracked(&name(AGENT)).and_then(|t| t.compose.as_ref()) {
        Some(Compose::Editing(content)) => content.text().top(),
        _ => panic!("the box is open"),
    };
    assert_eq!(top(&m), 8, "twelve rows end at the caret's row");
    for _ in 0..11 {
        update(&mut m, key(KeyCode::Up));
    }
    assert_eq!(top(&m), 8, "the caret moved inside the rows in view");
    update(&mut m, key(KeyCode::Up));
    assert_eq!(top(&m), 7, "it scrolled when the caret left them");
}

#[test]
fn home_end_delete_and_word_keys_edit_the_line_at_the_caret() {
    let mut m = crate::fixtures::fleet(10);
    open_box(&mut m);
    type_text(&mut m, "one two three");
    update(&mut m, key_with(KeyCode::Char('w'), KeyModifiers::CONTROL));
    assert_eq!(talk_of(&m), Some((None, "one two ")));
    update(&mut m, key_with(KeyCode::Backspace, KeyModifiers::ALT));
    assert_eq!(talk_of(&m), Some((None, "one ")));
    update(&mut m, key_with(KeyCode::Backspace, KeyModifiers::CONTROL));
    assert_eq!(talk_of(&m), Some((None, "")));
    type_text(&mut m, "abc");
    update(&mut m, key(KeyCode::Home));
    update(&mut m, key(KeyCode::Delete));
    assert_eq!(talk_of(&m), Some((None, "bc")));
    update(&mut m, key(KeyCode::End));
    type_text(&mut m, "d");
    update(&mut m, key_with(KeyCode::Char('a'), KeyModifiers::CONTROL));
    type_text(&mut m, "^");
    update(&mut m, key(KeyCode::End));
    type_text(&mut m, "$");
    assert_eq!(talk_of(&m), Some((None, "^bcd$")));
}

#[test]
fn a_box_with_no_room_yet_still_takes_text_and_ignores_the_row_keys() {
    let mut m = crate::fixtures::fleet(10);
    open_box(&mut m);
    m.size = ratatui::layout::Rect::default();
    type_text(&mut m, "ab");
    update(&mut m, key(KeyCode::Up));
    update(&mut m, key(KeyCode::Down));
    type_text(&mut m, "c");
    assert_eq!(talk_of(&m), Some((None, "abc")));
}

#[test]
fn the_comment_box_edits_at_the_caret_with_the_same_keys() {
    let mut m = crate::fixtures::fleet(10);
    m.overlay = Overlay::Comment(CommentDraft {
        to: name(AGENT),
        lines: Vec::new(),
        text: Message::default(),
        rev: None,
    });
    for c in "ad".chars() {
        update(&mut m, key(KeyCode::Char(c)));
    }
    update(&mut m, key(KeyCode::Left));
    update(&mut m, key(KeyCode::Char('b')));
    update(&mut m, key(KeyCode::Char('c')));
    update(&mut m, key(KeyCode::Right));
    update(&mut m, key_with(KeyCode::Backspace, KeyModifiers::CONTROL));
    assert!(
        matches!(&m.overlay, Overlay::Comment(CommentDraft { text, .. }) if text.as_str() == ""),
    );
}

#[test]
fn ctrl_u_clears_the_whole_multi_line_message() {
    let mut m = crate::fixtures::fleet(10);
    open_box(&mut m);
    type_text(&mut m, "one");
    update(&mut m, key_with(KeyCode::Enter, KeyModifiers::ALT));
    update(&mut m, key_with(KeyCode::Char('u'), KeyModifiers::CONTROL));
    assert_eq!(talk_of(&m), Some((None, "")));
}

#[test]
fn quitting_asks_about_a_message_being_written_or_sent_not_about_an_empty_box() {
    let mut m = crate::fixtures::fleet(10);
    set_state(&mut m, AGENT, working(), 1);
    m.set_cursor(Cursor::Entry(name(AGENT)));
    update(&mut m, key(KeyCode::Char('s')));
    update(&mut m, key(KeyCode::Esc));
    assert!(matches!(
        update(&mut m, key(KeyCode::Char('q'))).as_slice(),
        [Effect::Quit]
    ));
    talk_to(&mut m, AGENT, "one");
    update(&mut m, key(KeyCode::Char('q')));
    assert!(matches!(
        m.overlay,
        Overlay::Confirm(Confirm::Quit(Unsent {
            comments: 0,
            messages: 1,
            restarts: 0
        }))
    ));
    update(&mut m, key(KeyCode::Esc));
    delivered(&mut m, AGENT);
    m.set_cursor(Cursor::Entry(name(AGENT)));
    update(&mut m, key(KeyCode::Char('s')));
    type_text(&mut m, "half");
    update(&mut m, key(KeyCode::Esc));
    update(&mut m, key(KeyCode::Char('q')));
    assert!(matches!(
        m.overlay,
        Overlay::Confirm(Confirm::Quit(Unsent { messages: 1, .. }))
    ));
}

#[test]
fn an_agent_that_goes_takes_its_box_and_says_what_it_dropped_without_a_phantom_record() {
    let mut m = crate::fixtures::fleet(10);
    let gone = name("removed-agent");
    m.track(&gone).compose = Some(Compose::Editing(Content::Written {
        quote: None,
        text: "unsent".into(),
    }));
    m.overlay = Overlay::Talk(Recipient::Agent(gone.clone()));
    m.track(&gone).listed();
    forget_gone(&mut m);
    assert!(matches!(m.overlay, Overlay::None));
    assert!(m.tracked(&gone).is_none());
    assert_eq!(
        status(&m),
        "removed-agent is gone · dropped the message for it"
    );

    update(&mut m, Msg::Paste("late".into()));
    m.overlay = Overlay::Talk(Recipient::Agent(gone.clone()));
    update(&mut m, key(KeyCode::Char('x')));
    update(&mut m, Msg::Paste("late".into()));
    assert!(m.tracked(&gone).is_none(), "no record is made for it");
}

#[test]
fn esc_keeps_what_was_typed_for_the_next_s_and_ctrl_u_clears_it() {
    let mut m = crate::fixtures::fleet(10);
    set_state(&mut m, AGENT, working(), 1);
    m.set_cursor(Cursor::Entry(name(AGENT)));
    update(&mut m, key(KeyCode::Char('s')));
    type_text(&mut m, "half a thou");
    update(&mut m, key(KeyCode::Esc));
    assert!(matches!(m.overlay, Overlay::None));
    update(&mut m, key(KeyCode::Char('s')));
    assert_eq!(talk_of(&m), Some((None, "half a thou")));
    update(&mut m, key_with(KeyCode::Char('u'), KeyModifiers::CONTROL));
    assert_eq!(talk_of(&m), Some((None, "")));
    update(&mut m, key(KeyCode::Esc));
    assert_eq!(
        composing(&m, AGENT),
        None,
        "an empty box leaves nothing behind"
    );
}

#[test]
fn a_review_of_a_crlf_file_is_sent_clean_and_a_control_character_gets_its_own_message() {
    let mut m = crate::fixtures::fleet(10);
    let agent = "auth-refresh-2";
    set_state(&mut m, agent, done(), 1);
    m.track(&name(agent)).draft = vec![drafted("a.rs", "+let x = 1;\r")];
    let effects = talk_to(&mut m, agent, "");
    assert_eq!(replies(&effects).len(), 1);
    assert!(!replies(&effects)[0].contains('\r'));

    talk_to(&mut m, "obs-layout-4", "a\x1b[201~b");
    assert!(matches!(m.overlay, Overlay::Talk(_)));
    assert!(
        m.status
            .as_ref()
            .is_some_and(|s| s.text.contains("control character")),
        "{:?}",
        m.status.as_ref().map(|s| &s.text)
    );
    update(&mut m, key_with(KeyCode::Char('u'), KeyModifiers::CONTROL));
    update(&mut m, key(KeyCode::Esc));
    talk_to(&mut m, "obs-layout-4", "  ");
    assert!(
        m.status
            .as_ref()
            .is_some_and(|s| s.text.contains("type something first"))
    );
}

#[test]
fn a_dismissed_empty_comment_leaves_no_draft_behind() {
    let mut m = crate::fixtures::fleet(10);
    let agent = name("auth-refresh-2");
    let line = crate::fixtures::line_info("a.rs", "+x", 1);
    add_comment(&mut m, &agent, &[line], "", None);
    assert_eq!(m.drafted(), 0);
}

#[test]
fn a_comment_with_a_control_character_is_refused_and_keeps_its_box() {
    let mut m = crate::fixtures::fleet(10);
    let agent = name("auth-refresh-2");
    let line = crate::fixtures::line_info("a.rs", "+x", 1);
    add_comment(
        &mut m,
        &agent,
        &[line],
        "a\x1bb",
        Some(crate::review::Rev::Commit(sha("abc1234"))),
    );
    assert_eq!(m.drafted(), 0);
    assert!(
        matches!(&m.overlay, Overlay::Comment(CommentDraft { text, rev, .. })
            if text.as_str() == "a\x1bb" && *rev == Some(crate::review::Rev::Commit(sha("abc1234")))),
        "the box stays with its commit"
    );
    assert!(
        m.status
            .as_ref()
            .is_some_and(|s| s.text.contains("control character"))
    );
}
