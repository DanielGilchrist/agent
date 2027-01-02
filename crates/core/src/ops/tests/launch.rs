use super::*;
use crate::activity::State;
use crate::sessions::{Began, Reason};

fn next_start(w: &World, began: Began) {
    w.host.listens().send(began).expect("is listened to");
}

fn no_program() -> Began {
    Began::Failed(Reason::said("no such program"))
}

fn why(result: std::result::Result<Reached, StartFailed>) -> String {
    result.expect_err("fails").to_string()
}

#[test]
fn a_failed_start_changes_nothing_and_says_its_prompt_is_kept() {
    let w = World::new();
    let at = w.exited("fix");
    next_start(&w, no_program());
    let launch = start_fix(&w, &at, Some("go")).expect("creates");
    let before = (stored(&w), w.store.activities().expect("reads"));
    let steps = w.journal().steps();
    assert_eq!(
        why(launch.wait()),
        "fix didn't start: no such program. Its prompt is sent when it starts"
    );
    assert_eq!((stored(&w), w.store.activities().expect("reads")), before);
    assert_eq!(w.journal().steps(), steps);
    assert_eq!(pending_text(&stored(&w)).as_deref(), Some("go"));
}

#[test]
fn a_failed_start_speaks_of_a_prompt_only_when_it_carried_one_of_the_users() {
    let failed = |w: &World, task: Option<&str>| {
        next_start(w, no_program());
        let failed = why(create_fix(w, task).expect("creates").wait());
        kill_fix(w);
        failed
    };
    let bare = "fix didn't start: no such program";
    let kept = format!("{bare}. Its prompt is sent when it starts");
    let w = World::new();
    assert_eq!(failed(&w, None), bare, "only the intro waits");
    assert_eq!(failed(&w, Some("go")), kept);
    assert_eq!(failed(&w, None), kept, "it still waits");
    exec_fix(&w);
    w.harnesses.0.active.store(true, Ordering::SeqCst);
    assert_eq!(failed(&w, None), bare, "the agent has seen it");
}

#[test]
fn a_program_that_ended_without_a_reason_is_said_to_have() {
    let silent = Reason::said(" \n").to_string();
    assert_eq!(silent, "it ended without saying why");
}

#[test]
fn an_agent_whose_start_timed_out_keeps_its_prompt() {
    let w = World::new();
    let at = w.exited("fix");
    next_start(&w, Began::Unknown);
    let launch = start_fix(&w, &at, Some("go")).expect("creates");
    assert_eq!(launch.wait(), Ok(Reached::Late));
    assert_eq!(pending_text(&stored(&w)).as_deref(), Some("go"));
}

#[test]
fn a_session_whose_program_cant_report_is_said_to_run() {
    let w = World::new();
    let at = w.exited("fix");
    let launch = start_fix(&w, &at, None).expect("creates");
    assert_eq!(launch.wait(), Ok(Reached::Running));
}

#[test]
fn a_session_its_launch_created_is_not_started_a_second_time() {
    let w = World::new();
    let at = w.exited("fix");
    next_start(&w, Began::HandedOver);
    let launch = start_fix(&w, &at, Some("go")).expect("creates");
    assert_eq!(launch.wait(), Ok(Reached::Running));
    assert_eq!(w.host.detached(), vec![]);
    assert_eq!(pending_text(&stored(&w)).as_deref(), Some("go"));
}

#[test]
fn an_exited_session_is_started_before_it_is_attached_and_says_why_it_failed() {
    let by_name = |w: &World| resurrect(w.svc(), &session("fix"));
    let by_attaching = |w: &World| {
        let plan = plan_session(w.svc(), &session("fix"))?;
        execute(w.svc(), plan, None, w.harness())
    };
    for revive in [&by_name as &dyn Fn(&World) -> Result<Launch>, &by_attaching] {
        let w = World::new();
        w.exited("fix");
        next_start(&w, no_program());
        let launch = revive(&w).expect("starts");
        assert_eq!(w.host.detached(), vec![session("fix")]);
        assert_eq!(why(launch.wait()), "fix didn't start: no such program");
    }
}

