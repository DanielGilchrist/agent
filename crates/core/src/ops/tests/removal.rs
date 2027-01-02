use super::*;
use crate::ops::background::kill_within;
use crate::ops::removal::remove_within;
use crate::ports::SurvivorState;
use crate::sessions::{Identity, LaunchId};
use crate::tenancy::{Keeper, ScratchFate, SessionFate};
use crate::testing::{Lurking, Step, Stopping};

/// The worktree `bug` on its branch `fix`, with a record, an activity, a
/// scratch directory and a pin under its name, and no session.
fn worktree(w: &World) -> AgentWorktree {
    w.agent("bug", Doing::Idle);
    set_session(w, None);
    let worktree = w.layout.worktree(&w.vcs.root, agent("bug"));
    w.vcs.set_head(worktree.path(), Head::Branch(branch("fix")));
    w.vcs.set_created(worktree.path(), &[branch("fix")]);
    w.store.scratch(&session("bug")).expect("makes one");
    pin_in(w, "bug");
    worktree
}

fn set_session(w: &World, status: Option<SessionStatus>) {
    w.host.sessions.lock().expect("lock").clear();
    if let Some(status) = status {
        w.add_session("bug", status);
    }
}

/// Where a session called `bug` was launched.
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
            Self::Worktree => Some(w.layout.root().join("api/bug")),
            Self::Main => Some(main.to_path_buf()),
            Self::RemovedWorktree => Some(w.layout.root().join("web/bug")),
            Self::SomewhereGone => Some(main.with_file_name("moved")),
            Self::Unknown => None,
        }
    }

    fn live(self, w: &World) -> SessionStatus {
        SessionStatus::Live { cwd: self.cwd(w) }
    }
}

/// What the store has under `bug`: a record, an activity, a scratch
/// directory and a pin.
fn kept(w: &World) -> [bool; 4] {
    let api = session("bug");
    [
        w.store.record(&api).expect("reads").is_some(),
        w.store.activities().expect("reads").contains_key(&api),
        w.store.existing_scratch(&api).expect("reads").is_some(),
        pins(w).contains(&api),
    ]
}

/// The session `bug` is now from the start `id`.
fn started_as(w: &World, id: &str) {
    for session in w.host.sessions.lock().expect("lock").iter_mut() {
        session.identity = Identity::Start(LaunchId::new(id));
    }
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
            let approved = approved_removal(&w, "bug");
            assert_eq!(approved.plan().kill_only(), None);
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
    let delete = Step::Delete(session("bug"));
    let kill = Step::Kill(session("bug"));
    let [live, exited] = LAUNCHED;
    for (status, steps) in [
        (Some(live), vec![kill, delete.clone()]),
        (Some(exited), vec![delete]),
        (None, vec![]),
    ] {
        let w = World::new();
        let worktree = worktree(&w);
        set_session(&w, status.map(|status| status(Launched::Worktree.cwd(&w))));
        let removed = remove(w.svc(), approved_removal(&w, "bug")).expect("removes");
        assert_gone_with_its_branch(&w, &worktree, &removed);
        assert_eq!(w.journal().steps(), steps);
        assert_eq!(sessions(&w), []);
        assert_eq!(kept(&w), [false; 4]);
    }
}

/// Another repo's worktree called `bug`, which git is done with.
fn namesake(w: &World) -> PathBuf {
    let other = w.layout.root().join("zoo/bug");
    std::fs::create_dir_all(other.join(".git")).expect("creates");
    other
}

#[test]
fn removing_a_worktree_leaves_what_another_of_its_name_needs_and_deletes_only_its_own_session() {
    let delete = Step::Delete(session("bug"));
    let kill = Step::Kill(session("bug"));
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
        let unknown = status.is_none();
        assert_eq!(kept(&w), [unknown, unknown, true, unknown]);
    }
}

#[test]
fn a_worktree_of_the_same_name_made_after_the_plan_refuses_the_removal() {
    let w = World::new();
    let worktree = worktree(&w);
    let approved = approved_removal(&w, "bug");
    namesake(&w);
    assert!(matches!(
        remove(w.svc(), approved),
        Err(Error::Changed(name)) if name == session("bug")
    ));
    assert!(worktree.path().exists());
    assert_eq!(kept(&w), [true; 4]);
}

