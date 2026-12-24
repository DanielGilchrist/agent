use super::*;
use crate::tenancy::SessionFate;
use crate::testing::Step;

/// The worktree `api` on its branch `fix`, with a record, an activity, a
/// scratch directory and a pin under its name, and no session.
fn worktree(w: &World) -> AgentWorktree {
    w.agent("api", Doing::Idle);
    set_session(w, None);
    let worktree = w.layout.worktree(&w.vcs.root, agent("api"));
    w.vcs.set_head(worktree.path(), Head::Branch(branch("fix")));
    w.vcs.set_created(worktree.path(), &[branch("fix")]);
    w.store.scratch(&session("api")).expect("makes one");
    pin_in(w, "api");
    worktree
}

fn set_session(w: &World, status: Option<SessionStatus>) {
    w.host.sessions.lock().expect("lock").clear();
    if let Some(status) = status {
        w.add_session("api", status);
    }
}

/// Where a session called `api` was launched.
#[derive(Debug, Clone, Copy)]
enum Launched {
    Worktree,
    Main,
    RemovedWorktree,
    SomewhereGone,
    Unknown,
}

impl Launched {
    fn cwd(self, w: &World) -> Option<PathBuf> {
        let main = w.vcs.root.path();
        match self {
            Self::Worktree => Some(w.layout.root().join("api/api")),
            Self::Main => Some(main.to_path_buf()),
            Self::RemovedWorktree => Some(w.layout.root().join("web/api")),
            Self::SomewhereGone => Some(main.with_file_name("moved")),
            Self::Unknown => None,
        }
    }

    fn live(self, w: &World) -> SessionStatus {
        SessionStatus::Live { cwd: self.cwd(w) }
    }
}

/// What the store has under `api`: a record, an activity, a scratch
/// directory and a pin.
fn kept(w: &World) -> [bool; 4] {
    let api = session("api");
    [
        w.store.record(&api).expect("reads").is_some(),
        w.store.activities().expect("reads").contains_key(&api),
        w.store.existing_scratch(&api).expect("reads").is_some(),
        pins(w).contains(&api),
    ]
}

fn sessions(w: &World) -> Vec<SessionInfo> {
    w.host.sessions.lock().expect("lock").clone()
}

fn assert_gone_with_its_branch(w: &World, worktree: &AgentWorktree, removed: &Removed) {
    assert!(
        matches!(removed, Removed::Agent { warnings, branches, .. }
            if warnings.is_empty() && *branches == [branch("fix")]),
        "{removed:?}"
    );
    assert!(!worktree.path().exists());
    assert_eq!(*w.vcs.deleted.lock().expect("lock"), [branch("fix")]);
}

#[test]
fn removing_a_worktree_leaves_a_session_of_its_name_that_isnt_known_to_be_its_own() {
    for status in LAUNCHED {
        for launched in [
            Launched::Main,
            Launched::RemovedWorktree,
            Launched::SomewhereGone,
            Launched::Unknown,
        ] {
            let w = World::new();
            let worktree = worktree(&w);
            set_session(&w, Some(status(launched.cwd(&w))));
            let before = sessions(&w);
            let approved = approved_removal(&w, "api");
            assert_eq!(approved.plan().running(), None);
            assert!(matches!(
                approved.plan().deletes(),
                Deletes::Agent {
                    session: SessionFate::Stays(_),
                    ..
                }
            ));

            let removed = remove(w.svc(), approved).expect("removes");
            assert_gone_with_its_branch(&w, &worktree, &removed);
            assert_eq!(w.journal().steps(), []);
            assert_eq!(sessions(&w), before);
            assert_eq!(kept(&w), [true; 4]);
        }
    }
}

#[test]
fn removing_a_worktree_deletes_its_own_session_and_all_that_is_kept_under_its_name() {
    let delete = Step::Delete(session("api"));
    let kill = Step::Kill(session("api"));
    let [live, exited] = LAUNCHED;
    for (status, steps) in [
        (Some(live), vec![kill, delete.clone()]),
        (Some(exited), vec![delete]),
        (None, vec![]),
    ] {
        let w = World::new();
        let worktree = worktree(&w);
        set_session(&w, status.map(|status| status(Launched::Worktree.cwd(&w))));
        let removed = remove(w.svc(), approved_removal(&w, "api")).expect("removes");
        assert_gone_with_its_branch(&w, &worktree, &removed);
        assert_eq!(w.journal().steps(), steps);
        assert_eq!(sessions(&w), []);
        assert_eq!(kept(&w), [false; 4]);
    }
}

/// Another repo's worktree called `api`, which git is done with.
fn namesake(w: &World) -> PathBuf {
    let other = w.layout.root().join("zoo/api");
    std::fs::create_dir_all(other.join(".git")).expect("creates");
    other
}

