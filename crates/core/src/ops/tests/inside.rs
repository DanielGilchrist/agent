use super::*;
use crate::activity::Busy;
use crate::ops::background::kill_within;
use crate::ops::removal::remove_within;
use crate::ports::{Identity, LaunchId, SurvivorState};
use crate::tenancy::Stranger;
use crate::testing::{Lurking, SessionsChange, Step, Stopping};

type Status = fn(Option<PathBuf>) -> SessionStatus;

const LIVE: Status = |cwd| SessionStatus::Live { cwd };
const EXITED: Status = |cwd| SessionStatus::Exited { cwd };
const IDLE: Lurking = Lurking::Survivor(SurvivorState::Idle);

/// A quick agent called `name` that was launched in `folder` into a
/// conversation of its own, with a scratch directory.
fn quick_agent(w: &World, name: &str, folder: &Path, status: Status) {
    std::fs::create_dir_all(folder).expect("creates");
    w.add_session(name, status(Some(folder.to_path_buf())));
    w.converses(name);
    w.store.scratch(&session(name)).expect("makes one");
}

fn now_is(w: &World, name: &str, change: impl Fn(&mut SessionInfo)) {
    let mut sessions = w.host.sessions.lock().expect("lock");
    let found = sessions
        .iter_mut()
        .find(|found| found.name.as_str() == name);
    change(found.expect("listed"));
}

fn leaves(w: &World, name: &str) {
    let mut sessions = w.host.sessions.lock().expect("lock");
    sessions.retain(|found| found.name.as_str() != name);
}

/// The names with a session, a record or a scratch directory.
fn left(w: &World) -> Vec<String> {
    let mut left: Vec<SessionName> = w.store.recorded().expect("lists");
    left.extend(
        w.host
            .sessions()
            .expect("lists")
            .into_iter()
            .map(|s| s.name),
    );
    left.extend(w.store.scratches.lock().expect("lock").iter().cloned());
    let mut left: Vec<String> = left.iter().map(ToString::to_string).collect();
    left.sort();
    left.dedup();
    left
}

fn seen(plan: &RemovalPlan) -> Vec<(String, LastSeen)> {
    let inside = plan.inside().iter();
    inside
        .map(|agent| (agent.name().to_string(), agent.seen()))
        .collect()
}

fn assert_changed(done: &Result<Removed>, name: &str) {
    assert!(
        matches!(done, Err(Error::Changed(changed)) if *changed == session(name)),
        "{done:?}"
    );
}

#[test]
fn removing_a_worktree_stops_every_agent_inside_then_deletes_what_is_kept_of_each() {
    for own in [LIVE, EXITED] {
        for inside in [
            &[("api-2", "", LIVE)][..],
            &[("api-2", "sub/deep", EXITED)],
            &[
                ("api-2", "", LIVE),
                ("api-3", "sub", EXITED),
                ("api-4", "sub", LIVE),
            ],
        ] {
            let w = World::new();
            let worktree = w.agent("bug", Doing::Idle).cwd().to_path_buf();
            now_is(&w, "bug", |bug| bug.status = own(Some(worktree.clone())));
            w.agent("bug-2", Doing::Idle);
            quick_agent(&w, "outside", w.vcs.root.path(), LIVE);
            for (name, folder, status) in inside {
                quick_agent(&w, name, &worktree.join(folder), *status);
            }

            let removed = remove(w.svc(), approved_removal(&w, "bug")).expect("removes");
            let Removed::Agent {
                inside: gone,
                warnings,
                ..
            } = removed
            else {
                panic!("a worktree");
            };
            assert_eq!(warnings, Vec::<String>::new());
            let names: Vec<&str> = inside.iter().map(|(name, ..)| *name).collect();
            let gone: Vec<&str> = gone.iter().map(|agent| agent.name().as_str()).collect();
            assert_eq!(gone, names);
            assert!(!worktree.exists());
            assert_eq!(left(&w), ["bug-2", "outside"]);

            let steps = w.journal().steps();
            let killed = steps
                .iter()
                .take_while(|step| matches!(step, Step::Kill(_)));
            let mut killed: Vec<Step> = killed.cloned().collect();
            killed.sort_by_key(|step| format!("{step:?}"));
            let live = |status: Status| matches!(status(None), SessionStatus::Live { .. });
            let was_live = inside.iter().filter(|(.., status)| live(*status));
            let mut to_kill: Vec<Step> = was_live
                .map(|(name, ..)| Step::Kill(session(name)))
                .chain(live(own).then(|| Step::Kill(session("bug"))))
                .collect();
            to_kill.sort_by_key(|step| format!("{step:?}"));
            assert_eq!(killed, to_kill);
            let deletes = ["bug"].into_iter().chain(names).map(session);
            assert_eq!(
                steps[killed.len()..],
                deletes.map(Step::Delete).collect::<Vec<_>>()
            );
        }
    }
}