#[test]
fn a_caller_in_a_repos_session_can_remove_the_worktree_of_the_same_name() {
    let mut w = World::new();
    w.own = Some(session("bug"));
    let worktree = worktree(&w);
    set_session(&w, Some(Launched::Main.live(&w)));
    let removed = remove(w.svc(), approved_removal(&w, "bug")).expect("removes");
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
        let approved = approved_removal(&w, "bug");
        set_session(&w, by_then.map(|launched| launched.live(&w)));
        let before = sessions(&w);
        let refused = remove(w.svc(), approved);
        assert!(
            matches!(&refused, Err(Error::Changed(name)) if *name == session("bug")),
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
    let worktree = worktree(&w);
    let approved = approved_removal(&w, "bug");
    w.own = Some(session("bug"));
    set_session(&w, Some(Launched::Worktree.live(&w)));
    assert!(matches!(remove(w.svc(), approved), Err(Error::Changed(_))));
    assert!(worktree.path().exists());
    assert_eq!(w.journal().steps(), []);
}

#[test]
fn a_session_running_again_once_killed_keeps_the_worktree_and_all_under_the_name() {
    for by_then in [Launched::Main, Launched::Unknown, Launched::Worktree] {
        let w = World::new();
        let worktree = worktree(&w);
        set_session(&w, Some(Launched::Worktree.live(&w)));
        let approved = approved_removal(&w, "bug");
        let taken_over = by_then.live(&w);
        *w.host.taken_over.lock().expect("lock") = Some(taken_over.clone());

        let refused = remove(w.svc(), approved);
        assert!(
            matches!(&refused, Err(Error::Changed(name)) if *name == session("bug")),
            "{by_then:?}: {refused:?}"
        );
        assert!(worktree.path().exists());
        assert_eq!(*w.vcs.deleted.lock().expect("lock"), []);
        assert_eq!(w.journal().steps(), [Step::Kill(session("bug"))]);
        assert_eq!(sessions(&w)[0].status, taken_over);
        assert_eq!(kept(&w), [true; 4]);
    }
}

/// The removal of the session `bug` itself, which the worktree of that name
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
            matches!(&refused, Err(Error::Changed(name)) if *name == session("bug")),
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
        assert!(matches!(removed, Removed::Session { name, .. } if name == session("bug")));
        assert!(worktree.path().exists());
        let kill = Step::Kill(session("bug"));
        let was_running = matches!(by_then(None), SessionStatus::Live { .. });
        assert_eq!(
            w.journal().steps(),
            was_running
                .then_some(kill)
                .into_iter()
                .chain([Step::Delete(session("bug"))])
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn a_picked_session_the_caller_came_to_run_in_is_never_deleted() {
    let mut w = World::new();
    worktree(&w);
    let [_, exited] = LAUNCHED;
    set_session(&w, Some(exited(Launched::Main.cwd(&w))));
    let approved = picked(&w);
    w.own = Some(session("bug"));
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
            matches!(&planned, Err(Error::SessionGone(name)) if *name == session("bug")),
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
            Ok(Removable::Session(ListedSession::from(&sessions(&w)[0])))
        );
    }
}

const IDLE: Lurking = Lurking::Survivor(SurvivorState::Idle);
const BUSY: Lurking = Lurking::Survivor(SurvivorState::Busy);

/// [`worktree`], last launched into a conversation of its own.
fn conversing(w: &World) -> AgentWorktree {
    let worktree = worktree(w);
    w.converses("bug");
    worktree
}

/// The session `bug`, launched in the repo's main checkout, with a record
/// and a scratch directory and no worktree.
fn lone(w: &World, status: fn(Option<PathBuf>) -> SessionStatus) {
    set_session(w, Some(status(Launched::Main.cwd(w))));
    w.converses("bug");
    w.store.scratch(&session("bug")).expect("makes one");
}

fn stop_at(path: &Path) -> Step {
    Step::Stop(path.to_path_buf())
}

fn lurkers(w: &World) -> usize {
    w.harnesses.0.survivors.lock().expect("lock").len()
}

#[test]
fn killing_an_agent_stops_the_background_session_its_terminal_left() {
    for after in [0, 2] {
        let w = World::new();
        let at = w.agent("bug", Doing::Idle);
        w.converses("bug");
        let state = SurvivorState::Busy;
        w.harnesses
            .0
            .lurk(at.cwd(), Lurking::Appears { after, state });
        kill_within(w.svc(), &running(&w, "bug").into(), NOW).expect("kills");
        assert_eq!(
            w.journal().steps(),
            [Step::Kill(session("bug")), stop_at(at.cwd())]
        );
        assert_eq!(lurkers(&w), 0);
    }
}

#[test]
fn a_background_session_that_cant_be_stopped_is_the_error_of_a_kill_that_ended_the_session() {
    type Arrange = fn(&World, &Path);
    let reasons: [(Arrange, &str); 3] = [
        (
            |w, at| {
                w.harnesses.0.lurk(at, IDLE);
                w.harnesses.0.lookup_fails.store(true, Ordering::SeqCst);
            },
            "reading the registry: unreadable",
        ),
        (
            |w, at| {
                w.harnesses.0.lurk(at, IDLE);
                *w.harnesses.0.stop.lock().expect("lock") = Stopping::Ignored;
            },
            "fake is still running for bug after it was stopped",
        ),
        (
            |w, at| {
                let state = SurvivorState::Idle;
                w.harnesses.0.lurk(at, Lurking::Interactive(state));
            },
            "fake for bug is still in a terminal",
        ),
    ];
    for (arrange, why) in reasons {
        let w = World::new();
        let at = w.agent("bug", Doing::Idle);
        w.converses("bug");
        arrange(&w, at.cwd());
        let error =
            kill_within(w.svc(), &running(&w, "bug").into(), NOW).expect_err("left running");
        assert_eq!(error.to_string(), why);
        assert_eq!(w.journal().steps()[0], Step::Kill(session("bug")));
        assert!(matches!(
            sessions(&w)[0].status,
            SessionStatus::Exited { .. }
        ));
    }
}

