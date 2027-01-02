use super::*;

#[test]
fn the_keys_for_the_tree_change_nothing_in_changes_for_an_agent_with_no_repo() {
    for view in [ChangesView::Tree, ChangesView::Flat] {
        for pressed in ['`', '-', '='] {
            let mut m = crate::fixtures::exited_with_no_repo("stats", "pull stats");
            m.enter_changes();
            m.changes_view = view;
            let src = HashSet::from([PathBuf::from("src")]);
            let folded = HashMap::from([(TreeSource::Uncommitted, src)]);
            m.track(&name("stats")).collapsed = folded.clone();
            update(&mut m, key(KeyCode::Char(pressed)));
            let context = format!("{view:?} {pressed}");
            assert_eq!(m.changes_view, view, "{context}");
            assert_eq!(m.track(&name("stats")).collapsed, folded, "{context}");
            assert!(m.status.is_none(), "{context}");
        }
    }
}

#[test]
fn removing_an_agent_with_no_repo_asks_what_is_in_its_folder() {
    let mut m = crate::fixtures::fleet_beside(1, &["stats"]);
    m.set_cursor(Cursor::Entry(name("stats")));
    let effects = update(&mut m, key(KeyCode::Char('D')));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Job(Job::PlanRemoval { target: agent_core::model::Removable::Folder(folder), .. })]
                if folder.name().as_str() == "stats"
        ),
        "asks for a plan"
    );
    assert!(matches!(m.overlay, Overlay::Planning { .. }));
}

#[test]
fn an_empty_folder_goes_with_y_and_one_with_files_only_with_a_capital_y() {
    for (files, wrong, right) in [(false, 'Y', 'y'), (true, 'y', 'Y')] {
        let world = agent_core::testing::World::new();
        let folder = world.own_folder("stats");
        if files {
            std::fs::write(folder.path().join("a"), "x").expect("writes");
        }
        let plan = crate::fixtures::planned_removal(&world, "stats");
        let mut m = crate::fixtures::fleet_beside(1, &["stats"]);
        m.overlay = Overlay::Confirm(Confirm::Remove(plan.into()));
        assert!(update(&mut m, key(KeyCode::Char(wrong))).is_empty());
        let effects = update(&mut m, key(KeyCode::Char(right)));
        assert!(matches!(effects.as_slice(), [Effect::Job(Job::Remove(..))]));
    }
}

#[test]
fn killing_an_exited_agent_with_no_repo_says_what_removes_it() {
    let mut m = crate::fixtures::exited_with_no_repo("stats", "pull stats");
    assert!(update(&mut m, key(KeyCode::Char('d'))).is_empty());
    let status = m.status.expect("says why");
    assert_eq!(status.text, "pull stats isn't running. D removes it");
}