#[test]
fn an_agent_launched_through_a_link_into_the_worktree_is_inside() {
    let w = World::new();
    let worktree = w.agent("bug", Doing::Idle).cwd().to_path_buf();
    let link = w.vcs.root.path().with_file_name("link");
    std::os::unix::fs::symlink(&worktree, &link).expect("links");
    quick_agent(&w, "api-2", &link, LIVE);
    remove(w.svc(), approved_removal(&w, "bug")).expect("removes");
    assert_eq!(left(&w), Vec::<String>::new());
}

#[test]
fn a_removals_plan_names_each_agent_inside_with_what_it_is_doing_the_most_interrupted_first() {
    let w = World::new();
    let worktree = w.agent("bug", Doing::Idle).cwd().to_path_buf();
    let agents = [
        ("api-5", EXITED, Doing::Working),
        ("api-4", LIVE, Doing::Working),
        ("api-3", LIVE, Doing::Working),
        ("api-2", LIVE, Doing::Idle),
    ];
    for (name, status, doing) in agents {
        w.agent(name, doing);
        leaves(&w, name);
        w.add_session(name, status(Some(worktree.clone())));
        std::fs::remove_dir_all(w.layout.root().join("api").join(name)).expect("removes");
    }
    w.asks("api-3");
    let approved = approved_removal(&w, "bug");
    assert_eq!(
        seen(approved.plan()),
        [
            ("api-3".to_string(), LastSeen::Busy(Busy::Asking)),
            ("api-4".to_string(), LastSeen::Busy(Busy::Working)),
            ("api-2".to_string(), LastSeen::Running),
            ("api-5".to_string(), LastSeen::Exited),
        ]
    );
}

#[test]
fn an_agent_inside_that_isnt_as_shown_keeps_the_worktree_and_every_agent() {
    let appeared: fn(&World, &Path) = |w, at| quick_agent(w, "api-3", at, LIVE);
    let started_again: fn(&World, &Path) = |w, _| {
        now_is(w, "api-3", |found| {
            found.identity = Identity::Start(LaunchId::new("another"));
        });
    };
    let runs_again: fn(&World, &Path) =
        |w, at| now_is(w, "api-3", |found| found.status = LIVE(Some(at.into())));
    let name_is_shared: fn(&World, &Path) = |w, _| {
        std::fs::create_dir_all(w.layout.root().join("zoo/api-3/.git")).expect("creates");
    };
    for (shown, change) in [
        (None, appeared),
        (Some(LIVE), started_again),
        (Some(EXITED), started_again),
        (Some(EXITED), runs_again),
        (Some(LIVE), name_is_shared),
    ] {
        let w = World::new();
        let worktree = w.agent("bug", Doing::Idle).cwd().to_path_buf();
        quick_agent(&w, "api-2", &worktree, LIVE);
        if let Some(status) = shown {
            quick_agent(&w, "api-3", &worktree, status);
        }
        let approved = approved_removal(&w, "bug");
        change(&w, &worktree);
        let before = left(&w);
        assert_changed(&remove(w.svc(), approved), "api-3");
        assert!(worktree.exists());
        assert_eq!(w.journal().steps(), []);
        assert_eq!(left(&w), before);
    }
}

#[test]
fn an_agent_inside_that_exited_or_went_since_it_was_shown_is_no_change() {
    let exited: fn(&World) = |w| {
        now_is(w, "api-2", |found| {
            found.status = EXITED(found.cwd().map(Path::to_path_buf));
        });
    };
    let went: fn(&World) = |w| {
        leaves(w, "api-2");
        w.store
            .records
            .lock()
            .expect("lock")
            .remove(&session("api-2"));
        w.store.scratches.lock().expect("lock").clear();
    };
    for change in [exited, went] {
        let w = World::new();
        let worktree = w.agent("bug", Doing::Idle).cwd().to_path_buf();
        quick_agent(&w, "api-2", &worktree, LIVE);
        let approved = approved_removal(&w, "bug");
        change(&w);
        remove(w.svc(), approved).expect("removes");
        assert!(!worktree.exists());
        assert_eq!(left(&w), Vec::<String>::new());
    }
}

