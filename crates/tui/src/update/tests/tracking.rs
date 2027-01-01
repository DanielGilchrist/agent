use super::*;

#[test]
fn everything_known_about_an_agent_goes_with_it() {
    let mut m = crate::fixtures::fleet(10);
    let kept = name("auth-refresh-2");
    let gone = name("removed-agent");
    let facts = m.facts(&name("obs-layout-4")).expect("read").clone();
    for who in [&kept, &gone] {
        m.set_test_facts(who, Ok(facts.clone()));
        let now = m.clock;
        let tracked = m.track(who);
        let closed = HashSet::from(["src".into()]);
        tracked.collapsed.insert(TreeSource::Uncommitted, closed);
        tracked.draft = vec![drafted("a.rs", "+x")];
        tracked.inspection = Some(crate::fixtures::inspection(now.mono()));
        tracked.company = crate::fixtures::in_nvim();
        tracked.launched(now.wall());
        tracked.listed();
        m.set_log(
            (who.clone(), AgentId::new("s1")),
            Ok(Some(crate::log::fixtures::detail(Vec::new()))),
        );
    }
    forget_gone(&mut m);
    assert!(m.tracked(&kept).is_some());
    assert!(m.watched(&(kept.clone(), AgentId::new("s1"))).is_some());
    assert!(m.tracked(&gone).is_none(), "nothing about it is kept");
    assert!(m.agents.keys().all(|name| *name != gone));
    assert_eq!(*m.company(&gone), Company::Alone, "its windows go too");
    assert_eq!(*m.company(&kept), crate::fixtures::in_nvim());
}

#[test]
fn a_launch_is_kept_until_its_session_has_been_listed_once() {
    let mut m = crate::fixtures::fleet(10);
    let slow = name("slow-checkout");
    let launched = m.clock.wall();
    m.track(&slow).launched(launched);
    forget_gone(&mut m);
    assert_eq!(
        m.tracked(&slow).map(|t| t.seen),
        Some(Seen::Pending {
            launched_at: launched
        }),
        "a snapshot without it yet keeps the launch"
    );

    m.track(&slow).listed();
    forget_gone(&mut m);
    assert!(m.tracked(&slow).is_none(), "gone once it has been listed");
}

#[test]
fn a_launch_that_never_shows_up_is_dropped_after_a_while_and_says_what_it_took() {
    let mut m = crate::fixtures::fleet(10);
    let late = name("never-starts");
    let quiet = name("quiet-never-starts");
    let long_ago = m.clock.wall() - crate::track::PENDING_LAUNCH_FOR * 2;
    for who in [&late, &quiet] {
        m.track(who).launched(long_ago);
    }
    m.track(&late).draft = vec![drafted("a.rs", "+x")];
    forget_gone(&mut m);
    assert!(m.tracked(&late).is_none() && m.tracked(&quiet).is_none());
    assert!(
        status(&m).contains("never-starts never started")
            && status(&m).contains("dropped 1 drafted"),
        "{}",
        status(&m)
    );
    assert_eq!(m.drafted(), 0);
}

#[test]
fn epochs_never_repeat_for_an_agent_removed_and_recreated() {
    let mut m = crate::fixtures::fleet(10);
    let facts = m.facts(&name("obs-layout-4")).expect("read").clone();
    let again = name("removed-agent");
    m.set_test_facts(&again, Ok(facts.clone()));
    let epoch = |m: &Model| {
        m.tracked(&again)
            .and_then(|t| t.facts.as_ref()?.last())
            .expect("read")
            .epoch
    };
    let first = epoch(&m);
    m.track(&again).listed();
    forget_gone(&mut m);
    assert!(m.tracked(&again).is_none());
    m.set_test_facts(&again, Ok(facts));
    assert!(epoch(&m) > first);
}

#[test]
fn a_review_that_fails_to_send_gives_its_comments_back_and_one_that_sends_does_not() {
    let mut m = crate::fixtures::fleet(10);
    set_state(&mut m, AGENT, done(), 1);
    m.track(&name(AGENT)).draft = vec![drafted("a.rs", "+x")];
    let effects = talk_to(&mut m, AGENT, "");
    assert_eq!(m.drafted(), 0, "with the worker, so not in the draft");
    m.track(&name(AGENT)).draft = vec![drafted("b.rs", "+y")];
    worker_says(
        &mut m,
        &effects,
        Err(SendError::Failed(Cause::message("no pty".into()))),
    );
    let paths: Vec<_> = m
        .draft(&name(AGENT))
        .iter()
        .map(|c| c.path.to_string_lossy().into_owned())
        .collect();
    assert_eq!(paths, ["a.rs", "b.rs"], "back ahead of newer comments");

    for tracked in m.agents.values_mut() {
        tracked.draft.clear();
    }
    m.overlay = Overlay::None;
    m.track(&name(AGENT)).draft = vec![drafted("a.rs", "+x")];
    let effects = talk_to(&mut m, AGENT, "");
    worker_says(&mut m, &effects, Ok(()));
    assert_eq!(m.drafted(), 0, "delivered comments stay gone");
}

#[test]
fn a_fresh_session_start_gets_quiet_time_for_a_startup_dialog() {
    let mut m = crate::fixtures::fleet(10);
    let mut booted = reported(done(), 1);
    booted.session = crate::fixtures::booting();
    report(&mut m, booted);
    assert_eq!(
        replies(&talk_to(&mut m, AGENT, "rebase")),
        Vec::<String>::new()
    );
    assert_eq!(m.hold(&name(AGENT)), Some(Hold::Booting));
    assert_eq!(
        status(&m),
        format!("{AGENT} is still booting · try again in a moment")
    );
    assert_eq!(composing(&m, AGENT), Some((None, "rebase".into())));
    let mut quiet = reported(done(), 6);
    quiet.session = crate::fixtures::booting();
    report(&mut m, quiet);
    assert_eq!(replies(&update(&mut m, key(KeyCode::Enter))), ["rebase"]);
}

#[test]
fn q_with_drafted_comments_asks_before_quitting() {
    let mut m = crate::fixtures::fleet(10);
    assert!(matches!(
        update(&mut m, key(KeyCode::Char('q'))).as_slice(),
        [Effect::Quit]
    ));
    m.track(&name(AGENT)).draft = vec![drafted("a.rs", "+x")];
    assert!(update(&mut m, key(KeyCode::Char('q'))).is_empty());
    assert!(matches!(
        m.overlay,
        Overlay::Confirm(Confirm::Quit(Unsent {
            comments: 1,
            messages: 0,
            restarts: 0
        }))
    ));
    update(&mut m, key(KeyCode::Esc));
    assert!(matches!(m.overlay, Overlay::None));
    update(&mut m, key(KeyCode::Char('q')));
    assert!(matches!(
        update(&mut m, key(KeyCode::Char('y'))).as_slice(),
        [Effect::Quit]
    ));
}