#[test]
fn a_kill_looks_only_for_a_conversation_known_to_be_the_agents_own() {
    let at = TranscriptRef::new("/t/bug");
    let id = World::new().harness().id().clone();
    let unlaunched = AgentRecord::new(id.clone(), None);
    let unrecorded = unlaunched.clone().launched_unrecorded();
    for (record, looks) in [
        (unlaunched.clone(), false),
        (unrecorded, false),
        (unlaunched.launched_into(at.clone()), true),
    ] {
        let w = World::new();
        let agent = w.agent("bug", Doing::Idle);
        let mut records = w.store.records.lock().expect("lock");
        records.insert(session("bug"), record);
        drop(records);
        w.harnesses.0.lurk(agent.cwd(), IDLE);
        kill_within(w.svc(), &running(&w, "bug").into(), NOW).expect("kills");
        let looked_for = w.harnesses.0.looked_for.lock().expect("lock");
        assert_eq!(!looked_for.is_empty(), looks);
        assert_eq!(lurkers(&w), usize::from(!looks));
        assert!(looked_for.iter().all(
            |own| matches!(own, OwnConversation::Last { current, .. } if current.current.at == at)
        ));
    }
}

#[test]
fn removing_an_agent_stops_its_background_session_before_the_last_look_at_its_worktree() {
    for status in LAUNCHED {
        let w = World::new();
        let worktree = conversing(&w);
        set_session(&w, Some(status(Launched::Worktree.cwd(&w))));
        w.harnesses.0.lurk(worktree.path(), IDLE);
        let approved = approved_removal(&w, "bug");
        assert_eq!(
            *approved.plan().background(),
            BackgroundFate::Stops(SurvivorState::Idle)
        );
        *w.vcs.dirtied_by_stop.lock().expect("lock") = Some(w.journal().clone());
        let refused = remove_within(w.svc(), approved, NOW);
        assert_eq!(lurkers(&w), 0);
        assert!(matches!(refused, Err(Error::Hazards(_))), "{refused:?}");
        assert!(worktree.path().exists());
        assert_eq!(kept(&w), [true; 4]);
    }
}

#[test]
fn a_removal_that_would_stop_more_than_was_shown_is_refused_untouched() {
    for status in LAUNCHED {
        for (shown, by_then, refused) in [
            (None, Some(IDLE), true),
            (None, Some(BUSY), true),
            (Some(IDLE), Some(BUSY), true),
            (Some(BUSY), Some(IDLE), false),
            (Some(IDLE), None, false),
        ] {
            let w = World::new();
            let worktree = conversing(&w);
            set_session(&w, Some(status(Launched::Worktree.cwd(&w))));
            let lurk = |lurking: Option<Lurking>| match lurking {
                Some(lurking) => w.harnesses.0.lurk(worktree.path(), lurking),
                None => w.harnesses.0.survivors.lock().expect("lock").clear(),
            };
            lurk(shown);
            let approved = approved_removal(&w, "bug");
            lurk(by_then);
            let done = remove_within(w.svc(), approved, NOW);
            if refused {
                assert!(matches!(done, Err(Error::Changed(_))), "{done:?}");
                assert_eq!(w.journal().steps(), []);
                assert_eq!(kept(&w), [true; 4]);
            } else {
                assert!(matches!(done, Ok(Removed::Agent { .. })), "{done:?}");
                assert_eq!(lurkers(&w), 0);
            }
            assert_eq!(worktree.path().exists(), refused);
        }
    }
}

#[test]
fn an_agent_whose_background_session_wont_stop_stays() {
    for how in [Stopping::Fails, Stopping::Ignored] {
        for status in LAUNCHED {
            let w = World::new();
            let worktree = conversing(&w);
            set_session(&w, Some(status(Launched::Worktree.cwd(&w))));
            w.harnesses.0.lurk(worktree.path(), IDLE);
            *w.harnesses.0.stop.lock().expect("lock") = how;
            let done = remove_within(w.svc(), approved_removal(&w, "bug"), NOW);
            assert!(
                matches!(done, Err(Error::Harness(_) | Error::Survives { .. })),
                "{done:?}"
            );
            assert!(worktree.path().exists());
            assert_eq!(kept(&w), [true; 4]);

            let w = World::new();
            lone(&w, status);
            w.harnesses.0.lurk(w.vcs.root.path(), IDLE);
            *w.harnesses.0.stop.lock().expect("lock") = how;
            remove_within(w.svc(), picked(&w), NOW).expect_err("still running");
            assert_eq!(sessions(&w).len(), 1);
            assert!(kept(&w)[0] && kept(&w)[2]);
        }
    }
}

#[test]
fn an_agent_whose_background_session_cant_be_looked_for_or_is_in_a_terminal_isnt_offered_removal() {
    let w = World::new();
    let worktree = conversing(&w);
    let plan = || plan_removal(w.svc(), Removable::Worktree(worktree.clone()));
    let lurking = Lurking::Interactive(SurvivorState::Idle);
    w.harnesses.0.lurk(worktree.path(), lurking);
    assert!(matches!(plan(), Err(Error::StillInTerminal { .. })));
    w.harnesses.0.lookup_fails.store(true, Ordering::SeqCst);
    assert!(matches!(plan(), Err(Error::Harness(_))));
}

#[test]
fn a_conversation_open_in_another_directorys_terminal_is_left_and_doesnt_keep_the_agent() {
    for status in LAUNCHED {
        let w = World::new();
        let worktree = conversing(&w);
        set_session(&w, Some(status(Launched::Worktree.cwd(&w))));
        w.harnesses.0.lurk(worktree.path(), Lurking::Elsewhere);
        remove_within(w.svc(), approved_removal(&w, "bug"), NOW).expect("removes");
        assert_eq!(lurkers(&w), 1);
        assert!(!worktree.path().exists());
    }
}