/// `change` happens just before the listing that is `after` this many more.
fn before_listing(w: &World, after: usize, change: SessionsChange) {
    let nothing = || -> SessionsChange { Box::new(|_| {}) };
    let mut changes = w.host.before_listing.lock().expect("lock");
    changes.extend((0..after).map(|_| nothing()));
    changes.push_back(change);
}

/// How many listings of the sessions a removal makes before its last.
const LAST_LISTING: usize = 2;

#[test]
fn a_session_started_in_the_worktree_during_the_last_look_keeps_it() {
    // One of the worktree's own, a new agent, and one under a name that left.
    for (newcomer, folder) in [("bug", ""), ("api-3", "sub"), ("api-2", "sub")] {
        for beside in [None, Some("api-4")] {
            let w = World::new();
            let worktree = w.agent("bug", Doing::Idle).cwd().to_path_buf();
            leaves(&w, "bug");
            quick_agent(&w, "api-2", &worktree, LIVE);
            if let Some(name) = beside {
                quick_agent(&w, name, &worktree, EXITED);
            }
            let approved = approved_removal(&w, "bug");
            w.converses(newcomer);
            let started = SessionInfo {
                name: session(newcomer),
                status: LIVE(Some(worktree.join(folder))),
                identity: Identity::Start(LaunchId::new("another")),
            };
            before_listing(
                &w,
                LAST_LISTING - 1,
                Box::new(|listed| listed.retain(|found| found.name.as_str() != "api-2")),
            );
            before_listing(&w, 0, Box::new(|listed| listed.push(started)));
            assert_changed(&remove(w.svc(), approved), newcomer);
            assert!(worktree.exists());
            assert_eq!(w.journal().steps(), [Step::Kill(session("api-2"))]);
        }
    }
}

/// A stranger inside `bug`, under a checkout's name or launched by another
/// program.
fn stranger_in(w: &World, name: &str, worktree: &Path, status: Status) {
    if name == "beta" {
        w.agent("beta", Doing::Idle);
        leaves(w, "beta");
    }
    w.add_session(name, status(Some(worktree.to_path_buf())));
}

#[test]
fn a_stranger_inside_that_isnt_as_shown_keeps_the_worktree_and_every_agent() {
    let another_start: fn(&mut SessionInfo) =
        |found| found.identity = Identity::Start(LaunchId::new("another"));
    let runs: fn(&mut SessionInfo) =
        |found| found.status = LIVE(found.cwd().map(Path::to_path_buf));
    for name in ["beta", "theirs"] {
        for (shown, change) in [
            (None, None),
            (Some(LIVE), Some(another_start)),
            (Some(EXITED), Some(another_start)),
            (Some(EXITED), Some(runs)),
        ] {
            let w = World::new();
            let worktree = w.agent("bug", Doing::Idle).cwd().to_path_buf();
            quick_agent(&w, "api-2", &worktree, LIVE);
            if let Some(status) = shown {
                stranger_in(&w, name, &worktree, status);
            }
            let approved = approved_removal(&w, "bug");
            match change {
                Some(change) => now_is(&w, name, change),
                None => stranger_in(&w, name, &worktree, LIVE),
            }
            assert_changed(&remove(w.svc(), approved), name);
            assert!(worktree.exists());
            assert_eq!(w.journal().steps(), []);
        }
    }
}

#[test]
fn a_stranger_that_starts_in_the_worktree_during_the_last_looks_keeps_it() {
    for name in ["beta", "theirs"] {
        for shown in [None, Some(EXITED)] {
            for after in 1..=LAST_LISTING {
                let w = World::new();
                let worktree = w.agent("bug", Doing::Idle).cwd().to_path_buf();
                w.agent("beta", Doing::Idle);
                leaves(&w, "beta");
                if let Some(status) = shown {
                    w.add_session(name, status(Some(worktree.clone())));
                }
                let approved = approved_removal(&w, "bug");
                let started = SessionInfo {
                    name: session(name),
                    status: LIVE(Some(worktree.clone())),
                    identity: Identity::Unidentified,
                };
                let starts: SessionsChange = Box::new(|listed| {
                    listed.retain(|found| found.name != started.name);
                    listed.push(started);
                });
                before_listing(&w, after, starts);
                assert_changed(&remove(w.svc(), approved), name);
                assert!(worktree.exists());
            }
        }
    }
}