#[test]
fn removing_a_worktree_leaves_what_another_of_its_name_needs_and_deletes_only_its_own_session() {
    let delete = Step::Delete(session("api"));
    let kill = Step::Kill(session("api"));
    let [live, exited] = LAUNCHED;
    for (status, steps) in [
        (Some(live), vec![kill, delete.clone()]),
        (Some(exited), vec![delete]),
        (None, vec![]),
    ] {
        let w = World::new();
        let worktree = worktree(&w);
        let other = namesake(&w);
        set_session(&w, status.map(|status| status(Launched::Worktree.cwd(&w))));
        let plan = plan_removal(w.svc(), Removable::Worktree(worktree.clone()))
            .expect("plans")
            .elsewhere()
            .expect("not own");
        let Deletes::Agent {
            session: SessionFate::GoesAlone(shared),
            ..
        } = plan.deletes()
        else {
            panic!("{plan:?}");
        };
        assert_eq!(
            shared.to_string(),
            format!(
                "Any scratch directory stays for the agent of the same name in {}",
                other.display()
            )
        );

        let approved = plan.approve().expect("loses nothing");
        let removed = remove(w.svc(), approved).expect("removes");
        assert_gone_with_its_branch(&w, &worktree, &removed);
        assert!(other.exists());
        assert_eq!(w.journal().steps(), steps);
        assert_eq!(sessions(&w), []);
        assert_eq!(kept(&w), [true; 4]);
    }
}

#[test]
fn a_worktree_of_the_same_name_made_after_the_plan_refuses_the_removal() {
    let w = World::new();
    let worktree = worktree(&w);
    let approved = approved_removal(&w, "api");
    namesake(&w);
    assert!(matches!(
        remove(w.svc(), approved),
        Err(Error::Changed(name)) if name == session("api")
    ));
    assert!(worktree.path().exists());
    assert_eq!(kept(&w), [true; 4]);
}

#[test]
fn a_caller_in_a_repos_session_can_remove_the_worktree_of_the_same_name() {
    let mut w = World::new();
    w.own = Some(session("api"));
    let worktree = worktree(&w);
    set_session(&w, Some(Launched::Main.live(&w)));
    let removed = remove(w.svc(), approved_removal(&w, "api")).expect("removes");
    assert_gone_with_its_branch(&w, &worktree, &removed);
    assert_eq!(w.journal().steps(), []);
    assert_eq!(kept(&w), [true; 4]);
}

#[test]
fn a_session_that_changes_hands_after_the_plan_refuses_the_removal_untouched() {
    let changes = [
        (Some(Launched::Worktree), Some(Launched::Main)),
        (Some(Launched::Worktree), Some(Launched::Unknown)),
        (None, Some(Launched::Main)),
        (Some(Launched::Main), Some(Launched::Worktree)),
        (Some(Launched::Main), None),
        (Some(Launched::Main), Some(Launched::Unknown)),
        (Some(Launched::Unknown), Some(Launched::Worktree)),
    ];
    for (planned, by_then) in changes {
        let w = World::new();
        let worktree = worktree(&w);
        set_session(&w, planned.map(|launched| launched.live(&w)));
        let approved = approved_removal(&w, "api");
        set_session(&w, by_then.map(|launched| launched.live(&w)));
        let before = sessions(&w);
        let refused = remove(w.svc(), approved);
        assert!(
            matches!(&refused, Err(Error::Changed(name)) if *name == session("api")),
            "{planned:?} to {by_then:?}: {refused:?}"
        );
        assert!(worktree.path().exists());
        assert_eq!(*w.vcs.deleted.lock().expect("lock"), []);
        assert_eq!(w.journal().steps(), []);
        assert_eq!(sessions(&w), before);
        assert_eq!(kept(&w), [true; 4]);
    }
}

#[test]
fn a_session_the_caller_came_to_run_in_after_the_plan_is_never_killed() {
    let mut w = World::new();
    w.own = Some(session("api"));
    let worktree = worktree(&w);
    let approved = approved_removal(&w, "api");
    set_session(&w, Some(Launched::Worktree.live(&w)));
    assert!(matches!(
        remove(w.svc(), approved),
        Err(Error::OwnSession(_))
    ));
    assert!(worktree.path().exists());
    assert_eq!(w.journal().steps(), []);
}

#[test]
fn a_session_running_again_once_killed_keeps_the_worktree_and_all_under_the_name() {
    for by_then in [Launched::Main, Launched::Unknown, Launched::Worktree] {
        let w = World::new();
        let worktree = worktree(&w);
        set_session(&w, Some(Launched::Worktree.live(&w)));
        let approved = approved_removal(&w, "api");
        let taken_over = by_then.live(&w);
        *w.host.taken_over.lock().expect("lock") = Some(taken_over.clone());

        let refused = remove(w.svc(), approved);
        assert!(
            matches!(&refused, Err(Error::Changed(name)) if *name == session("api")),
            "{by_then:?}: {refused:?}"
        );
        assert!(worktree.path().exists());
        assert_eq!(*w.vcs.deleted.lock().expect("lock"), []);
        assert_eq!(w.journal().steps(), [Step::Kill(session("api"))]);
        assert_eq!(sessions(&w)[0].status, taken_over);
        assert_eq!(kept(&w), [true; 4]);
    }
}

