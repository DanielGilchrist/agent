use super::*;

fn with_log(m: &mut Model, finished: bool) -> (SessionName, AgentId) {
    use crate::log::fixtures::{bash, detail, said};
    use agent_core::transcript::{CallState, Summary};
    let (name, id) = m.subagent_selected().expect("a subagent is selected");
    let ok = || CallState::Done {
        summary: Summary::NoOutput,
        took: None,
    };
    let mut d = detail(vec![
        said("one"),
        bash("ls", ok()),
        said("two"),
        bash("pwd", ok()),
    ]);
    if finished {
        d.outcome = agent_core::transcript::Outcome::Finished { report: None };
    }
    m.set_log((name.clone(), id.clone()), Ok(Some(d)));
    (name, id)
}

/// [0] focused on the log of the delegating agent's first subagent.
fn reading_a_subagent(finished: bool) -> (Model, (SessionName, AgentId)) {
    let mut m = delegating();
    update(&mut m, key(KeyCode::Char('2')));
    update(&mut m, key(KeyCode::Char('j')));
    let subagent = with_log(&mut m, finished);
    update(&mut m, key(KeyCode::Char('0')));
    (m, subagent)
}

#[test]
fn the_log_cursor_moves_by_entry_folds_and_opens_the_transcript_at_it() {
    let mut m = delegating();
    update(&mut m, key(KeyCode::Char('2')));
    update(&mut m, key(KeyCode::Char('j')));
    let key_ = with_log(&mut m, true);
    update(&mut m, key(KeyCode::Char('0')));
    let nav = |m: &Model| {
        m.watched(&key_)
            .map(|w| w.watch.nav.clone())
            .unwrap_or_default()
    };

    update(&mut m, key(KeyCode::Char('j')));
    assert_eq!(
        nav(&m).cursor,
        Some(EntryKey::Log(0)),
        "a finished log starts at the prompt, so one step is its first entry"
    );
    update(&mut m, key(KeyCode::Char('j')));
    update(&mut m, key(KeyCode::Enter));
    assert!(nav(&m).is_open(&EntryKey::Log(1)));
    update(&mut m, key(KeyCode::Enter));
    assert!(!nav(&m).is_open(&EntryKey::Log(1)));
    update(&mut m, key(KeyCode::Char('=')));
    assert!(nav(&m).is_open(&EntryKey::Log(3)));
    update(&mut m, key(KeyCode::Char('-')));
    assert!(!nav(&m).is_open(&EntryKey::Log(3)));
    update(&mut m, key(KeyCode::Char('G')));
    assert_eq!(nav(&m).cursor, Some(EntryKey::Log(3)));
    update(&mut m, key(KeyCode::Char('j')));
    assert_eq!(
        nav(&m).cursor,
        Some(EntryKey::Log(3)),
        "stops at the last entry"
    );
    update(&mut m, key(KeyCode::Char('g')));
    assert_eq!(nav(&m).cursor, Some(EntryKey::Prompt));

    update(&mut m, key(KeyCode::Char('j')));
    update(&mut m, key(KeyCode::Char('j')));
    let effects = update(&mut m, key(KeyCode::Char('e')));
    assert!(
        matches!(effects.as_slice(), [Effect::Edit(Open::Transcript { text, line, .. })]
            if text.lines().nth(line.get() - 1) == Some("### Bash ls")),
        "e opens the rendered transcript at the cursor's entry"
    );
    update(&mut m, key(KeyCode::Esc));
    assert!(matches!(m.panel, Panel::Agent { .. }));
}

#[test]
fn a_running_log_follows_on_its_last_entry_and_pauses_when_the_cursor_moves_up() {
    let (mut m, _) = reading_a_subagent(false);
    update(&mut m, key(KeyCode::Char('k')));
    assert!(m.docs.paused() || !m.docs.following());
    update(&mut m, key(KeyCode::Char('G')));
    update(&mut m, key(KeyCode::Char('j')));
    assert_eq!(
        m.agents
            .values()
            .flat_map(|t| t.subagents.values())
            .next()
            .and_then(|w| w.watch.nav.cursor.clone()),
        Some(EntryKey::Log(3))
    );
}