#[test]
fn a_stranger_that_exited_or_went_since_it_was_shown_is_no_change() {
    let exited: fn(&World, &str) = |w, name| {
        now_is(w, name, |found| {
            found.status = EXITED(found.cwd().map(Path::to_path_buf));
        });
    };
    for name in ["beta", "theirs"] {
        for change in [exited, leaves] {
            let w = World::new();
            let worktree = w.agent("bug", Doing::Idle).cwd().to_path_buf();
            stranger_in(&w, name, &worktree, LIVE);
            let approved = approved_removal(&w, "bug");
            change(&w, name);
            remove(w.svc(), approved).expect("removes");
            assert!(!worktree.exists());
        }
    }
}

#[test]
fn a_session_with_a_checkouts_name_launched_inside_is_shown_and_left_with_its_conversation() {
    for status in [LIVE, EXITED] {
        let w = World::new();
        let worktree = w.agent("bug", Doing::Idle).cwd().to_path_buf();
        let beta = w.agent("beta", Doing::Idle).cwd().to_path_buf();
        leaves(&w, "beta");
        w.converses("beta");
        w.store.scratch(&session("beta")).expect("makes one");
        for folder in [&beta, &worktree] {
            w.harnesses.0.lurk(folder, IDLE);
        }
        w.add_session("beta", status(Some(worktree.clone())));

        let approved = approved_removal(&w, "bug");
        assert_eq!(seen(approved.plan()), []);
        let looked = w.harnesses.0.looked_for.lock().expect("lock").len();
        assert_eq!(looked, 0);
        let removed = remove(w.svc(), approved).expect("removes");
        let Removed::Agent { strangers, .. } = removed else {
            panic!("{removed:?}");
        };
        let [stranger] = strangers.as_slice() else {
            panic!("{strangers:?}");
        };
        let why = format!("The checkout in {} has its name", beta.display());
        assert_eq!(stranger.to_string(), stays("beta", status, &why));
        assert!(!worktree.exists());
        assert_eq!(w.host.killed(), [session("bug")]);
        assert_eq!(w.harnesses.0.survivors.lock().expect("lock").len(), 2);
        assert_eq!(left(&w), ["beta"]);
        assert!(beta.exists());
    }
}

#[test]
fn a_caller_inside_the_worktree_is_never_stopped_by_the_removal_it_asked_for() {
    let mut w = World::new();
    let worktree = w.agent("bug", Doing::Idle).cwd().to_path_buf();
    quick_agent(&w, "api-2", &worktree, LIVE);
    quick_agent(&w, "api-3", &worktree, LIVE);
    let approved = approved_removal(&w, "bug");
    w.own = Some(session("api-3"));
    let target = removable(w.svc(), &session("bug")).expect("found");
    match plan_removal(w.svc(), target).expect("plans") {
        Planned::Own(own) => {
            assert_eq!(own.name(), session("api-3"));
            assert_eq!(own.plan().name(), session("bug"));
        }
        Planned::Elsewhere(plan) => panic!("{plan:?}"),
    }
    let says = "This runs in api-3, which is inside bug. Remove bug from somewhere else.";
    let target = removable(w.svc(), &session("bug")).expect("found");
    let planned = plan_removal(w.svc(), target).expect("plans").elsewhere();
    assert_eq!(planned.expect_err("own").to_string(), says);
    let refused = remove(w.svc(), approved);
    assert_eq!(refused.expect_err("own").to_string(), says);
    assert_eq!(w.journal().steps(), []);
}

/// What is said of a stranger.
fn stays(name: &str, status: Status, why: &str) -> String {
    let (seen, spared) = match status(None).presence() {
        Presence::Live => ("running", "stopped"),
        Presence::Exited => ("exited", "deleted"),
    };
    format!("{name} ({seen}) loses its folder but isn't {spared}. {why}")
}