#[test]
fn a_background_session_that_may_be_another_agents_of_the_name_is_never_stopped() {
    let main: fn(&World) = |w| set_session(w, Some(Launched::Main.live(w)));
    let shared: fn(&World) = |w| {
        namesake(w);
    };
    for arrange in [main, shared] {
        let w = World::new();
        let worktree = conversing(&w);
        w.harnesses.0.lurk(worktree.path(), BUSY);
        arrange(&w);
        let approved = plan_removal(w.svc(), Removable::Worktree(worktree))
            .expect("plans")
            .elsewhere()
            .expect("not own")
            .approve()
            .expect("loses nothing");
        assert_eq!(*approved.plan().background(), BackgroundFate::Unknown);
        remove_within(w.svc(), approved, NOW).expect("removes");
        assert_eq!(w.journal().steps(), []);
        assert_eq!(lurkers(&w), 1);
    }
}

#[test]
fn removing_a_session_with_no_worktree_stops_its_background_session_and_deletes_its_scratch() {
    for status in LAUNCHED {
        let w = World::new();
        lone(&w, status);
        let root = w.vcs.root.path().to_path_buf();
        w.harnesses.0.lurk(&root, BUSY);
        let approved = picked(&w);
        assert_eq!(
            *approved.plan().background(),
            BackgroundFate::Stops(SurvivorState::Busy)
        );
        let scratch = &ScratchFate::Goes;
        assert_eq!(approved.plan().deletes(), Deletes::Session { scratch });

        remove_within(w.svc(), approved, NOW).expect("removes");
        let steps = w.journal().steps();
        assert!(steps.ends_with(&[stop_at(&root), Step::Delete(session("bug"))]));
        assert_eq!(kept(&w), [false; 4]);
        assert!(root.exists());
    }
}

/// A main checkout of another repo, called `name`.
fn listed_repo(w: &World, name: &str) -> PathBuf {
    let path = w.vcs.root.path().with_file_name(name);
    std::fs::create_dir_all(&path).expect("creates");
    let root = RepoRoot::new(path.clone()).expect("absolute");
    w.store.list_repo(&root).expect("lists");
    let mut others = w.vcs.other_repos.lock().expect("lock");
    others.insert(path.clone(), root);
    path
}

#[test]
fn a_scratch_directory_another_checkout_of_the_name_needs_stays_with_a_removed_session() {
    let worktree: fn(&World) -> PathBuf = namesake;
    let main: fn(&World) -> PathBuf = |w| listed_repo(w, "bug");
    let [live, _] = LAUNCHED;
    for arrange in [worktree, main] {
        let w = World::new();
        lone(&w, live);
        let other = arrange(&w);
        let approved = picked(&w);
        let Deletes::Session {
            scratch: ScratchFate::Stays(Keeper::Namesake(shared)),
        } = approved.plan().deletes()
        else {
            panic!("{:?}", approved.plan().deletes());
        };
        assert_eq!(*shared, other);
        remove_within(w.svc(), approved, NOW).expect("removes");
        assert!(kept(&w)[2]);
    }
}

#[test]
fn a_checkout_of_the_name_made_after_the_plan_refuses_the_removal_of_its_session() {
    let w = World::new();
    let [live, _] = LAUNCHED;
    lone(&w, live);
    let approved = picked(&w);
    namesake(&w);
    let refused = remove_within(w.svc(), approved, NOW);
    assert!(matches!(refused, Err(Error::Changed(_))), "{refused:?}");
    assert_eq!(w.journal().steps(), []);
    assert!(kept(&w)[2]);
}

/// Whether removing the worktree `bug`, which has no session, leaves all
/// that is kept under its name.
fn leaves_what_is_kept(arrange: impl FnOnce(&World)) -> bool {
    let w = World::new();
    let worktree = conversing(&w);
    w.harnesses.0.lurk(worktree.path(), IDLE);
    arrange(&w);
    let approved = plan_removal(w.svc(), Removable::Worktree(worktree))
        .expect("plans")
        .elsewhere()
        .expect("not own")
        .approve()
        .expect("loses nothing");
    remove_within(w.svc(), approved, NOW).expect("removes");
    let [record, activity, scratch, pin] = kept(&w);
    assert_eq!([activity, scratch, pin], [record; 3]);
    assert_eq!(lurkers(&w), usize::from(record));
    record
}

/// Lists a repo called `name` whose directory is gone.
fn unmounted(w: &World, name: &str) {
    let gone = listed_repo(w, name);
    w.vcs.not_repos.lock().expect("lock").push(gone);
}

#[test]
fn a_main_checkout_or_worktree_of_the_name_in_any_case_or_one_that_cant_be_read_keeps_its_own() {
    let worktree = |name: &'static str| {
        move |w: &World| {
            let other = w.layout.root().join("zoo").join(name);
            std::fs::create_dir_all(other.join(".git")).expect("creates");
        }
    };
    let main = |name: &'static str| move |w: &World| drop(listed_repo(w, name));
    let gone = |name: &'static str| move |w: &World| unmounted(w, name);
    for name in ["bug", "BUG"] {
        assert!(leaves_what_is_kept(worktree(name)));
        assert!(leaves_what_is_kept(main(name)));
        assert!(leaves_what_is_kept(gone(name)));
    }
    assert!(!leaves_what_is_kept(worktree("bug-2")));
    assert!(!leaves_what_is_kept(main("bugs")));
    assert!(!leaves_what_is_kept(gone("bugs")));
}