#[test]
fn comments_on_diff_lines_make_a_draft_that_s_sends_as_one_review() {
    use crate::review::Comment;
    let mut m = delegating();
    let name = m.selected_entry().expect("selected").name().clone();
    let line = |text: &str, new: usize| crate::fixtures::line_info("a.rs", text, new);
    let lines = vec![line("+let x = 3;", 4)];
    add_comment(&mut m, &name, &lines, "Use the limit.", None);
    add_comment(&mut m, &name, &[line("+more", 9)], "Why?", None);
    assert_eq!(m.draft(&name).len(), 2);

    add_comment(&mut m, &name, &lines, "Use the configured limit.", None);
    assert_eq!(
        m.draft(&name).len(),
        2,
        "the same line replaces its comment"
    );
    assert_eq!(m.draft(&name)[0].text, "Use the configured limit.");

    add_comment(&mut m, &name, &[line("+more", 9)], "", None);
    assert_eq!(
        m.draft(&name).len(),
        1,
        "empty text on a commented line deletes it"
    );

    update(&mut m, key(KeyCode::Char('s')));
    assert!(matches!(m.overlay, Overlay::Talk(_)));
    update(&mut m, key(KeyCode::Char('o')));
    let effects = update(&mut m, key(KeyCode::Enter));
    assert!(m.drafted() == 0, "the draft clears once it is typed");
    let sent = &replies(&effects)[0];
    assert!(sent.starts_with("Review comments."), "{sent}");
    assert!(
        sent.contains("\n\no\n\na.rs:4\n> +let x = 3;\nUse the configured limit."),
        "{sent}"
    );
    let _ = Comment::on(&[&line("+x", 1)], None, "");
}

#[test]
fn y_in_a_subagent_log_copies_the_entry_under_the_cursor() {
    let (mut m, _) = reading_a_subagent(true);
    update(&mut m, key(KeyCode::Char('j')));
    let effects = update(&mut m, key(KeyCode::Char('y')));
    assert!(matches!(effects.as_slice(), [Effect::Copy(text)] if text == "one"));
}

#[test]
fn y_on_the_activity_copies_the_agents_message() {
    let mut m = crate::fixtures::fleet(10);
    m.set_cursor(Cursor::Entry(name("auth-refresh-2")));
    update(&mut m, key(KeyCode::Char('2')));
    update(&mut m, key(KeyCode::Char('0')));
    let effects = update(&mut m, key(KeyCode::Char('y')));
    assert!(
        matches!(effects.as_slice(), [Effect::Copy(text)] if text.contains("token refresh")),
        "the message is copied"
    );
}

fn activity_reads(effects: Vec<Effect>) -> Vec<String> {
    effects
        .into_iter()
        .filter_map(|e| match e {
            Effect::ReadActivity { name, workdir } => Some(format!("{name} {}", workdir.display())),
            _ => None,
        })
        .collect()
}

#[test]
fn the_activity_is_asked_for_through_an_effect_only_while_it_is_shown_and_when_it_may_have_moved() {
    let mut m = at_work();
    assert!(
        activity_reads(tick(&mut m)).is_empty(),
        "[0] shows the terminal, which needs no transcript"
    );

    update(&mut m, key(KeyCode::Char('2')));
    assert_eq!(
        activity_reads(tick(&mut m)),
        ["payroll-fix-3 /w/helpcentre0/payroll-fix-3"],
        "the agent and its checkout, for the worker"
    );
    assert!(activity_reads(tick(&mut m)).is_empty(), "once");

    let again = |m: &mut Model, back: Duration| {
        m.track(&name("payroll-fix-3"))
            .activity_view
            .watch
            .read
            .as_mut()
            .expect("read")
            .at -= back;
        activity_reads(tick(m)).len()
    };
    assert_eq!(again(&mut m, LOG_REFRESH), 0, "nothing was reported");
    assert_eq!(
        again(&mut m, LOG_SLOW_REFRESH),
        1,
        "a working agent's transcript is read again whatever its hooks say"
    );

    m.activities
        .as_mut()
        .and_then(|a| a.get_mut(&name("payroll-fix-3")))
        .expect("reports")
        .events += 1;
    assert_eq!(again(&mut m, LOG_REFRESH), 1, "soon after it reports");
    assert_eq!(
        activity_reads(tick(&mut m)).len() + again(&mut m, Duration::ZERO),
        0,
        "not before the interval"
    );
}