fn are_foreign(strangers: &[Stranger], status: Status) -> bool {
    let said = stays("theirs", status, "It wasn't started by agent");
    matches!(strangers, [one] if one.to_string() == said)
}

#[test]
fn a_session_inside_that_another_program_launched_is_shown_and_left() {
    for status in [LIVE, EXITED] {
        let w = World::new();
        let worktree = w.agent("bug", Doing::Idle).cwd().to_path_buf();
        w.add_session("theirs", status(Some(worktree.join("sub"))));
        let approved = approved_removal(&w, "bug");
        assert_eq!(seen(approved.plan()), []);
        assert!(matches!(
            approved.plan().deletes(),
            Deletes::Agent { strangers, .. } if are_foreign(strangers, status)
        ));
        let removed = remove(w.svc(), approved).expect("removes");
        assert!(matches!(
            removed,
            Removed::Agent { strangers, .. } if are_foreign(&strangers, status)
        ));
        assert!(!worktree.exists());
        assert_eq!(left(&w), ["theirs"]);
        let steps = ["bug"].map(session);
        assert_eq!(w.host.killed(), steps);
    }
}

#[test]
fn an_agent_that_cant_be_stopped_is_said_with_those_that_were_and_a_retry_removes_all() {
    let w = World::new();
    let worktree = w.agent("fix", Doing::Idle).cwd().to_path_buf();
    quick_agent(&w, "api-2", &worktree, LIVE);
    let sub = worktree.join("sub");
    quick_agent(&w, "api-3", &sub, EXITED);
    quick_agent(&w, "api-4", &worktree, EXITED);
    w.harnesses.0.lurk(&sub, IDLE);
    w.host
        .kill_fails
        .lock()
        .expect("lock")
        .push(session("api-2"));
    let refused = remove_within(w.svc(), approved_removal(&w, "fix"), NOW);
    assert_eq!(
        refused.expect_err("still runs").to_string(),
        "couldn't stop api-2: killing api-2: no host. fix and api-3 are stopped. \
         Nothing was removed."
    );
    assert!(worktree.exists());
    assert_eq!(left(&w), ["api-2", "api-3", "api-4", "fix"]);
    assert!(w.harnesses.0.survivors.lock().expect("lock").is_empty());

    w.host.kill_fails.lock().expect("lock").clear();
    remove_within(w.svc(), approved_removal(&w, "fix"), NOW).expect("removes");
    assert_eq!(left(&w), Vec::<String>::new());
}

#[test]
fn a_background_session_that_cant_be_stopped_is_said_of_its_agent() {
    let w = World::new();
    let worktree = w.agent("bug", Doing::Idle).cwd().to_path_buf();
    let sub = worktree.join("sub");
    quick_agent(&w, "api-2", &sub, EXITED);
    w.harnesses.0.lurk(&sub, IDLE);
    *w.harnesses.0.stop.lock().expect("lock") = Stopping::Fails;
    let refused = remove(w.svc(), approved_removal(&w, "bug")).expect_err("still runs");
    assert_eq!(
        refused.to_string(),
        "couldn't stop api-2: stopping the fake: still running. bug is stopped. \
         Nothing was removed."
    );
    assert!(worktree.exists());
    assert_eq!(left(&w), ["api-2", "bug"]);
}

#[test]
fn a_background_session_is_said_to_be_stopped_though_its_agent_moves_on_as_it_is() {
    let stops = crate::ops::BackgroundFate::Stops(SurvivorState::Idle);
    for another_fails in [false, true] {
        let w = World::new();
        let worktree = w.agent("bug", Doing::Idle).cwd().to_path_buf();
        let sub = worktree.join("sub");
        quick_agent(&w, "api-2", &sub, EXITED);
        quick_agent(&w, "api-3", &worktree, LIVE);
        w.harnesses.0.lurk(&sub, IDLE);
        if another_fails {
            let mut fails = w.host.kill_fails.lock().expect("lock");
            fails.push(session("api-3"));
        }
        let approved = approved_removal(&w, "bug");
        let records = w.store.records.clone();
        let moves_on = move || {
            let mut records = records.lock().expect("lock");
            let api_2 = records.remove(&session("api-2")).expect("recorded");
            let next = crate::activity::TranscriptRef::new("/t/next");
            records.insert(session("api-2"), api_2.launched_into(next));
        };
        *w.harnesses.0.stopped.lock().expect("lock") = Some(Box::new(moves_on));
        match remove_within(w.svc(), approved, NOW) {
            Ok(removed) => {
                assert!(!another_fails);
                assert_eq!(*removed.inside()[0].background(), stops);
            }
            Err(refused) => {
                assert!(another_fails, "{refused}");
                assert_eq!(
                    refused.to_string(),
                    "couldn't stop api-3: killing api-3: no host. bug and api-2 are stopped. \
                     Nothing was removed."
                );
            }
        }
    }
}

