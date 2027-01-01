use super::*;

#[test]
fn the_activity_counts_as_seen_after_a_few_steady_seconds_in_front_of_the_user() {
    let mut m = at_work();
    let who = name("payroll-fix-3");
    let base = m.clock;
    let moved = |secs| base.after(Duration::from_secs(secs));
    let now = moved(0);
    tick_at(&mut m, now);
    assert_eq!(
        m.track(&who).activity_view.looked.seen,
        None,
        "not on screen"
    );

    update(&mut m, key(KeyCode::Char('2')));
    let start = moved(1);
    tick_at(&mut m, start);
    let almost = moved(3);
    tick_at(&mut m, almost);
    assert_eq!(m.track(&who).activity_view.looked.seen, None, "only 2s");
    let steady = moved(5);
    tick_at(&mut m, steady);
    assert_eq!(m.track(&who).activity_view.looked.seen, Some(steady.wall()));

    update(&mut m, key(KeyCode::Esc));
    let later = moved(60);
    tick_at(&mut m, later);
    assert_eq!(
        m.track(&who).activity_view.looked.seen,
        Some(steady.wall()),
        "frozen when it left the screen"
    );
    assert_eq!(m.track(&who).activity_view.looked.since, None);
}

#[test]
fn reading_a_finished_activity_acknowledges_it_as_the_marker_clears() {
    let mut m = crate::fixtures::fleet(10);
    let who = name("auth-refresh-2");
    m.set_cursor(Cursor::Entry(who.clone()));
    update(&mut m, key(KeyCode::Char('2')));
    let base = m.clock;
    let acknowledged = |effects: Vec<Effect>| {
        effects
            .iter()
            .any(|e| matches!(e, Effect::Job(Job::Acknowledge(n)) if *n == who))
    };
    let at = |secs| base.after(Duration::from_secs(secs));
    assert!(!acknowledged(tick_at(&mut m, at(0))));
    assert!(!acknowledged(tick_at(&mut m, at(2))), "not yet 3s");
    let effects = tick_at(&mut m, at(4));
    assert!(acknowledged(effects), "the same dwell time as the marker");
    assert_eq!(m.track(&who).activity_view.looked.seen, Some(at(4).wall()));
    assert!(!acknowledged(tick_at(&mut m, at(6))), "once per report");
}

#[test]
fn a_peeked_terminal_is_what_is_seen_over_the_activity_behind_it_whatever_the_agents_order() {
    for _ in 0..8 {
        let mut m = crate::fixtures::fleet(10);
        m.set_cursor(Cursor::Entry(name("auth-refresh-2")));
        update(&mut m, key(KeyCode::Char('2')));
        crate::fixtures::connect(&mut m, "obs-layout-4", Mode::Nav);
        m.peek = Some(Peek::Pane);
        let base = m.clock;
        let at = |secs| base.after(Duration::from_secs(secs));
        tick_at(&mut m, at(0));
        tick_at(&mut m, at(5));
        let seen = |m: &mut Model, who: &str| m.track(&name(who)).activity_view.looked.seen;
        assert_eq!(seen(&mut m, "obs-layout-4"), Some(at(5).wall()), "the pane");
        assert_eq!(seen(&mut m, "auth-refresh-2"), None, "covered by the peek");
    }
}

#[test]
fn a_watched_float_is_what_is_seen_even_when_the_pane_is_on_another_agent() {
    let mut m = crate::fixtures::fleet(10);
    m.set_cursor(Cursor::Entry(name("auth-refresh-2")));
    update(&mut m, key(KeyCode::Char('2')));
    crate::fixtures::connect(&mut m, "obs-layout-4", Mode::Nav);
    crate::fixtures::watch(&mut m, "auth-refresh-2");
    set_state(&mut m, "auth-refresh-2", done(), 1);
    let base = m.clock;
    let at = |secs| base.after(Duration::from_secs(secs));
    tick_at(&mut m, at(0));
    let effects = tick_at(&mut m, at(5));
    let seen = |m: &mut Model, who: &str| m.track(&name(who)).activity_view.looked.seen;
    assert_eq!(
        seen(&mut m, "auth-refresh-2"),
        Some(at(5).wall()),
        "the float"
    );
    assert_eq!(seen(&mut m, "obs-layout-4"), None, "the pane behind it");
    let acknowledged: Vec<String> = effects
        .iter()
        .filter_map(|e| match e {
            Effect::Job(Job::Acknowledge(who)) => Some(who.to_string()),
            _ => None,
        })
        .collect();
    assert_eq!(acknowledged, ["auth-refresh-2"]);
}

#[test]
fn nothing_is_seen_or_acknowledged_while_the_terminal_window_is_unfocused() {
    let mut m = crate::fixtures::fleet(10);
    let who = name("auth-refresh-2");
    m.set_cursor(Cursor::Entry(who.clone()));
    update(&mut m, key(KeyCode::Char('2')));
    m.terminal = TerminalFocus::Unfocused;
    let base = m.clock;
    let at = |secs| base.after(Duration::from_secs(secs));
    tick_at(&mut m, at(0));
    let effects = tick_at(&mut m, at(10));
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::Job(Job::Acknowledge(_)))),
        "an activity on an unattended screen isn't read"
    );
    assert_eq!(m.track(&who).activity_view.looked.seen, None);
    m.terminal = TerminalFocus::Focused;
    let effects = tick_at(&mut m, at(11));
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::Job(Job::Acknowledge(_)))),
        "time away doesn't count toward the dwell"
    );
    let effects = tick_at(&mut m, at(30));
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Job(Job::Acknowledge(_)))),
        "it counts once the window has been back for the dwell"
    );
}
