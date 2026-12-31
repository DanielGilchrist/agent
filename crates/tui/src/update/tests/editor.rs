use super::*;

fn scrollback_read(effects: &[Effect]) -> (SessionName, PathBuf, Ticket) {
    let [Effect::Job(Job::ReadScrollback { name, root, ticket })] = effects else {
        panic!("one scrollback read, got {} effects", effects.len())
    };
    (name.clone(), root.clone(), *ticket)
}

#[test]
fn capital_e_asks_a_worker_to_read_the_selected_agents_scrollback_and_opens_nothing_yet() {
    let mut m = model(&[]);
    let (name, root, _) = scrollback_read(&update(&mut m, key(KeyCode::Char('E'))));
    assert_eq!(name.as_str(), "fix");
    assert!(root.ends_with("w/api/fix"));
}

#[test]
fn capital_e_works_from_the_activity_panel_too() {
    let mut m = model(&[]);
    update(&mut m, key(KeyCode::Char('2')));
    let effects = update(&mut m, key(KeyCode::Char('E')));
    assert_eq!(scrollback_read(&effects).0.as_str(), "fix");
}

#[test]
fn the_scrollback_opens_as_text_at_its_last_line_when_the_read_returns() {
    let mut m = model(&[]);
    let (name, root, ticket) = scrollback_read(&update(&mut m, key(KeyCode::Char('E'))));
    let effects = update(
        &mut m,
        Msg::ScrollbackRead(ScrollbackRead {
            ticket,
            name,
            root,
            result: Ok("one\ntwo  \nthree\n\n".into()),
        }),
    );
    let [
        Effect::Edit(Open::Transcript {
            text,
            line,
            name,
            kind,
            ..
        }),
    ] = effects.as_slice()
    else {
        panic!("one document to open")
    };
    assert_eq!(text, "one\ntwo  \nthree\n");
    assert_eq!(line.get(), 3);
    assert_eq!(name, "fix-scrollback");
    assert_eq!(*kind, Document::Text);
}

#[test]
fn a_scrollback_read_that_a_newer_one_replaced_opens_nothing() {
    let mut m = model(&[]);
    let (name, root, stale) = scrollback_read(&update(&mut m, key(KeyCode::Char('E'))));
    update(&mut m, key(KeyCode::Char('E')));
    let effects = update(
        &mut m,
        Msg::ScrollbackRead(ScrollbackRead {
            ticket: stale,
            name,
            root,
            result: Ok("late".into()),
        }),
    );
    assert!(effects.is_empty());
}

#[test]
fn a_failed_scrollback_read_says_why_and_opens_nothing() {
    let mut m = model(&[]);
    let (name, root, ticket) = scrollback_read(&update(&mut m, key(KeyCode::Char('E'))));
    let effects = update(
        &mut m,
        Msg::ScrollbackRead(ScrollbackRead {
            ticket,
            name,
            root,
            result: Err(Cause::of(&std::io::Error::other("no host"))),
        }),
    );
    assert!(effects.is_empty());
    let said = m.status.as_ref().expect("a status");
    assert!(said.text.contains("couldn't read the scrollback of fix"));
    assert!(said.text.contains("no host"));
}

#[test]
fn capital_e_with_nothing_selected_says_to_select_an_agent() {
    let mut m = model(&[]);
    m.load = crate::model::Load::Pending;
    let effects = update(&mut m, key(KeyCode::Char('E')));
    assert!(effects.is_empty());
    assert_eq!(
        m.status.as_ref().map(|s| s.text.as_str()),
        Some("select an agent to read its scrollback")
    );
}

#[test]
fn e_opens_the_selected_checkout_from_the_list() {
    let mut m = model(&[]);
    let effects = update(&mut m, key(KeyCode::Char('e')));
    assert!(
        matches!(effects.as_slice(), [Effect::Edit(Open::Checkout(path))] if path.ends_with("w/api/fix"))
    );
    assert!(
        update(&mut m, key(KeyCode::Char('o'))).is_empty(),
        "o is free"
    );
}

#[test]
fn idle_and_exited_checkouts_start_through_agent() {
    let mut m = model(&[]);
    assert!(update(&mut m, key(KeyCode::Char('j'))).is_empty());
    let effects = update(&mut m, key(KeyCode::Enter));
    assert!(matches!(
        effects.as_slice(),
        [Effect::Job(Job::Start { .. })]
    ));
    update(&mut m, key(KeyCode::Char('j')));
    let effects = update(&mut m, key(KeyCode::Enter));
    assert!(
        matches!(effects.as_slice(), [Effect::Job(Job::Start { at, .. })] if at.name().as_str() == "api"),
        "an exited main checkout restarts through agent, not the recorded command"
    );
}

#[test]
fn a_failed_start_only_clears_its_own_pending_pane() {
    let mut m = model(&[]);
    update(&mut m, key(KeyCode::Char('j')));
    let effects = update(&mut m, key(KeyCode::Enter));
    let [Effect::Job(Job::Start { ticket: stale, .. })] = effects.as_slice() else {
        panic!()
    };
    let stale = *stale;
    update(&mut m, key(KeyCode::Char('j')));
    update(&mut m, key(KeyCode::Enter));
    update(
        &mut m,
        Msg::Launched {
            ticket: stale,
            result: Err(Cause::message("boom".into())),
        },
    );
    assert!(matches!(&m.pane, Pane::Connecting { name, .. } if name.as_str() == "api"));
}

#[test]
fn kill_needs_confirmation() {
    let mut m = model(&[]);
    assert!(update(&mut m, key(KeyCode::Char('d'))).is_empty());
    assert!(matches!(m.overlay, Overlay::Confirm(Confirm::Kill(_))));
    assert!(update(&mut m, key(KeyCode::Char('x'))).is_empty());
    let effects = update(&mut m, key(KeyCode::Char('y')));
    assert!(
        matches!(effects.as_slice(), [Effect::Job(Job::Kill(r))] if r.name().as_str() == "fix")
    );
}

#[test]
fn the_session_the_tui_runs_in_cant_be_killed_or_activated() {
    let mut m = model(&[]);
    m.own_session = Some(name("fix"));
    assert!(update(&mut m, key(KeyCode::Char('d'))).is_empty());
    assert!(matches!(m.overlay, Overlay::None));
    assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
}