#[test]
fn a_background_session_that_turns_up_for_an_agent_that_had_exited_is_never_stopped_unshown() {
    let w = World::new();
    let worktree = w.agent("bug", Doing::Idle).cwd().to_path_buf();
    let sub = worktree.join("sub");
    quick_agent(&w, "api-2", &sub, EXITED);
    // The plan and the check before anything is stopped each look once.
    let (after, state) = (2, SurvivorState::Busy);
    w.harnesses.0.lurk(&sub, Lurking::Later { after, state });
    let refused = remove_within(w.svc(), approved_removal(&w, "bug"), NOW);
    assert_eq!(
        refused.expect_err("wasn't shown").to_string(),
        "couldn't stop api-2: api-2 changed since it was shown. Check it again. \
         bug is stopped. Nothing was removed."
    );
    assert!(worktree.exists());
    assert_eq!(w.journal().steps(), [Step::Kill(session("bug"))]);
}

#[test]
fn a_background_session_of_an_agent_inside_stops_only_as_far_as_was_shown() {
    let w = World::new();
    let worktree = w.agent("bug", Doing::Idle).cwd().to_path_buf();
    let sub = worktree.join("sub");
    quick_agent(&w, "api-2", &sub, LIVE);
    let approved = approved_removal(&w, "bug");
    w.harnesses.0.lurk(&sub, IDLE);
    assert_changed(&remove(w.svc(), approved), "api-2");
    assert_eq!(w.journal().steps(), []);

    let approved = approved_removal(&w, "bug");
    let stops = crate::ops::BackgroundFate::Stops(SurvivorState::Idle);
    assert_eq!(*approved.plan().inside()[0].background(), stops);
    let removed = remove(w.svc(), approved).expect("removes");
    assert!(matches!(removed, Removed::Agent { inside, .. } if *inside[0].background() == stops));
    assert!(w.harnesses.0.survivors.lock().expect("lock").is_empty());
}

fn share_a_conversation(w: &World, name: &str, with: &str) {
    let mut records = w.store.records.lock().expect("lock");
    let theirs = records[&session(with)].clone();
    records.insert(session(name), theirs);
}

#[test]
fn a_conversation_shared_only_by_agents_that_all_go_keeps_no_background_session() {
    for (own, status, lurking) in [
        (LIVE, LIVE, IDLE),
        (LIVE, EXITED, IDLE),
        (EXITED, EXITED, IDLE),
        (
            EXITED,
            LIVE,
            Lurking::Appears {
                after: 6,
                state: SurvivorState::Idle,
            },
        ),
    ] {
        let w = World::new();
        let worktree = w.agent("bug", Doing::Idle).cwd().to_path_buf();
        now_is(&w, "bug", |bug| bug.status = own(Some(worktree.clone())));
        w.converses("bug");
        for name in ["api-2", "api-3"] {
            quick_agent(&w, name, &worktree, status);
            share_a_conversation(&w, name, "bug");
        }
        w.harnesses.0.lurk(&worktree, lurking);
        remove_within(w.svc(), approved_removal(&w, "bug"), NOW).expect("removes");
        assert!(w.harnesses.0.survivors.lock().expect("lock").is_empty());
        assert_eq!(left(&w), Vec::<String>::new());
    }
}