#[test]
fn a_removed_sessions_scratch_stays_while_a_repo_that_may_have_the_name_cant_be_read() {
    let w = World::new();
    let [live, _] = LAUNCHED;
    lone(&w, live);
    unmounted(&w, "bug");
    let approved = picked(&w);
    assert!(matches!(
        approved.plan().deletes(),
        Deletes::Session {
            scratch: ScratchFate::Stays(Keeper::Unread(_))
        }
    ));
    remove_within(w.svc(), approved, NOW).expect("removes");
    assert_eq!(sessions(&w), []);
    let [record, _, scratch, _] = kept(&w);
    assert_eq!([record, scratch], [false, true]);
}

#[test]
fn killing_a_session_that_is_gone_or_was_launched_elsewhere_stops_nothing_and_says_so() {
    let gone: fn(&World) = |w| set_session(w, None);
    let elsewhere: fn(&World) = |w| set_session(w, Some(Launched::Main.live(w)));
    for change in [gone, elsewhere] {
        let w = World::new();
        let worktree = conversing(&w);
        set_session(&w, Some(Launched::Worktree.live(&w)));
        w.harnesses.0.lurk(worktree.path(), IDLE);
        let kill = running(&w, "bug").into();
        change(&w);
        let error = kill_within(w.svc(), &kill, NOW).expect_err("not the one shown");
        assert_eq!(
            error.to_string(),
            "bug changed since it was shown. Check it again"
        );
        assert_eq!(w.journal().steps(), []);
        assert_eq!(lurkers(&w), 1);
    }
}

/// `other` was last launched into the conversation of `bug`.
fn shares_its_conversation(w: &World, other: &str) {
    let mut records = w.store.records.lock().expect("lock");
    let theirs = records[&session("bug")].clone();
    records.insert(session(other), theirs);
}

#[test]
fn a_background_session_of_a_conversation_another_agent_is_in_too_is_left_and_said_to_be() {
    let stays = BackgroundFate::Stays(session("other"));
    for lurking in [IDLE, Lurking::Interactive(SurvivorState::Busy)] {
        for status in LAUNCHED {
            let w = World::new();
            let worktree = conversing(&w);
            shares_its_conversation(&w, "other");
            set_session(&w, Some(status(Launched::Worktree.cwd(&w))));
            w.harnesses.0.lurk(worktree.path(), lurking);
            let approved = approved_removal(&w, "bug");
            assert_eq!(*approved.plan().background(), stays);
            let removed = remove_within(w.svc(), approved, NOW).expect("removes");
            assert!(matches!(removed, Removed::Agent { background, .. } if background == stays));
            assert_eq!(lurkers(&w), 1);
        }
        let w = World::new();
        let worktree = conversing(&w);
        shares_its_conversation(&w, "other");
        set_session(&w, Some(Launched::Worktree.live(&w)));
        w.harnesses.0.lurk(worktree.path(), lurking);
        let did = kill_within(w.svc(), &running(&w, "bug").into(), NOW).expect("kills");
        assert_eq!(did, stays);
        assert_eq!(w.journal().steps(), [Step::Kill(session("bug"))]);
    }
}

#[test]
fn an_agent_that_was_once_in_the_conversation_but_moved_on_doesnt_keep_its_background_session() {
    let w = World::new();
    let worktree = conversing(&w);
    shares_its_conversation(&w, "other");
    let moved = Activity::next(
        None,
        Reported::main(MainEvent::Prompted(Input::User("go".into())))
            .at_transcript(Some(TranscriptRef::new("/t/other"))),
        SystemTime::UNIX_EPOCH,
    );
    let mut activities = w.store.activities.lock().expect("lock");
    activities.insert(session("other"), moved);
    drop(activities);
    w.harnesses.0.lurk(worktree.path(), IDLE);
    remove_within(w.svc(), approved_removal(&w, "bug"), NOW).expect("removes");
    assert_eq!(lurkers(&w), 0);
}

#[test]
fn a_stop_that_leaves_the_conversation_open_in_another_directorys_terminal_is_done_at_once() {
    let w = World::new();
    let worktree = conversing(&w);
    w.harnesses.0.lurk(worktree.path(), IDLE);
    *w.harnesses.0.stop.lock().expect("lock") = Stopping::LeavesElsewhere;
    let approved = approved_removal(&w, "bug");
    let looks = || w.harnesses.0.looked_for.lock().expect("lock").len();
    let planned = looks();
    remove_within(w.svc(), approved, NOW).expect("removes");
    assert!(!worktree.path().exists());
    assert_eq!(looks() - planned, 3, "before, to stop it, and once after");
}

#[test]
fn the_scratch_directory_of_a_session_whose_conversation_isnt_known_stays_and_the_plan_says_so() {
    let w = World::new();
    let [_, exited] = LAUNCHED;
    lone(&w, exited);
    launched_by_an_older_binary(&w);
    let approved = picked(&w);
    let scratch = &ScratchFate::MayBeInUse;
    assert_eq!(approved.plan().deletes(), Deletes::Session { scratch });
    assert_eq!(*approved.plan().background(), BackgroundFate::Unknown);
    remove_within(w.svc(), approved, NOW).expect("removes");
    assert_eq!(sessions(&w), []);
    assert_eq!(kept(&w), [false, false, true, false]);
}