/// The removal of the session `api` itself, which the worktree of that name
/// has no part in.
fn picked(w: &World) -> Approved {
    let listed = ListedSession::from(&sessions(w)[0]);
    plan_removal(w.svc(), Removable::Session(listed))
        .expect("plans")
        .elsewhere()
        .expect("not own")
        .approve()
        .expect("loses nothing")
}

#[test]
fn a_picked_session_that_isnt_the_one_shown_is_left_alone() {
    let [live, exited] = LAUNCHED;
    for (shown, by_then) in [
        ((live, Launched::Main), None),
        ((live, Launched::Main), Some((live, Launched::Worktree))),
        ((live, Launched::Main), Some((live, Launched::Unknown))),
        ((live, Launched::Main), Some((exited, Launched::Worktree))),
        ((exited, Launched::Main), Some((live, Launched::Main))),
        ((exited, Launched::Unknown), Some((live, Launched::Unknown))),
    ] {
        let w = World::new();
        let worktree = worktree(&w);
        set_session(&w, Some(shown.0(shown.1.cwd(&w))));
        let approved = picked(&w);
        set_session(
            &w,
            by_then.map(|(status, launched)| status(launched.cwd(&w))),
        );
        let before = sessions(&w);

        let refused = remove(w.svc(), approved);
        assert!(
            matches!(&refused, Err(Error::Changed(name)) if *name == session("api")),
            "{before:?}: {refused:?}"
        );
        assert!(worktree.path().exists());
        assert_eq!(w.journal().steps(), []);
        assert_eq!(sessions(&w), before);
        assert_eq!(kept(&w), [true; 4]);
    }
}

#[test]
fn a_picked_session_that_is_as_shown_or_has_exited_since_is_deleted() {
    let [live, exited] = LAUNCHED;
    for (shown, by_then) in [(live, live), (live, exited), (exited, exited)] {
        let w = World::new();
        let worktree = worktree(&w);
        let at_main = Launched::Main.cwd(&w);
        set_session(&w, Some(shown(at_main.clone())));
        let approved = picked(&w);
        set_session(&w, Some(by_then(at_main)));
        let removed = remove(w.svc(), approved).expect("removes");
        assert!(matches!(removed, Removed::Session(name) if name == session("api")));
        assert!(worktree.path().exists());
        assert_eq!(w.journal().steps(), [Step::Delete(session("api"))]);
    }
}

#[test]
fn a_picked_session_the_caller_came_to_run_in_is_never_deleted() {
    let mut w = World::new();
    w.own = Some(session("api"));
    worktree(&w);
    let [_, exited] = LAUNCHED;
    set_session(&w, Some(exited(Launched::Main.cwd(&w))));
    let approved = picked(&w);
    set_session(&w, Some(Launched::Main.live(&w)));
    assert!(matches!(
        remove(w.svc(), approved),
        Err(Error::OwnSession(_))
    ));
    assert_eq!(w.journal().steps(), []);
    assert_eq!(kept(&w), [true; 4]);
}

#[test]
fn a_listed_session_isnt_taken_for_another_of_its_name_when_planning() {
    for (listed, by_then) in [
        (Launched::Main, Some(Launched::Worktree)),
        (Launched::Main, Some(Launched::Unknown)),
        (Launched::Unknown, Some(Launched::Main)),
        (Launched::Main, None),
    ] {
        let w = World::new();
        set_session(&w, Some(listed.live(&w)));
        let shown = Removable::Session(ListedSession::from(&sessions(&w)[0]));
        set_session(&w, by_then.map(|launched| launched.live(&w)));
        let planned = plan_removal(w.svc(), shown);
        assert!(
            matches!(&planned, Err(Error::SessionGone(name)) if *name == session("api")),
            "{listed:?} to {by_then:?}: {planned:?}"
        );
    }
}

#[test]
fn a_session_shown_without_a_worktree_is_removed_as_the_host_listed_it() {
    let w = World::new();
    let root = w.vcs.root.path().to_path_buf();
    let repo = w.vcs.root.name().into_owned();
    w.store.list_repo(&w.vcs.root).expect("lists");
    let [live, exited] = LAUNCHED;
    for (name, status) in [
        (repo.as_str(), live(Some(root.clone()))),
        (repo.as_str(), exited(Some(root.with_file_name("moved")))),
        (repo.as_str(), live(None)),
        ("adopted", live(Some(root.join("sub")))),
        ("orphan", live(Some(root.with_file_name("elsewhere")))),
        ("orphan", exited(None)),
    ] {
        w.host.sessions.lock().expect("lock").clear();
        w.add_session(name, status);
        let (snapshot, _) = snapshot(w.svc()).expect("discovers");
        let shown = snapshot
            .repos()
            .iter()
            .find_map(|repo| repo.entry(&session(name)))
            .expect("shown");
        assert_eq!(
            shown.removable(),
            Some(Removable::Session(ListedSession::from(&sessions(&w)[0])))
        );
    }
}