#[test]
fn a_conversation_shared_with_an_agent_that_stays_keeps_its_background_session() {
    let w = World::new();
    let worktree = w.agent("bug", Doing::Idle).cwd().to_path_buf();
    quick_agent(&w, "api-2", &worktree, LIVE);
    quick_agent(&w, "outside", w.vcs.root.path(), LIVE);
    share_a_conversation(&w, "outside", "api-2");
    w.harnesses.0.lurk(&worktree, IDLE);
    let approved = approved_removal(&w, "bug");
    let stays = crate::ops::BackgroundFate::Stays(session("outside"));
    assert_eq!(*approved.plan().inside()[0].background(), stays);
    remove(w.svc(), approved).expect("removes");
    assert_eq!(w.harnesses.0.survivors.lock().expect("lock").len(), 1);
    assert_eq!(left(&w), ["outside"]);
}

#[test]
fn a_conversation_is_stopped_once_from_whichever_folder_finds_it_and_all_in_it_are_told() {
    let stops = crate::ops::BackgroundFate::Stops(SurvivorState::Idle);
    for lurks_in in ["", "sub", "deep/er"] {
        let w = World::new();
        let worktree = w.agent("bug", Doing::Idle).cwd().to_path_buf();
        w.converses("bug");
        for (name, folder) in [("api-2", "sub"), ("api-3", "deep/er")] {
            quick_agent(&w, name, &worktree.join(folder), LIVE);
            share_a_conversation(&w, name, "bug");
        }
        let found = folder_in(&worktree, lurks_in);
        w.harnesses.0.lurk(&found, IDLE);
        for other in ["", "sub", "deep/er"].map(|at| folder_in(&worktree, at)) {
            if other != found {
                w.harnesses.0.lurk(&other, Lurking::Elsewhere);
            }
        }
        let approved = approved_removal(&w, "bug");
        assert_eq!(*approved.plan().background(), stops);
        let removed = remove_within(w.svc(), approved, NOW).expect("removes");
        let Removed::Agent {
            background, inside, ..
        } = removed
        else {
            panic!("a worktree");
        };
        assert_eq!(background, stops);
        assert!(inside.iter().all(|agent| *agent.background() == stops));
        let steps = w.journal().steps();
        let stopped = steps.iter().filter(|step| matches!(step, Step::Stop(_)));
        assert_eq!(stopped.count(), 1);
    }
}

fn folder_in(worktree: &Path, folder: &str) -> PathBuf {
    if folder.is_empty() {
        worktree.to_path_buf()
    } else {
        worktree.join(folder)
    }
}

#[test]
fn killing_only_the_worktrees_agent_leaves_a_conversation_an_agent_inside_is_in() {
    let shared = || {
        let w = World::new();
        let worktree = w.agent("bug", Doing::Idle).cwd().to_path_buf();
        w.converses("bug");
        quick_agent(&w, "api-2", &worktree, LIVE);
        share_a_conversation(&w, "api-2", "bug");
        w.harnesses.0.lurk(&worktree, IDLE);
        let kill = approved_removal(&w, "bug").plan().kill_only();
        (w, kill.expect("live"))
    };
    let (w, kill) = shared();
    let stays = crate::ops::BackgroundFate::Stays(session("api-2"));
    assert_eq!(kill_within(w.svc(), &kill, NOW).expect("kills"), stays);
    assert_eq!(w.host.killed(), [session("bug")]);

    let (w, kill) = shared();
    let mut records = w.store.records.lock().expect("lock");
    records.remove(&session("api-2"));
    drop(records);
    let refused = kill_within(w.svc(), &kill, NOW);
    assert!(matches!(refused, Err(Error::Changed(_))), "{refused:?}");
    assert_eq!(w.journal().steps(), []);
}

#[test]
fn an_exited_agent_inside_comes_first_when_its_background_session_is_working() {
    let w = World::new();
    let worktree = w.agent("bug", Doing::Idle).cwd().to_path_buf();
    quick_agent(&w, "api-2", &worktree, LIVE);
    quick_agent(&w, "api-3", &worktree.join("sub"), EXITED);
    let busy = Lurking::Survivor(SurvivorState::Busy);
    w.harnesses.0.lurk(&worktree.join("sub"), busy);
    let approved = approved_removal(&w, "bug");
    let inside = approved.plan().inside().iter();
    let order = inside.map(|agent| (agent.name().as_str(), agent.interrupts()));
    assert_eq!(
        order.collect::<Vec<_>>(),
        [
            ("api-3", Interrupted::Work),
            ("api-2", Interrupted::Session)
        ]
    );
}