#[test]
fn a_finished_activity_is_read_again_only_when_its_agent_reports_something() {
    let mut m = crate::fixtures::fleet(10);
    m.set_cursor(Cursor::Entry(name("auth-refresh-2")));
    update(&mut m, key(KeyCode::Char('2')));
    assert_eq!(activity_reads(tick(&mut m)).len(), 1);
    let who = name("auth-refresh-2");
    m.track(&who)
        .activity_view
        .watch
        .read
        .as_mut()
        .expect("read")
        .at -= LOG_SLOW_REFRESH * 3;
    assert!(
        activity_reads(tick(&mut m)).is_empty(),
        "its transcript can still grow, but only a report says so"
    );
}

#[test]
fn an_answer_replaces_the_activity_and_a_new_activity_starts_the_cursor_over() {
    let mut m = at_work();
    let who = name("payroll-fix-3");
    let detail = |mark: &str| {
        let mut detail = crate::log::fixtures::activity_of(vec![crate::log::fixtures::said("one")]);
        detail.mark = Some(agent_core::transcript::ActivityMark::new(mark));
        detail
    };
    update(
        &mut m,
        Msg::Activity {
            name: who.clone(),
            detail: Ok(Some(detail("p1"))),
        },
    );
    m.track(&who).activity_view.watch.nav.cursor = Some(EntryKey::Log(1));
    update(
        &mut m,
        Msg::Activity {
            name: who.clone(),
            detail: Ok(Some(detail("p1"))),
        },
    );
    assert_eq!(
        m.track(&who).activity_view.watch.nav.cursor,
        Some(EntryKey::Log(1)),
        "the same activity, grown"
    );
    update(
        &mut m,
        Msg::Activity {
            name: who.clone(),
            detail: Ok(Some(detail("p2"))),
        },
    );
    assert_eq!(
        m.track(&who).activity_view.watch.nav.cursor,
        None,
        "a new prompt"
    );
    update(
        &mut m,
        Msg::Activity {
            name: who.clone(),
            detail: Err(Cause::message("denied".into())),
        },
    );
    assert!(m.activity_detail(&who).is_none());
    update(
        &mut m,
        Msg::Activity {
            name: name("nobody"),
            detail: Ok(None),
        },
    );
    assert!(
        m.tracked(&name("nobody")).is_none(),
        "an unknown agent is dropped"
    );
}

#[test]
fn the_activity_log_has_the_entry_cursor_folds_follow_and_copy_a_subagent_log_has() {
    let mut m = at_work();
    let who = reading(&mut m, crate::log::fixtures::activity_of(story()));
    let nav = |m: &Model| {
        m.nav(&LogKey::Activity(who.clone()))
            .cloned()
            .unwrap_or_default()
    };

    update(&mut m, key(KeyCode::Char('k')));
    assert_eq!(
        nav(&m).cursor,
        Some(EntryKey::Log(4)),
        "a working activity starts on its last entry: prompt, two folded phases, then three said and one call"
    );
    let paused = !m.docs.following();
    assert!(paused, "up pauses the follow");
    update(&mut m, key(KeyCode::Char('g')));
    assert_eq!(nav(&m).cursor, Some(EntryKey::Prompt));
    update(&mut m, key(KeyCode::Char('j')));
    update(&mut m, key(KeyCode::Enter));
    assert!(
        nav(&m).is_open(&EntryKey::Log(0)),
        "⏎ opens the folded phase"
    );
    update(&mut m, key(KeyCode::Enter));
    assert!(!nav(&m).is_open(&EntryKey::Log(0)));
    update(&mut m, key(KeyCode::Char('=')));
    assert!(nav(&m).is_open(&EntryKey::Log(2)));
    update(&mut m, key(KeyCode::Char('-')));
    assert!(!nav(&m).is_open(&EntryKey::Log(2)));
    update(&mut m, key(KeyCode::Char('G')));
    update(&mut m, key(KeyCode::Char('j')));
    assert_eq!(
        nav(&m).cursor,
        Some(EntryKey::Log(5)),
        "stops at the last entry"
    );

    update(&mut m, key(KeyCode::Char('g')));
    update(&mut m, key(KeyCode::Char('j')));
    let effects = update(&mut m, key(KeyCode::Char('y')));
    assert!(
        matches!(effects.as_slice(), [Effect::Copy(text)] if text.contains("input")),
        "y copies the phase's entry"
    );
}

