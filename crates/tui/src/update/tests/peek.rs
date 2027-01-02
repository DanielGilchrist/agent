use super::*;

#[test]
fn v_opens_and_closes_the_peek_and_it_counts_as_the_terminal_being_visible() {
    let mut m = crate::fixtures::fleet(10);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    update(&mut m, key(KeyCode::Char('2')));
    assert!(!m.terminal_visible(), "[2] shows a document");
    update(&mut m, key(KeyCode::Char('v')));
    assert!(m.peeking());
    assert!(m.terminal_visible());
    update(&mut m, key(KeyCode::Char('v')));
    assert!(!m.peeking());
    update(&mut m, key(KeyCode::Char('v')));
    update(&mut m, key(KeyCode::Esc));
    assert!(!m.peeking());
    assert_eq!(m.panel, Panel::activity(), "Esc closed only the peek");
}

#[test]
fn keys_do_not_reach_the_terminal_while_peeking() {
    let mut m = crate::fixtures::fleet(10);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    update(&mut m, key(KeyCode::Char('v')));
    let before = selected(&m);
    for c in ['j', 'k', 'x', 'q', 'd', 'n', 'G', 'p'] {
        let effects = update(&mut m, key(KeyCode::Char(c)));
        assert!(effects.is_empty(), "{c}");
    }
    assert!(m.peeking());
    assert!(matches!(m.focus(), Focus::Nav(_)));
    assert!(matches!(m.overlay, Overlay::None));
    assert_eq!(selected(&m), before);
}

#[test]
fn t_in_the_peek_opens_the_box_and_the_peek_stays_behind_it() {
    let mut m = crate::fixtures::fleet(10);
    set_state(&mut m, "obs-layout-4", done(), 1);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    update(&mut m, key(KeyCode::Char('v')));
    update(&mut m, key(KeyCode::Char('s')));
    assert!(matches!(m.overlay, Overlay::Talk(_)));
    type_text(&mut m, "hi");
    let effects = update(&mut m, key(KeyCode::Enter));
    assert_eq!(replies(&effects), ["hi"]);
    assert!(m.peeking(), "back to the peek");
}

#[test]
fn s_in_a_peek_over_a_log_sends_without_quoting_the_entry() {
    let (mut m, who) = reading_the_story();
    update(&mut m, key(KeyCode::Char('g')));
    assert!(m.reply.is_some(), "in [0] it quotes");
    update(&mut m, key(KeyCode::Char('v')));
    assert!(m.peek.is_some(), "the peek of {who} opens");
    assert!(m.reply.is_none());
    update(&mut m, key(KeyCode::Char('s')));
    assert_eq!(talk_of(&m), Some((None, "")));
}

#[test]
fn i_and_enter_in_the_peek_enter_the_agent() {
    for code in [KeyCode::Char('i'), KeyCode::Enter] {
        let mut m = crate::fixtures::fleet(10);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        update(&mut m, key(KeyCode::Char('v')));
        let effects = update(&mut m, key(code));
        assert_eq!(checked_sessions(&m, &effects), ["obs-layout-4"], "{code:?}");
        let effects = crate::fixtures::sighted(&mut m, &[]);
        assert_eq!(
            crate::fixtures::attach_landings(&m, &effects),
            [Landing::Enter {
                from: crate::model::Seat::Agents
            }],
            "{code:?}"
        );
        assert!(!m.peeking());
    }
}

#[test]
fn e_on_a_subagent_row_opens_its_transcript_and_on_the_activity_row_the_checkout() {
    let mut m = delegating();
    update(&mut m, key(KeyCode::Char('2')));
    let effects = update(&mut m, key(KeyCode::Char('e')));
    assert!(
        matches!(effects.as_slice(), [Effect::Edit(Open::Checkout(_))]),
        "the activity row"
    );

    update(&mut m, key(KeyCode::Char('j')));
    let key_of = m.subagent_selected().expect("a subagent is selected");
    let effects = update(&mut m, key(KeyCode::Char('e')));
    assert!(edits(&effects) == 0, "not read yet");

    m.set_log(
        key_of,
        Ok(Some(agent_core::transcript::Log {
            transcript: TranscriptRef::new("/p/s/subagents/agent-a1.jsonl"),
            ..crate::log::fixtures::detail(Vec::new())
        })),
    );
    let effects = update(&mut m, key(KeyCode::Char('e')));
    assert!(
        matches!(effects.as_slice(), [Effect::Edit(Open::File { root, file })]
            if root.ends_with("obs-layout-4")
                && file == std::path::Path::new("/p/s/subagents/agent-a1.jsonl")),
    );
}
