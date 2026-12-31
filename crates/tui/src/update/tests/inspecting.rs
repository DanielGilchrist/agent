use super::*;

#[test]
fn the_restored_selection_is_previewed_like_any_other() {
    let sessions = vec![
        SessionInfo {
            name: name("fix"),
            status: SessionStatus::Live {
                cwd: Some("/w/api/fix".into()),
            },
            identity: Identity::Unidentified,
        },
        SessionInfo {
            name: name("web"),
            status: SessionStatus::Live {
                cwd: Some("/src/web".into()),
            },
            identity: Identity::Unidentified,
        },
    ];
    let mut m = crate::fixtures::model("/elsewhere");
    m.view = crate::model::View::Focus;
    m.visibility = Visibility::All;
    m.follow = Some(Follow::Restored(name("web")));
    update(
        &mut m,
        Msg::Snapshot(Ok((snapshot(sessions, &[]), Vec::new()))),
    );
    assert_eq!(selected(&m).as_deref(), Some("web"));
    m.preview_at = m.preview_at.map(|_| m.clock.mono());
    let effects = tick(&mut m);
    assert_eq!(checked_sessions(&m, &effects), ["web"]);
    let effects = crate::fixtures::sighted(&mut m, &[]);
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Attach { name, .. } if name.as_str() == "web"))
    );
    assert_eq!(
        crate::fixtures::attach_landings(&m, &effects),
        [Landing::Preview]
    );
}

#[test]
fn starting_inside_an_agent_beats_the_restored_selection() {
    let sessions = vec![
        SessionInfo {
            name: name("fix"),
            status: SessionStatus::Live {
                cwd: Some("/w/api/fix".into()),
            },
            identity: Identity::Unidentified,
        },
        SessionInfo {
            name: name("web"),
            status: SessionStatus::Live {
                cwd: Some("/src/web".into()),
            },
            identity: Identity::Unidentified,
        },
    ];
    let mut m = crate::fixtures::model("/w/api/fix/src");
    m.view = crate::model::View::Focus;
    m.visibility = Visibility::All;
    m.follow = Some(Follow::Restored(name("web")));
    update(
        &mut m,
        Msg::Snapshot(Ok((snapshot(sessions, &[]), Vec::new()))),
    );
    assert_eq!(selected(&m).as_deref(), Some("fix"));
}

#[test]
fn opening_under_active_filter_skips_hidden_exited_entries_for_first_live_agent() {
    let sessions = vec![
        SessionInfo {
            name: name("api"),
            status: SessionStatus::Exited {
                cwd: Some("/src/api".into()),
            },
            identity: Identity::Unidentified,
        },
        SessionInfo {
            name: name("web"),
            status: SessionStatus::Live {
                cwd: Some("/src/web".into()),
            },
            identity: Identity::Unidentified,
        },
    ];
    let mut m = crate::fixtures::model("/elsewhere");
    m.visibility = Visibility::Active;
    m.follow = Some(Follow::Restored(name("api")));
    update(
        &mut m,
        Msg::Snapshot(Ok((snapshot(sessions, &[]), Vec::new()))),
    );
    assert_eq!(selected(&m).as_deref(), Some("web"));

    // Starting inside an exited repo also skips it when an active agent exists.
    let sessions = vec![
        SessionInfo {
            name: name("api"),
            status: SessionStatus::Exited {
                cwd: Some("/src/api".into()),
            },
            identity: Identity::Unidentified,
        },
        SessionInfo {
            name: name("web"),
            status: SessionStatus::Live {
                cwd: Some("/src/web".into()),
            },
            identity: Identity::Unidentified,
        },
    ];
    let mut inside = crate::fixtures::model("/src/api");
    inside.visibility = Visibility::Active;
    update(
        &mut inside,
        Msg::Snapshot(Ok((snapshot(sessions, &[]), Vec::new()))),
    );
    assert_eq!(selected(&inside).as_deref(), Some("web"));
}

fn inspected(m: &mut Model) -> Vec<String> {
    let mut names: Vec<String> = tick(m)
        .into_iter()
        .filter_map(|e| match e {
            Effect::Inspect { name, .. } => Some(name.to_string()),
            _ => None,
        })
        .collect();
    names.sort();
    names
}

fn inspected_earlier(m: &mut Model, secs: u64) {
    for last in m.agents.values_mut().filter_map(|t| t.inspection.as_mut()) {
        last.at -= Duration::from_secs(secs);
    }
}

#[test]
fn every_checkout_is_inspected_and_again_soon_after_its_agent_reports() {
    let mut m = two_live();
    let earlier = inspected_earlier;
    assert_eq!(inspected(&mut m), ["api", "fix", "idle", "web"]);
    assert_eq!(inspected(&mut m), [""; 0]);
    m.activities
        .get_or_insert_default()
        .insert(name("fix"), reported(agent_core::activity::State::Idle, 0));
    assert_eq!(
        inspected(&mut m),
        [""; 0],
        "not straight after the last read"
    );
    earlier(&mut m, 5);
    assert_eq!(inspected(&mut m), ["fix"]);
    earlier(&mut m, 31);
    assert_eq!(
        inspected(&mut m),
        ["api", "fix", "idle", "web"],
        "edits outside hooks are picked up"
    );
}

#[test]
fn every_checkout_is_read_again_once_the_terminal_comes_back_from_a_program() {
    let mut m = two_live();
    assert_eq!(inspected(&mut m), ["api", "fix", "idle", "web"]);
    inspected_earlier(&mut m, 5);
    assert_eq!(inspected(&mut m), [""; 0], "nothing reported a change");
    terminal_returned(&mut m);
    assert_eq!(
        inspected(&mut m),
        ["api", "fix", "idle", "web"],
        "a program such as lazygit may have discarded files"
    );
    inspected_earlier(&mut m, 5);
    assert_eq!(inspected(&mut m), [""; 0], "once is enough");
}

#[test]
fn selecting_an_agent_reads_its_checkout_again() {
    let mut m = two_live();
    m.set_cursor(Cursor::Entry(name("fix")));
    assert_eq!(inspected(&mut m), ["api", "fix", "idle", "web"]);
    m.set_cursor(Cursor::Entry(name("web")));
    assert_eq!(
        inspected(&mut m),
        [""; 0],
        "not straight after the last read"
    );
    inspected_earlier(&mut m, 5);
    assert_eq!(inspected(&mut m), ["web"]);
    assert_eq!(inspected(&mut m), [""; 0], "once per selection");
    m.set_cursor(Cursor::Entry(name("fix")));
    assert_eq!(inspected(&mut m), ["fix"]);
}