fn cursor_of(m: &Model, key: &LogKey) -> Option<EntryKey> {
    m.nav(key).and_then(|nav| nav.cursor.clone())
}

/// The cursor after each of `keys`.
fn after_each(m: &mut Model, log: &LogKey, keys: &str) -> Vec<Option<EntryKey>> {
    keys.chars()
        .map(|c| {
            update(m, key(KeyCode::Char(c)));
            cursor_of(m, log)
        })
        .collect()
}

#[test]
fn brackets_move_the_activity_cursor_to_the_first_entry_of_the_previous_or_next_phase() {
    let (mut m, who) = reading_the_story();
    let log = LogKey::Activity(who);
    update(&mut m, key(KeyCode::Char('g')));
    assert_eq!(
        after_each(&mut m, &log, "]]]]"),
        [
            Some(EntryKey::Log(0)),
            Some(EntryKey::Log(2)),
            Some(EntryKey::Log(4)),
            Some(EntryKey::Log(4)),
        ],
        "two folded phases, then the open one from its first message, and the end stays put"
    );
    update(&mut m, key(KeyCode::Char('G')));
    assert_eq!(cursor_of(&m, &log), Some(EntryKey::Log(5)));
    assert_eq!(
        after_each(&mut m, &log, "[[[["),
        [
            Some(EntryKey::Log(4)),
            Some(EntryKey::Log(2)),
            Some(EntryKey::Log(0)),
            Some(EntryKey::Log(0)),
        ],
        "back from inside a phase goes to its start, and the first phase stays put"
    );
    update(&mut m, key(KeyCode::Char('g')));
    assert_eq!(after_each(&mut m, &log, "["), [Some(EntryKey::Prompt)]);
}

#[test]
fn brackets_on_a_running_log_start_from_its_end_when_the_cursor_was_never_moved() {
    let (mut m, who) = reading_the_story();
    let log = LogKey::Activity(who);
    assert_eq!(cursor_of(&m, &log), None);
    assert_eq!(after_each(&mut m, &log, "]"), [None], "already at the end");
    assert_eq!(
        after_each(&mut m, &log, "["),
        [Some(EntryKey::Log(4))],
        "the end is inside the open phase, so back goes to its start"
    );
}

#[test]
fn jumping_to_a_phase_that_is_the_last_entry_of_a_running_log_scrolls_to_its_end() {
    use crate::log::fixtures::{activity_of, bash, said};
    use agent_core::transcript::{CallState, Summary};
    let mut m = at_work();
    let who = name("payroll-fix-3");
    let ok = CallState::Done {
        summary: Summary::NoOutput,
        took: None,
    };
    m.set_activity(
        &who,
        Ok(Some(activity_of(vec![
            said("one"),
            bash("ls", ok),
            said("two"),
        ]))),
    );
    update(&mut m, key(KeyCode::Char('2')));
    update(&mut m, key(KeyCode::Char('0')));
    update(&mut m, key(KeyCode::Char('g')));
    update(&mut m, key(KeyCode::Char(']')));
    assert_ne!(m.docs.scroll, usize::MAX, "not on the last entry yet");
    update(&mut m, key(KeyCode::Char(']')));
    assert_eq!(
        cursor_of(&m, &LogKey::Activity(who)),
        Some(EntryKey::Log(2))
    );
    assert_eq!(
        m.docs.scroll,
        usize::MAX,
        "scrolled to the end, which follows it"
    );
}