#[test]
fn a_plan_takes_and_covers_only_the_very_sessions_it_showed() {
    let w = World::new();
    let worktree = w.agent("bug", Doing::Idle).cwd().to_path_buf();
    quick_agent(&w, "api-2", &worktree, LIVE);
    quick_agent(&w, "api-3", &worktree, EXITED);
    let plan = |name: &str| approved_removal(&w, name).plan().clone();
    let shown = plan("bug");
    assert!(shown.takes(&plan("api-2")));
    assert!(!shown.takes(&shown));
    assert!(shown.covers(&plan("bug")));

    let another = |found: &mut SessionInfo| {
        found.identity = Identity::Start(LaunchId::new("another"));
    };
    for name in ["bug", "api-2"] {
        let before = w.host.sessions.lock().expect("lock").clone();
        now_is(&w, name, another);
        assert!(!shown.covers(&plan("bug")), "{name}");
        assert!(!shown.takes(&plan(name)), "{name}");
        *w.host.sessions.lock().expect("lock") = before;
    }
    now_is(&w, "api-3", |found| {
        found.status = LIVE(Some(worktree.clone()));
    });
    assert!(!shown.covers(&plan("bug")), "it had exited");
    leaves(&w, "api-3");
    assert!(shown.covers(&plan("bug")), "one that went is no change");
}

#[test]
fn a_plan_covers_no_other_loss_stranger_or_background_session_but_any_activity() {
    let w = World::new();
    let worktree = w.agent("bug", Doing::Idle).cwd().to_path_buf();
    let sub = worktree.join("sub");
    w.converses("bug");
    w.agent("api-2", Doing::Idle);
    leaves(&w, "api-2");
    std::fs::remove_dir_all(w.layout.root().join("api/api-2")).expect("removes");
    quick_agent(&w, "api-2", &sub, LIVE);
    let plan = || {
        let target = removable(w.svc(), &session("bug")).expect("found");
        let plan = plan_removal(w.svc(), target).expect("plans");
        plan.elsewhere().expect("not the caller's")
    };
    let shown = plan();
    w.prompts("api-2");
    let working = plan();
    assert_eq!(working.inside()[0].seen(), LastSeen::Busy(Busy::Working));
    assert!(shown.covers(&working) && working.covers(&shown));

    for folder in [&worktree, &sub] {
        w.harnesses.0.lurk(folder, IDLE);
        let stops_idle = plan();
        assert!(!shown.covers(&stops_idle), "{}", folder.display());
        assert!(stops_idle.covers(&shown), "one that ended is no change");
        let busy = Lurking::Survivor(SurvivorState::Busy);
        w.harnesses.0.lurk(folder, busy);
        assert!(!stops_idle.covers(&plan()), "{}", folder.display());
        w.harnesses.0.survivors.lock().expect("lock").clear();
    }

    w.add_session("theirs", LIVE(Some(worktree.clone())));
    assert!(!shown.covers(&plan()), "a stranger that wasn't shown");
    leaves(&w, "theirs");
    assert!(shown.covers(&plan()));

    let mut dirty = w.vcs.dirty.lock().expect("lock");
    dirty.insert(worktree.clone(), 1);
    drop(dirty);
    assert!(!shown.covers(&plan()), "a file would be lost");
}

#[test]
fn what_a_removal_leaves_starts_with_the_strangers_and_names_whose_the_rest_is() {
    let w = World::new();
    let worktree = w.agent("bug", Doing::Idle).cwd().to_path_buf();
    let of_older = || {
        let id = w.harness().id().clone();
        crate::ports::AgentRecord::new(id, None).launched_unrecorded()
    };
    quick_agent(&w, "api-2", &worktree, LIVE);
    let mut records = w.store.records.lock().expect("lock");
    records.insert(session("api-2"), of_older());
    drop(records);
    for (name, status) in [("run-1", LIVE), ("run-2", EXITED)] {
        w.add_session(name, status(Some(worktree.clone())));
    }
    let removed = remove(w.svc(), approved_removal(&w, "bug")).expect("removes");
    assert_eq!(
        removed.left_behind(),
        [
            "run-1 (running) loses its folder but isn't stopped. It wasn't started by agent",
            "run-2 (exited) loses its folder but isn't deleted. It wasn't started by agent",
            "api-2: Any background session stays, since its conversation isn't known",
            "api-2: Its scratch directory stays, since a background session may still be using it",
        ]
    );
}