fn launched_by_an_older_binary(w: &World) {
    let older = AgentRecord::new(w.harness().id().clone(), None).launched_unrecorded();
    let mut records = w.store.records.lock().expect("lock");
    records.insert(session("bug"), older);
}

#[test]
fn a_worktree_agent_whose_conversation_isnt_known_is_removed_and_keeps_its_scratch_directory() {
    let [live, exited] = LAUNCHED;
    for status in [Some(live), Some(exited), None] {
        let w = World::new();
        let worktree = worktree(&w);
        launched_by_an_older_binary(&w);
        w.harnesses.0.lurk(worktree.path(), BUSY);
        set_session(&w, status.map(|status| status(Launched::Worktree.cwd(&w))));
        let approved = approved_removal(&w, "bug");
        assert_eq!(*approved.plan().background(), BackgroundFate::Unknown);
        assert!(matches!(
            approved.plan().deletes(),
            Deletes::Agent {
                session: SessionFate::GoesButScratch,
                ..
            }
        ));
        let removed = remove_within(w.svc(), approved, NOW).expect("removes");
        assert!(matches!(
            removed,
            Removed::Agent {
                background: BackgroundFate::Unknown,
                ..
            }
        ));
        assert!(!worktree.path().exists());
        assert_eq!(lurkers(&w), 1);
        assert_eq!(kept(&w), [false, false, true, false]);
    }
}

#[test]
fn nothing_is_said_to_stay_for_an_agent_under_a_shared_name_that_was_never_launched() {
    let w = World::new();
    let worktree = worktree(&w);
    namesake(&w);
    w.store.records.lock().expect("lock").clear();
    let approved = plan_removal(w.svc(), Removable::Worktree(worktree))
        .expect("plans")
        .elsewhere()
        .expect("not own")
        .approve()
        .expect("loses nothing");
    assert_eq!(*approved.plan().background(), BackgroundFate::NoneFound);
}

#[test]
fn a_scratch_directory_goes_with_a_moved_repos_session_only_when_no_other_has_the_name() {
    let [_, exited] = LAUNCHED;
    for (others, alone) in [(0, true), (1, false)] {
        let w = World::new();
        let old = w.vcs.root.path().with_file_name("old").join("bug");
        set_session(&w, Some(exited(Some(old))));
        w.converses("bug");
        w.store.scratch(&session("bug")).expect("makes one");
        listed_repo(&w, "bug");
        if others == 1 {
            namesake(&w);
        }
        let approved = picked(&w);
        assert_eq!(
            matches!(
                approved.plan().deletes(),
                Deletes::Session {
                    scratch: ScratchFate::Goes
                }
            ),
            alone,
            "{:?}",
            approved.plan().deletes()
        );
        remove_within(w.svc(), approved, NOW).expect("removes");
        let [record, _, scratch, _] = kept(&w);
        assert_eq!([record, scratch], [false, !alone]);
    }
}

#[test]
fn an_agent_whose_harness_isnt_available_isnt_offered_removal() {
    let w = World::new();
    let worktree = conversing(&w);
    let at = TranscriptRef::new("/t/bug");
    let other = AgentRecord::new("other".parse().expect("parses"), None).launched_into(at);
    let mut records = w.store.records.lock().expect("lock");
    records.insert(session("bug"), other);
    drop(records);
    let planned = plan_removal(w.svc(), Removable::Worktree(worktree));
    assert!(matches!(planned, Err(Error::UnknownHarness(_))));
    set_session(&w, Some(Launched::Worktree.live(&w)));
    let killed = kill_within(w.svc(), &running(&w, "bug").into(), NOW);
    assert!(matches!(killed, Err(Error::UnknownHarness(_))));
}

#[test]
fn a_removal_of_a_session_that_fails_part_way_leaves_it_listed_to_be_tried_again() {
    for status in LAUNCHED {
        let w = World::new();
        lone(&w, status);
        w.store.scratch_fails.store(true, Ordering::SeqCst);
        remove_within(w.svc(), picked(&w), NOW).expect_err("can't delete it");
        assert_eq!(sessions(&w).len(), 1);
        assert!(kept(&w)[2]);

        w.store.scratch_fails.store(false, Ordering::SeqCst);
        remove_within(w.svc(), picked(&w), NOW).expect("removes");
        assert_eq!(sessions(&w), []);
        assert_eq!(kept(&w), [false; 4]);
    }
}

#[test]
fn an_agent_removing_itself_from_its_own_background_session_is_handed_over() {
    let [_, exited] = LAUNCHED;
    let mut w = World::new();
    w.own = Some(session("bug"));
    let worktree = conversing(&w);
    w.harnesses.0.lurk(worktree.path(), BUSY);
    for session in [None, Some(exited(Launched::Worktree.cwd(&w)))] {
        set_session(&w, session);
        let planned = plan_removal(w.svc(), Removable::Worktree(worktree.clone()));
        assert!(matches!(planned, Ok(Planned::Own(_))), "{planned:?}");
    }
    set_session(&w, Some(exited(Launched::Main.cwd(&w))));
    let listed = ListedSession::from(&sessions(&w)[0]);
    let planned = plan_removal(w.svc(), Removable::Session(listed));
    assert!(matches!(planned, Ok(Planned::Own(_))), "{planned:?}");
}