#[test]
fn brackets_move_a_subagent_logs_cursor_between_its_messages() {
    let (mut m, subagent) = reading_a_subagent(true);
    let subagent = LogKey::Subagent(subagent);
    update(&mut m, key(KeyCode::Char('g')));
    assert_eq!(
        after_each(&mut m, &subagent, "]]]["),
        [
            Some(EntryKey::Log(0)),
            Some(EntryKey::Log(2)),
            Some(EntryKey::Log(2)),
            Some(EntryKey::Log(0)),
        ]
    );
}

#[test]
fn a_running_activity_with_nothing_in_it_ignores_the_entry_keys_instead_of_panicking() {
    let mut m = at_work();
    let mut empty = crate::log::fixtures::activity_of(Vec::new());
    empty.log.prompt = None;
    reading(&mut m, empty);
    for c in ['j', ']', 'y', 's'] {
        update(&mut m, key(KeyCode::Char(c)));
    }
    assert!(m.hover().is_some(), "still alive");
}

#[test]
fn s_on_an_activity_entry_opens_the_box_quoting_it_and_elsewhere_opens_it_without() {
    let (mut m, _) = reading_the_story();
    update(&mut m, key(KeyCode::Esc));
    update(&mut m, key(KeyCode::Char('s')));
    assert_eq!(
        talk_of(&m),
        Some((None, "")),
        "from the list, nothing is quoted"
    );
    update(&mut m, key(KeyCode::Esc));
    update(&mut m, key(KeyCode::Char('0')));

    update(&mut m, key(KeyCode::Char('g')));
    update(&mut m, key(KeyCode::Char('s')));
    assert_eq!(
        talk_of(&m),
        Some((Some("Fix the statusline."), "")),
        "the prompt"
    );
    update(&mut m, key(KeyCode::Esc));

    update(&mut m, key(KeyCode::Char(']')));
    update(&mut m, key(KeyCode::Char('s')));
    assert_eq!(
        talk_of(&m),
        Some((Some("one"), "")),
        "a folded phase quotes what it said"
    );
    update(&mut m, key(KeyCode::Esc));

    update(&mut m, key(KeyCode::Char('G')));
    update(&mut m, key(KeyCode::Char('s')));
    assert_eq!(
        talk_of(&m),
        Some((Some("Bash cargo test"), "")),
        "a call quotes its summary"
    );
}

#[test]
fn s_on_a_subagent_log_entry_quotes_it_naming_the_subagent_without_control_characters() {
    let mut m = delegating();
    update(&mut m, key(KeyCode::Char('2')));
    update(&mut m, key(KeyCode::Char('j')));
    let (who, id) = m.subagent_selected().expect("a subagent");
    m.set_log(
        (who, id),
        Ok(Some(crate::log::fixtures::detail(vec![
            crate::log::fixtures::said("\u{1b}[2Jwiped\nsecond"),
        ]))),
    );
    update(&mut m, key(KeyCode::Char('0')));
    update(&mut m, key(KeyCode::Char('g')));
    update(&mut m, key(KeyCode::Char('j')));
    update(&mut m, key(KeyCode::Char('s')));
    let (quote, text) = talk_of(&m).expect("the box");
    assert!(
        quote.is_some_and(|q| q.starts_with("(subagent") && q.ends_with(") wiped")),
        "{quote:?}"
    );
    assert_eq!(text, "");
}

