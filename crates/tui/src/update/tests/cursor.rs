use super::*;

#[test]
fn a_worktree_over_the_hosts_limit_says_why_it_cant_start_and_can_still_be_removed() {
    let long = "an-over-the-limit-worktree";
    let obs = Observation {
        sessions: agent_core::tenancy::SessionListing::default(),
        repos: vec![(
            RepoRoot::new("/src/api".into()).expect("absolute"),
            RepoWorktrees {
                main: wt("/src/api"),
                linked: vec![wt(&format!("/w/api/{long}"))],
            },
        )],
        ..Observation::default()
    };
    let snapshot = assemble(
        &obs,
        &Layout::new("/w".into()).expect("absolute"),
        &[],
        agent_core::testing::NAME_LIMIT,
    )
    .0;
    let mut m = crate::fixtures::model("/elsewhere");
    m.visibility = Visibility::All;
    update(&mut m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
    m.set_cursor(Cursor::Entry(name(long)));

    let effects = update(&mut m, key(KeyCode::Enter));
    assert!(
        effects
            .iter()
            .all(|e| !matches!(e, Effect::Job(Job::Start { .. }))),
        "nothing starts"
    );
    let status = m.status.as_ref().expect("a status says why");
    assert_eq!(status.kind, crate::model::StatusKind::Error);
    assert!(
        status.text.contains("session host's limit"),
        "{}",
        status.text
    );

    crate::fixtures::connect(&mut m, "api", Mode::Nav);
    update(&mut m, key(KeyCode::Char(' ')));
    for c in long.chars() {
        update(&mut m, key(KeyCode::Char(c)));
    }
    assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
    assert_eq!(selected(&m).as_deref(), Some(long));
    assert!(matches!(m.pane, Pane::Empty), "no other agent is shown");

    let hints = crate::keymap::footer(
        &crate::keymap::Situation::of(&m),
        &crate::keymap::Spelling::default(),
    );
    assert!(hints.iter().all(|h| h.keys != "⏎"), "no ⏎ hint");
    assert!(hints.iter().any(|h| h.keys == "D"), "D still offered");
}

#[test]
fn starts_on_the_agent_containing_the_cwd() {
    assert_eq!(selected(&model(&[])).as_deref(), Some("fix"));
}

#[test]
fn focus_moves_within_the_repo_and_wraps() {
    let mut m = model(&[]);
    let order: Vec<_> = (0..3)
        .map(|_| {
            update(&mut m, key(KeyCode::Char('j')));
            selected(&m).expect("succeeds")
        })
        .collect();
    assert_eq!(order, ["idle", "api", "fix"]);
}

#[test]
fn overview_expands_only_the_selected_repo_and_collapses_single_entry_repos() {
    let mut m = model(&[]);
    update(&mut m, key(KeyCode::Char('[')));
    let rows = m.rows();
    assert_eq!(rows.len(), 5, "{rows:?}");
    assert!(
        matches!(rows.last(), Some(Row::Entry { name, place: crate::model::Placement::Solo }) if name.as_str() == "web")
    );
}

#[test]
fn enter_on_a_repo_row_focuses_it() {
    let mut m = model(&[]);
    update(&mut m, key(KeyCode::Char('[')));
    update(&mut m, key(KeyCode::Char('g')));
    assert!(matches!(m.cursor(), Some(Cursor::Repo(_))));
    update(&mut m, key(KeyCode::Enter));
    assert_eq!(m.view, View::Focus);
    assert_eq!(selected(&m).as_deref(), Some("api"));
}

#[test]
fn cursor_falls_back_within_its_repo_when_its_entry_goes() {
    let mut m = model(&[]);
    let obs = Observation {
        repos: vec![(
            RepoRoot::new("/src/api".into()).expect("absolute"),
            RepoWorktrees {
                main: wt("/src/api"),
                linked: Vec::new(),
            },
        )],
        ..Observation::default()
    };
    let snap = assemble(
        &obs,
        &Layout::new("/w".into()).expect("absolute"),
        &[],
        agent_core::testing::NAME_LIMIT,
    )
    .0;
    update(&mut m, Msg::Snapshot(Ok((snap, Vec::new()))));
    assert_eq!(selected(&m).as_deref(), Some("api"));
}

#[test]
fn pins_come_early_in_the_switcher() {
    let mut m = model(&["idle"]);
    m.touch_mru(&name("fix"));
    m.touch_mru(&name("api"));
    let order: Vec<_> = m
        .switcher_items()
        .iter()
        .map(|(_, e)| e.name().to_string())
        .collect();
    assert_eq!(order, ["api", "idle", "fix", "web"]);
}