#[test]
fn a_resurrection_the_host_refuses_leaves_the_agent_exited() {
    let w = World::new();
    w.exited("fix");
    *w.host.start_fails.lock().expect("lock") = true;
    let refused = resurrect(w.svc(), &session("fix"));
    assert!(matches!(refused, Err(Error::Host(_))), "{refused:?}");
    assert_eq!(stored_state(&w, "fix"), State::Exited);
}

fn works(w: &World) -> crate::activity::Activity {
    let asked = MainEvent::Prompted(Input::User("go".into()));
    w.store
        .report(&session("fix"), Reported::main(asked))
        .expect("reports");
    w.store
        .activity(&session("fix"))
        .expect("reads")
        .expect("reported")
}

#[test]
fn starting_an_agent_that_is_live_is_refused_and_changes_nothing() {
    let w = World::new();
    let at = w.exited("fix");
    start_fix(&w, &at, Some("winner")).expect("starts");
    let winners = stored(&w);
    let working = works(&w);
    let lost = start_fix(&w, &at, Some("loser")).expect_err("refused");
    assert_eq!(lost.to_string(), "fix is already running");
    let after = w.store.activity(&session("fix")).expect("reads");
    assert_eq!(after, Some(working));
    assert_eq!(stored(&w), winners);
}

#[test]
fn a_start_overtaken_after_it_stored_its_record_doesnt_end_the_winners_agent() {
    let w = World::new();
    let at = w.agent("fix", Doing::Idle);
    let live = std::mem::take(&mut *w.host.sessions.lock().expect("lock"));
    let settled = settle(w.svc(), at.clone()).expect("settles");
    let overtaken = Recorded::store(w.svc(), &settled, w.harness(), None).expect("stores");
    *w.host.sessions.lock().expect("lock") = live;
    works(&w);
    assert!(matches!(
        overtaken.create(),
        Err(Error::Host(HostError::Live(_)))
    ));
    assert_ne!(stored_state(&w, "fix"), State::Exited);
}

#[test]
fn resurrecting_a_session_that_is_live_joins_it_and_changes_nothing() {
    let w = World::new();
    w.exited("fix");
    drop(resurrect(w.svc(), &session("fix")).expect("starts"));
    let before = works(&w);
    let joined = resurrect(w.svc(), &session("fix")).expect("joins");
    assert_eq!(joined.wait(), Ok(Reached::Running));
    let after = w.store.activity(&session("fix")).expect("reads");
    assert_eq!(after, Some(before));
}

fn restart_fix(w: &World, at: Startable) -> Result<Restarted> {
    let Planned::Elsewhere(approval) = plan_restart(w.svc(), at, Asked::ByName).expect("plans")
    else {
        panic!("not our own session");
    };
    super::restart(w.svc(), approval.proceed())
}

#[test]
fn a_restart_that_fails_says_why_and_starts_the_session_once() {
    let w = World::new();
    let at = w.agent("fix", Doing::Idle);
    next_start(&w, no_program());
    let failed = restart_fix(&w, at).expect_err("fails");
    assert_eq!(failed.to_string(), "fix didn't start: no such program");
    assert_eq!(w.host.detached(), vec![]);
}

#[test]
fn a_restart_that_times_out_leaves_the_agent_starting() {
    let w = World::new();
    let at = w.agent("fix", Doing::Idle);
    next_start(&w, Began::Unknown);
    assert!(matches!(
        restart_fix(&w, at),
        Err(Error::NotStartedYet(name)) if name == session("fix")
    ));
    assert_ne!(stored_state(&w, "fix"), State::Exited);
}

#[test]
fn a_harness_that_couldnt_be_run_ends_the_record() {
    let w = World::new();
    w.records("fix");
    let ran = exec(w.svc(), &session("fix"), Path::new("/x"), |_| {
        Err::<(), _>(Error::NotStarted(session("fix")))
    });
    assert!(ran.is_err());
    assert_eq!(hold_of_fix(&w), Some(Hold::Ended));
}