#[test]
fn removing_the_callers_own_session_is_refused_when_what_was_shown_changed() {
    type Change = fn(&World);
    let changes: [(&str, Change, bool); 4] = [
        ("nothing", |_| (), false),
        ("another start", |w| started_as(w, "another"), true),
        (
            "no scratch directory",
            |w| w.store.scratches.lock().expect("lock").clear(),
            true,
        ),
        (
            "a background session",
            |w| {
                let at = Launched::Main.cwd(w).expect("known");
                w.harnesses.0.lurk(&at, IDLE);
            },
            true,
        ),
    ];
    for (what, change, refused) in changes {
        let mut w = World::new();
        lone(&w, |cwd| SessionStatus::Live { cwd });
        w.own = Some(session("bug"));
        let listed = ListedSession::from(&sessions(&w)[0]);
        let planned = plan_removal(w.svc(), Removable::Session(listed));
        let Ok(Planned::Own(own)) = planned else {
            panic!("{planned:?}");
        };
        change(&w);
        let looked = own.plan().look_again(w.svc(), &[]);
        assert_eq!(
            matches!(looked, Err(Error::Changed(_))),
            refused,
            "{what}: {looked:?}"
        );
        assert_eq!(looked.is_ok(), !refused, "{what}: {looked:?}");
    }
}

#[test]
fn killing_only_the_session_of_a_removal_stops_no_more_than_the_removal_said() {
    for (shown, by_then, refused) in [
        (None, Some(IDLE), true),
        (Some(IDLE), Some(BUSY), true),
        (Some(BUSY), Some(IDLE), false),
    ] {
        let w = World::new();
        let worktree = conversing(&w);
        set_session(&w, Some(Launched::Worktree.live(&w)));
        if let Some(shown) = shown {
            w.harnesses.0.lurk(worktree.path(), shown);
        }
        let kill = approved_removal(&w, "bug").plan().kill_only();
        if let Some(by_then) = by_then {
            w.harnesses.0.lurk(worktree.path(), by_then);
        }
        let done = kill_within(w.svc(), &kill.expect("live"), NOW);
        if refused {
            assert!(matches!(done, Err(Error::Changed(_))), "{done:?}");
            assert_eq!(w.journal().steps(), []);
        } else {
            done.expect("kills");
            assert_eq!(lurkers(&w), 0);
        }
        assert!(worktree.path().exists());
    }
}

#[test]
fn a_picked_session_made_again_in_the_same_directory_is_left_alone() {
    for shown in LAUNCHED {
        for by_then in LAUNCHED {
            let w = World::new();
            lone(&w, shown);
            started_as(&w, "shown");
            let approved = picked(&w);
            lone(&w, by_then);
            started_as(&w, "another");
            let before = sessions(&w);
            let refused = remove(w.svc(), approved);
            assert!(matches!(refused, Err(Error::Changed(_))), "{refused:?}");
            assert_eq!(w.journal().steps(), []);
            assert_eq!(sessions(&w), before);
            assert!(kept(&w)[0] && kept(&w)[2]);
        }
    }
}

#[test]
fn a_picked_session_made_again_once_it_was_killed_keeps_all_under_its_name() {
    let [live, exited] = LAUNCHED;
    let w = World::new();
    lone(&w, live);
    started_as(&w, "shown");
    let approved = picked(&w);
    *w.host.taken_over.lock().expect("lock") = Some(exited(Launched::Main.cwd(&w)));
    let refused = remove(w.svc(), approved);
    assert!(matches!(refused, Err(Error::Changed(_))), "{refused:?}");
    assert_eq!(w.journal().steps(), [Step::Kill(session("bug"))]);
    assert_eq!(sessions(&w).len(), 1);
    assert!(kept(&w)[0] && kept(&w)[2]);
}

#[test]
fn a_kill_of_a_session_made_again_since_it_was_shown_is_refused() {
    let [live, _] = LAUNCHED;
    let w = World::new();
    lone(&w, live);
    started_as(&w, "shown");
    let unlooked = running(&w, "bug").into();
    let looked = picked(&w).plan().kill_only().expect("live");
    started_as(&w, "another");
    for kill in [unlooked, looked] {
        let refused = kill_within(w.svc(), &kill, NOW);
        assert!(matches!(refused, Err(Error::Changed(_))), "{refused:?}");
    }
    assert_eq!(w.journal().steps(), []);
}

#[test]
fn a_listed_session_isnt_taken_for_one_made_again_in_the_same_directory_when_planning() {
    let [live, _] = LAUNCHED;
    let w = World::new();
    lone(&w, live);
    started_as(&w, "shown");
    let shown = Removable::Session(ListedSession::from(&sessions(&w)[0]));
    started_as(&w, "another");
    let planned = plan_removal(w.svc(), shown);
    assert!(matches!(planned, Err(Error::SessionGone(_))), "{planned:?}");
}

