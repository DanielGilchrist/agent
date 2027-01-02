use super::*;
use crate::fixtures::{ask_to_run, found_call};
use crate::model::{AgentStatus, Doing};
use agent_core::transcript::CallSeen;

const WORKER: &str = "auth-refresh-2";

fn status_of(m: &Model) -> AgentStatus {
    let (_, entry) = m
        .snapshot()
        .and_then(|s| s.entry(&name(WORKER)))
        .expect("listed");
    m.status(entry)
}

fn asking_to_run_make() -> Model {
    let mut m = crate::fixtures::fleet(10);
    ask_to_run(&mut m, WORKER, "make");
    assert!(matches!(status_of(&m), AgentStatus::Asking { .. }));
    assert!(m.needs_you().contains(&name(WORKER)));
    assert_eq!(m.hold(&name(WORKER)), Some(Hold::Asking));
    m
}

#[test]
fn an_approved_command_shows_as_running_and_takes_messages_before_it_ends() {
    let mut m = asking_to_run_make();
    let effects = tick(&mut m);
    found_call(&mut m, &effects, WORKER, CallSeen::Started, 30);
    let status = status_of(&m);
    assert!(
        matches!(
            &status,
            AgentStatus::Working { doing: Doing::Tool { name, .. }, .. } if name == "Bash"
        ),
        "{status:?}"
    );
    assert!(!m.needs_you().contains(&name(WORKER)));
    assert_eq!(m.hold(&name(WORKER)), None);
}

#[test]
fn an_agent_that_carries_on_after_a_refusal_shows_as_working_and_takes_messages() {
    let mut m = asking_to_run_make();
    let effects = tick(&mut m);
    found_call(&mut m, &effects, WORKER, CallSeen::Over, 30);
    let status = status_of(&m);
    assert!(
        matches!(&status, AgentStatus::Working { doing, .. } if !matches!(doing, Doing::Tool { .. })),
        "{status:?}"
    );
    assert!(!m.needs_you().contains(&name(WORKER)));
    assert_eq!(m.hold(&name(WORKER)), None);
}

#[test]
fn a_command_that_last_started_before_it_asked_still_needs_the_user() {
    let mut m = asking_to_run_make();
    let effects = tick(&mut m);
    found_call(&mut m, &effects, WORKER, CallSeen::Started, 90);
    assert!(matches!(status_of(&m), AgentStatus::Asking { .. }));
    assert!(m.needs_you().contains(&name(WORKER)));
    assert_eq!(m.hold(&name(WORKER)), Some(Hold::Asking));
}

#[test]
fn the_file_a_start_before_the_question_was_found_in_travels_with_the_next_read() {
    let mut m = asking_to_run_make();
    let effects = tick(&mut m);
    found_call(&mut m, &effects, WORKER, CallSeen::Started, 90);
    let due = m.clock.after(PROBE_EVERY);
    let seen = tick_at(&mut m, due).into_iter().find_map(|e| match e {
        Effect::ProbeTranscript { name: of, seen, .. } if of == name(WORKER) => seen,
        _ => None,
    });
    assert_eq!(
        seen,
        Some(agent_core::transcript::TranscriptStamp::new(10, None))
    );
}