#[test]
fn s_on_a_subagent_log_whose_row_has_no_description_quotes_it_as_a_bare_subagent() {
    let mut m = delegating();
    update(&mut m, key(KeyCode::Char('2')));
    update(&mut m, key(KeyCode::Char('j')));
    let (who, id) = m.subagent_selected().expect("a subagent");
    m.activities
        .as_mut()
        .and_then(|a| a.get_mut(&who))
        .and_then(|a| a.subagents.get_mut(&id))
        .expect("the subagent")
        .description = None;
    m.set_log(
        (who, id),
        Ok(Some(crate::log::fixtures::detail(vec![
            crate::log::fixtures::said("hello"),
        ]))),
    );
    update(&mut m, key(KeyCode::Char('0')));
    update(&mut m, key(KeyCode::Char('g')));
    update(&mut m, key(KeyCode::Char('j')));
    update(&mut m, key(KeyCode::Char('s')));
    assert_eq!(talk_of(&m), Some((Some("(subagent) hello"), "")));
}

fn type_text_and_send(m: &mut Model, text: &str) -> String {
    for c in text.chars() {
        update(m, key(KeyCode::Char(c)));
    }
    let effects = update(m, key(KeyCode::Enter));
    replies(&effects).pop().expect("a message went out")
}

#[test]
fn the_quote_goes_before_the_message_and_only_with_one() {
    let (mut m, _) = reading_the_story();
    update(&mut m, key(KeyCode::Char('g')));
    update(&mut m, key(KeyCode::Char(']')));
    update(&mut m, key(KeyCode::Char('s')));
    assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
    assert!(
        matches!(talk_of(&m), Some((Some(_), ""))),
        "enter with nothing typed keeps the box, quote and all"
    );
    assert_eq!(type_text_and_send(&mut m, "why?"), "> one\n\nwhy?");
}

#[test]
fn backspace_on_empty_text_drops_the_quote_and_ctrl_u_keeps_it() {
    let (mut m, _) = reading_the_story();
    update(&mut m, key(KeyCode::Char('g')));
    update(&mut m, key(KeyCode::Char('s')));
    update(&mut m, key(KeyCode::Char('a')));
    update(&mut m, key_with(KeyCode::Char('u'), KeyModifiers::CONTROL));
    assert_eq!(talk_of(&m), Some((Some("Fix the statusline."), "")));
    update(&mut m, key(KeyCode::Backspace));
    assert_eq!(talk_of(&m), Some((None, "")));
}

#[test]
fn a_quote_goes_before_what_you_type_and_review_comments_after_and_is_not_sent_alone() {
    let (mut m, who) = reading_the_story();
    let line = crate::fixtures::line_info("a.rs", "+let x = 3;", 4);
    add_comment(&mut m, &who, &[line], "Use the limit.", None);
    update(&mut m, key(KeyCode::Char('g')));
    update(&mut m, key(KeyCode::Char(']')));
    update(&mut m, key(KeyCode::Char('s')));
    assert_eq!(talk_of(&m), Some((Some("one"), "")));
    assert_eq!(m.draft(&who).len(), 1, "opening the box keeps the draft");
    let sent = type_text_and_send(&mut m, "why?");
    assert!(sent.starts_with("Review comments."), "{sent}");
    assert!(
        sent.contains("> one\n\nwhy?\n\na.rs:4\n> +let x = 3;\nUse the limit."),
        "{sent}"
    );
    assert_eq!(m.drafted(), 0);
    delivered(&mut m, "payroll-fix-3");

    let line = crate::fixtures::line_info("a.rs", "+let y = 4;", 9);
    add_comment(&mut m, &who, &[line], "Why?", None);
    update(&mut m, key(KeyCode::Char('s')));
    let sent = replies(&update(&mut m, key(KeyCode::Enter))).remove(0);
    assert!(
        !sent.contains("> one"),
        "no text typed, no quote sent: {sent}"
    );
}

#[test]
fn y_on_an_activity_with_no_log_still_copies_the_agents_message() {
    let mut m = crate::fixtures::fleet(10);
    m.set_cursor(Cursor::Entry(name("auth-refresh-2")));
    update(&mut m, key(KeyCode::Char('2')));
    m.set_activity(&name("auth-refresh-2"), Ok(None));
    update(&mut m, key(KeyCode::Char('0')));
    let effects = update(&mut m, key(KeyCode::Char('y')));
    assert!(matches!(effects.as_slice(), [Effect::Copy(text)] if text.contains("token refresh")));
}
