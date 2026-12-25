//! Whether a new agent can have a name.

use super::*;

pub(super) type Take = fn(&World, &str);

/// What the host and the store can have under a name.
pub(super) const KEPT: [(&str, Take); 4] = [
    ("a session", |w, name| {
        w.add_session(name, SessionStatus::Exited { cwd: None });
    }),
    ("a record", |w, name| w.records(name)),
    ("an activity", |w, name| {
        let ended = Reported::main(MainEvent::Ended);
        w.store.report(&session(name), ended).expect("reports");
    }),
    ("a pin", |w, name| {
        w.store.pin(&session(name)).expect("pins");
    }),
];

/// What can be somewhere under a name.
pub(super) const SITES: [(&str, Take); 3] = [
    ("a worktree", |w, name| {
        w.existing_worktree(name);
    }),
    ("a listed repo", |w, name| {
        let root = RepoRoot::new(Path::new("/src").join(name)).expect("absolute");
        w.store.list_repo(&root).expect("lists");
    }),
    ("a folder", |w, name| {
        w.own_folder(name);
    }),
];

/// Every way to make the agent `fix` in a worktree.
fn ways_to_make(w: &World) -> [(&'static str, Result<()>); 4] {
    let (svc, repo, fix) = (w.svc(), &w.vcs.root, agent("fix"));
    let checkout = checkout_launch(
        svc,
        repo,
        &on_branch("topic"),
        Some(fix.clone()),
        w.harness(),
    );
    [
        ("check out", checkout.map(|_| ())),
        (
            "plan",
            plan(svc, &fix, MadeIn::Here(Some(repo))).map(|_| ()),
        ),
        (
            "attach",
            attach(svc, &fix, None, Some(repo), w.harness()).map(|_| ()),
        ),
        (
            "create",
            create(svc, &fix, repo, None, w.harness()).map(|_| ()),
        ),
    ]
}

#[test]
fn a_worktree_isnt_made_under_a_name_anything_has_in_another_case() {
    for (what, take) in KEPT.into_iter().chain(SITES) {
        let w = World::new();
        take(&w, "Fix");
        let before = w.layout.scan_states().expect("scans");
        for (way, made) in ways_to_make(&w) {
            let why = made.expect_err(&format!("{way} beside {what}"));
            assert!(
                why.to_string().contains("Fix"),
                "{way} beside {what}: {why}"
            );
        }
        assert_eq!(w.layout.scan_states().expect("scans"), before, "{what}");
        assert!(w.store.record(&session("fix")).expect("reads").is_none());
        assert_eq!(created(&w), 0, "{what}");
    }
}

#[test]
fn a_worktree_isnt_made_under_the_name_of_a_main_checkout() {
    let w = World::new();
    w.store.list_repo(&w.vcs.root).expect("lists");
    let name = agent("api");
    let refused = create(w.svc(), &name, &w.vcs.root, None, w.harness());
    assert!(
        matches!(&refused, Err(Error::NamedRepo(NamedRepo::There(repo))) if *repo == w.vcs.root),
        "{refused:?}"
    );
}

#[test]
fn a_name_a_listed_repo_has_says_how_to_free_it_only_when_the_repo_is_gone() {
    let w = World::new();
    let dir = w.vcs.root.path().join("web");
    let web = RepoRoot::new(dir.clone()).expect("absolute");
    w.store.list_repo(&web).expect("lists");
    let refused = || {
        let made = create(w.svc(), &agent("web"), &w.vcs.root, None, w.harness());
        made.expect_err("refused").to_string()
    };
    let at = dir.display();
    assert_eq!(
        refused(),
        format!("the repo {at} has that name but is gone. `agent forget {at}` drops it")
    );
    std::fs::create_dir_all(&dir).expect("creates");
    assert_eq!(refused(), format!("the repo {at} has that name"));
}

#[test]
fn a_worktree_takes_up_what_one_of_exactly_its_name_left() {
    for (what, take) in KEPT {
        let w = World::new();
        take(&w, "fix");
        let topic = on_branch("topic");
        checkout_launch(
            w.svc(),
            &w.vcs.root,
            &topic,
            Some(agent("fix")),
            w.harness(),
        )
        .expect(what);
        assert_eq!(w.layout.scan_states().expect("scans").len(), 1, "{what}");
    }
}

#[test]
fn agents_whose_names_differ_only_in_case_are_each_reached_by_their_own() {
    let w = World::new();
    let worktree = w.existing_worktree("fix");
    let folder = w.own_folder("Fix");
    for (name, path) in [("fix", worktree.path()), ("Fix", folder.path())] {
        attach(w.svc(), &agent(name), None, None, w.harness()).expect("starts");
        let created = w.host.created.lock().expect("lock");
        assert_eq!(created.last().expect("one").pane.cwd(), path, "{name}");
    }
}

fn created(w: &World) -> usize {
    w.host.created.lock().expect("lock").len()
}