#[test]
fn typing_the_name_of_an_idle_agent_with_no_repo_starts_it_in_its_folder() {
    let layout = Layout::new("/w".into()).expect("absolute");
    let folder = layout.own_folder("stats".parse().expect("parses"));
    let obs = Observation {
        folders: vec![agent_core::discover::SeenFolder {
            folder: folder.clone(),
            about: agent_core::model::OneOff::default(),
        }],
        ..Observation::default()
    };
    let snapshot = assemble(&obs, &layout, &[], agent_core::testing::NAME_LIMIT).0;
    let mut m = crate::fixtures::model("/elsewhere");
    update(&mut m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
    let mut form = NewAgent::new(FormKind::New, None);
    form.name = "stats".into();
    let submission = m.derive(&form).submission;
    assert!(
        matches!(&submission, Submission::Ready(Launchable::Start { at, .. })
            if at.cwd() == folder.path()),
        "{submission:?}"
    );
}

#[test]
fn ctrl_d_and_ctrl_u_move_half_a_page_in_the_focused_panel() {
    let mut m = model(&[]);
    m.areas.page = 6;
    let selected_before = selected(&m);
    update(&mut m, key_with(KeyCode::Char('d'), KeyModifiers::CONTROL));
    assert_ne!(selected(&m), selected_before, "moves the selection in [1]");
    assert_eq!(
        selected(&m).as_deref(),
        Some("idle"),
        "stops at the end rather than wrapping"
    );
    m.panel = Panel::activity();
    paged(&mut m, 6);
    update(&mut m, key_with(KeyCode::Char('d'), KeyModifiers::CONTROL));
    assert_eq!(m.docs.scroll, 3, "from [2] it's half a page of [0]");
    update(&mut m, key_with(KeyCode::Char('u'), KeyModifiers::CONTROL));
    assert_eq!(m.docs.scroll, 0);
    paged(&mut m, 1);
    update(&mut m, key_with(KeyCode::Char('d'), KeyModifiers::CONTROL));
    assert_eq!(m.docs.scroll, 1, "at least one row");
}

#[test]
fn enter_on_an_agent_still_being_created_does_nothing_until_its_launch_lands() {
    let mut m = model(&[]);
    let ticket = m.ticket();
    m.launching.push((ticket, name("idle")));
    m.set_cursor(Cursor::Entry(name("idle")));
    assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
    assert!(
        m.status
            .as_ref()
            .is_some_and(|s| s.text.contains("still starting"))
    );
    assert!(matches!(m.pane, Pane::Empty), "no connection was started");
    // A refresh showing the worktree idle doesn't lift the guard.
    update(
        &mut m,
        Msg::Snapshot(Ok((snapshot(Vec::new(), &[]), Vec::new()))),
    );
    m.set_cursor(Cursor::Entry(name("idle")));
    assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
    // The launch landing does, whichever way it went.
    update(
        &mut m,
        Msg::Launched {
            ticket,
            result: Err(Cause::message("no".into())),
        },
    );
    assert_eq!(m.launching.len(), 0);
    let effects = update(&mut m, key(KeyCode::Enter));
    assert!(
        matches!(effects.as_slice(), [Effect::Job(Job::Start { .. })]),
        "the idle worktree starts as usual"
    );
}

fn picks_for(m: &Model, text: &str) -> String {
    let mut picker = RepoPicker::default();
    picker.field.paste(text);
    let home = m.home.as_deref();
    picker.follow(&m.start_dir, home, m.clock.mono());
    format!("{:?}", picks(m, &picker))
}

#[test]
fn the_picker_offers_the_repos_of_the_config_then_the_others_each_once() {
    let mut m = model(&[]);
    crate::fixtures::catalogued(&mut m, vec![root("/srv/code/tools"), root("/src/api")]);
    assert_eq!(
        picks_for(&m, ""),
        rows(&[
            Pick::Listed(root("/src/api")),
            Pick::Known(root("/srv/code/tools")),
            Pick::Listed(root("/src/web")),
        ]),
        "api isn't offered twice"
    );
    assert_eq!(
        picks_for(&m, "to"),
        rows(&[Pick::Known(root("/srv/code/tools"))])
    );
    assert_eq!(picks_for(&m, "zzz"), "[]");
    assert_eq!(picks_for(&m, "~bob/x"), "[]");
}

#[test]
fn the_picker_puts_an_exact_name_before_a_longer_one_within_its_group() {
    let mut m = model(&[]);
    crate::fixtures::catalogued(&mut m, vec![root("/srv/apis"), root("/srv/api")]);
    assert_eq!(
        picks_for(&m, "api"),
        rows(&[
            Pick::Listed(root("/src/api")),
            Pick::Known(root("/srv/api")),
            Pick::Known(root("/srv/apis")),
        ])
    );
}

#[test]
fn picking_a_catalogue_repo_lists_it_then_focuses_it_once_it_shows() {
    let mut m = model(&[]);
    crate::fixtures::catalogued(&mut m, vec![root("/srv/code/tools")]);
    update(&mut m, key(KeyCode::Char('p')));
    type_text(&mut m, "tools");
    let effects = update(&mut m, key(KeyCode::Enter));
    assert!(
        matches!(effects.as_slice(), [Effect::Job(Job::ListRepo(dir))] if dir == std::path::Path::new("/srv/code/tools"))
    );
    assert!(matches!(m.overlay, Overlay::None));

    update(
        &mut m,
        Msg::Done(Ok(Outcome::Listed(agent_core::ops::Listed {
            repo: root("/srv/code/tools"),
            listing: Listing::Added,
        }))),
    );
    let following = Some(Follow::Repo {
        root: root("/srv/code/tools"),
        until: m.snapshots + 2,
    });
    assert_eq!(m.follow, following);
    update(&mut m, Msg::Snapshot(Ok((snapshot_with(&[]), Vec::new()))));
    assert_eq!(
        m.follow, following,
        "a refresh from before the listing keeps the follow"
    );
    update(
        &mut m,
        Msg::Snapshot(Ok((snapshot_with(&["/srv/code/tools"]), Vec::new()))),
    );
    assert_eq!(m.follow, None);
    assert_eq!(selected(&m).as_deref(), Some("tools"));
}

#[test]
fn a_name_nothing_has_keeps_the_picker_open() {
    let mut m = model(&[]);
    update(&mut m, key(KeyCode::Char('p')));
    type_text(&mut m, "zzz");
    assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
    assert!(matches!(m.overlay, Overlay::Picker(_)));
}

#[test]
fn a_listed_repo_that_never_shows_stops_being_followed() {
    let mut m = model(&[]);
    update(
        &mut m,
        Msg::Done(Ok(Outcome::Listed(agent_core::ops::Listed {
            repo: root("/srv/code/tools"),
            listing: Listing::Added,
        }))),
    );
    update(&mut m, Msg::Snapshot(Ok((snapshot_with(&[]), Vec::new()))));
    assert!(m.follow.is_some());
    update(&mut m, Msg::Snapshot(Ok((snapshot_with(&[]), Vec::new()))));
    assert_eq!(
        m.follow, None,
        "the refresh the listing caused didn't show it, so later picks aren't blocked"
    );
}

#[test]
fn listing_a_repo_doesnt_clobber_a_launch_being_followed() {
    let mut m = model(&[]);
    let ticket = m.ticket();
    m.follow = Some(Follow::Started {
        name: Some(name("web")),
        ticket,
    });
    update(
        &mut m,
        Msg::Done(Ok(Outcome::Listed(agent_core::ops::Listed {
            repo: root("/srv/code/tools"),
            listing: Listing::AlreadyListed,
        }))),
    );
    assert_eq!(
        m.follow,
        Some(Follow::Started {
            name: Some(name("web")),
            ticket,
        })
    );
    assert!(
        m.status
            .as_ref()
            .is_some_and(|s| s.text == "tools is already listed")
    );
}