#[test]
fn a_worktrees_session_that_isnt_the_one_shown_refuses_the_removal_untouched() {
    let [live, exited] = LAUNCHED;
    for (shown, by_then) in [
        (None, (live, "another")),
        (None, (exited, "another")),
        (Some(live), (live, "another")),
        (Some(live), (exited, "another")),
        (Some(exited), (exited, "another")),
        (Some(exited), (live, "shown")),
    ] {
        let w = World::new();
        let worktree = worktree(&w);
        let own = |status: fn(Option<PathBuf>) -> SessionStatus| status(Launched::Worktree.cwd(&w));
        set_session(&w, shown.map(own));
        started_as(&w, "shown");
        let approved = approved_removal(&w, "bug");
        set_session(&w, Some(own(by_then.0)));
        started_as(&w, by_then.1);
        let before = sessions(&w);
        let refused = remove(w.svc(), approved);
        assert!(matches!(refused, Err(Error::Changed(_))), "{refused:?}");
        assert!(worktree.path().exists());
        assert_eq!(w.journal().steps(), []);
        assert_eq!(sessions(&w), before);
        assert_eq!(kept(&w), [true; 4]);
    }
}

#[test]
fn a_worktrees_session_that_exited_or_went_since_it_was_shown_doesnt_keep_the_worktree() {
    let [live, exited] = LAUNCHED;
    for (shown, by_then) in [(live, Some(exited)), (live, None), (exited, None)] {
        let w = World::new();
        let worktree = worktree(&w);
        let own = |status: fn(Option<PathBuf>) -> SessionStatus| status(Launched::Worktree.cwd(&w));
        set_session(&w, Some(own(shown)));
        let approved = approved_removal(&w, "bug");
        set_session(&w, by_then.map(own));
        let removed = remove(w.svc(), approved).expect("removes");
        assert_gone_with_its_branch(&w, &worktree, &removed);
        assert_eq!(sessions(&w), []);
        assert_eq!(kept(&w), [false; 4]);
    }
}

#[test]
fn a_session_started_between_the_last_look_and_the_cleanup_keeps_all_under_its_name() {
    let [_, exited] = LAUNCHED;
    let refused = |w: &World, approved| {
        w.host.started_first.store(true, Ordering::SeqCst);
        let refused = remove(w.svc(), approved);
        assert!(matches!(refused, Err(Error::Changed(_))), "{refused:?}");
        assert_eq!(w.journal().steps(), []);
        assert_eq!(sessions(w)[0].status.presence(), Presence::Live);
    };
    let w = World::new();
    lone(&w, exited);
    refused(&w, picked(&w));
    assert!(kept(&w)[0] && kept(&w)[2]);

    let w = World::new();
    let worktree = worktree(&w);
    set_session(&w, Some(exited(Launched::Worktree.cwd(&w))));
    refused(&w, approved_removal(&w, "bug"));
    assert!(worktree.path().exists());
    assert_eq!(kept(&w), [true; 4]);
}

#[test]
fn a_start_with_no_session_shown_keeps_all_under_its_name_once_its_record_is_stored() {
    let w = World::new();
    let worktree = worktree(&w);
    let approved = approved_removal(&w, "bug");
    let record = w
        .store
        .record(&session("bug"))
        .expect("reads")
        .expect("one");
    let started = record.relaunched(Some("go".parse().expect("a prompt")));
    *w.store.overtaking.lock().expect("lock") = Some(started);
    let removed = remove(w.svc(), approved).expect("removes the worktree");
    let Removed::Agent { warnings, .. } = removed else {
        panic!("{removed:?}");
    };
    assert_eq!(
        warnings,
        ["forgetting the agent: bug changed since it was shown. Check it again"]
    );
    assert!(!worktree.path().exists());
    assert_eq!(kept(&w), [true; 4]);
}

#[test]
fn a_worktrees_session_that_ran_again_once_it_was_killed_keeps_the_worktree() {
    let [_, exited] = LAUNCHED;
    let w = World::new();
    let worktree = worktree(&w);
    set_session(&w, Some(Launched::Worktree.live(&w)));
    started_as(&w, "shown");
    let approved = approved_removal(&w, "bug");
    *w.host.taken_over.lock().expect("lock") = Some(exited(Launched::Worktree.cwd(&w)));
    let refused = remove(w.svc(), approved);
    assert!(matches!(refused, Err(Error::Changed(_))), "{refused:?}");
    assert!(worktree.path().exists());
    assert_eq!(kept(&w), [true; 4]);
}

#[test]
fn a_damaged_record_keeps_a_worktree_only_when_the_name_is_its_own() {
    let bystander = |w: &World| set_session(w, Some(Launched::Main.live(w)));
    let shared = |w: &World| drop(namesake(w));
    let own = |_: &World| {};
    for (arrange, removable) in [
        (&bystander as &dyn Fn(&World), true),
        (&shared, true),
        (&own, false),
    ] {
        let w = World::new();
        let worktree = worktree(&w);
        arrange(&w);
        w.store.record_fails.store(true, Ordering::SeqCst);
        match plan_removal(w.svc(), Removable::Worktree(worktree.clone())) {
            Err(refused) => assert!(!removable, "{refused:?}"),
            Ok(plan) => {
                assert!(removable);
                let plan = plan.elsewhere().expect("not own");
                let removed = remove(w.svc(), plan.approve().expect("no hazards"));
                assert_gone_with_its_branch(&w, &worktree, &removed.expect("removes"));
            }
        }
        w.store.record_fails.store(false, Ordering::SeqCst);
        assert_eq!(kept(&w), [true; 4]);
        assert_eq!(worktree.path().exists(), !removable);
    }
}
