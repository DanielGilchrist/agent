use super::*;
use agent_core::activity::{Current, InterruptSignal, Talk};
use agent_core::transcript::{Probe, TranscriptStamp};

const WORKER: &str = "auth-refresh-2";

fn current() -> Current {
    Current {
        at: TranscriptRef::new("/t/s.jsonl"),
        talk: Talk::Spoken,
    }
}

fn watching(states: &[(&str, State)]) -> Model {
    let mut m = crate::fixtures::fleet(10);
    let mut activities = HashMap::new();
    for (agent, state) in states {
        let mut activity = reported(state.clone(), 5);
        activity.current = Some(current().into());
        activity.interrupts = InterruptSignal::Transcript;
        activities.insert(name(agent), activity);
    }
    m.activities = Some(activities);
    m
}

fn probes(effects: &[Effect]) -> Vec<(String, Option<TranscriptStamp>)> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::ProbeTranscript { name, seen, .. } => Some((name.to_string(), seen.clone())),
            _ => None,
        })
        .collect()
}

fn working() -> State {
    State::Working { tools: Vec::new() }
}

fn stamp(len: u64) -> TranscriptStamp {
    TranscriptStamp::new(len, None)
}

fn standing(m: &Model) -> Standing {
    m.activity(&name(WORKER))
        .and_then(Activity::probeable)
        .expect("going or stopped")
        .1
}

fn answer(m: &mut Model, standing: Standing, result: Result<Probe, Cause>) {
    update(
        m,
        Msg::Probed {
            name: name(WORKER),
            standing,
            result,
        },
    );
}

fn newer(m: &mut Model) {
    let mut newer = reported(working(), 0);
    newer.current = Some(current().into());
    newer.interrupts = InterruptSignal::Transcript;
    newer.events = 2;
    update(m, Msg::Activities(HashMap::from([(name(WORKER), newer)])));
}

#[test]
fn every_going_or_interrupted_agent_is_read_not_only_the_one_shown() {
    let mut m = watching(&[
        (WORKER, working()),
        ("obs-layout-4", State::Delegating),
        ("docs-sweep-6", State::Interrupted),
        ("payroll-fix-3", State::Done { summary: None }),
        ("bell-fix-5", State::Idle),
    ]);
    m.set_cursor(Cursor::Entry(name("payroll-fix-3")));
    let mut checked: Vec<String> = probes(&tick(&mut m)).into_iter().map(|p| p.0).collect();
    checked.sort();
    assert_eq!(checked, ["auth-refresh-2", "docs-sweep-6", "obs-layout-4"]);
}

#[test]
fn a_harness_that_sends_an_event_for_an_interrupt_is_not_read() {
    let mut m = watching(&[(WORKER, working())]);
    if let Some(activity) = m.activities.as_mut().and_then(|a| a.get_mut(&name(WORKER))) {
        activity.interrupts = InterruptSignal::Reported;
    }
    assert_eq!(probes(&tick(&mut m)), []);
}

#[test]
fn an_agent_whose_hooks_named_no_transcript_has_none_to_read() {
    let mut m = watching(&[(WORKER, working())]);
    if let Some(activity) = m.activities.as_mut().and_then(|a| a.get_mut(&name(WORKER))) {
        activity.current = None;
    }
    assert_eq!(probes(&tick(&mut m)), []);
}

#[test]
fn an_agent_is_read_again_only_once_the_interval_has_passed() {
    let mut m = watching(&[(WORKER, working())]);
    assert_eq!(probes(&tick(&mut m)).len(), 1);
    let soon = m.clock.after(PROBE_EVERY / 2);
    assert_eq!(probes(&tick_at(&mut m, soon)), [], "too soon");
    let due = m.clock.after(PROBE_EVERY);
    assert_eq!(probes(&tick_at(&mut m, due)).len(), 1);
}

#[test]
fn the_file_as_last_found_travels_with_the_next_read_while_nothing_new_was_reported() {
    let mut m = watching(&[(WORKER, working())]);
    let proof = standing(&m);
    assert_eq!(probes(&tick(&mut m)), [(WORKER.to_string(), None)]);
    answer(&mut m, proof.clone(), Ok(Probe::Going(stamp(10))));
    let due = m.clock.after(PROBE_EVERY);
    assert_eq!(
        probes(&tick_at(&mut m, due)),
        [(WORKER.to_string(), Some(stamp(10)))]
    );
}

#[test]
fn a_report_since_the_last_read_makes_the_next_one_read_the_file_again() {
    let mut m = watching(&[(WORKER, working())]);
    let proof = standing(&m);
    tick(&mut m);
    answer(&mut m, proof.clone(), Ok(Probe::Going(stamp(10))));
    newer(&mut m);
    let due = m.clock.after(PROBE_EVERY);
    assert_eq!(probes(&tick_at(&mut m, due)), [(WORKER.to_string(), None)]);
}

#[test]
fn an_answer_for_an_older_proof_does_not_overwrite_what_a_newer_read_found() {
    let mut m = watching(&[(WORKER, working())]);
    let old = standing(&m);
    tick(&mut m);
    newer(&mut m);
    let due = m.clock.after(PROBE_EVERY);
    tick_at(&mut m, due);
    answer(&mut m, old, Ok(Probe::Going(stamp(10))));
    let due = m.clock.after(PROBE_EVERY * 2);
    assert_eq!(probes(&tick_at(&mut m, due)), [(WORKER.to_string(), None)]);
}

#[test]
fn a_failed_read_is_told_once_and_the_next_one_reads_the_file_again() {
    let mut m = watching(&[(WORKER, working())]);
    let proof = standing(&m);
    tick(&mut m);
    answer(&mut m, proof.clone(), Ok(Probe::Going(stamp(10))));
    let due = m.clock.after(PROBE_EVERY);
    tick_at(&mut m, due);
    answer(&mut m, proof.clone(), Err(Cause::message("io".into())));
    assert!(status(&m).contains("couldn't read auth-refresh-2's transcript"));
    m.status = None;
    let due = m.clock.after(PROBE_EVERY * 2);
    assert_eq!(probes(&tick_at(&mut m, due)), [(WORKER.to_string(), None)]);
    answer(&mut m, proof.clone(), Err(Cause::message("io".into())));
    assert_eq!(status(&m), "", "once is enough");
}

#[test]
fn an_agent_with_no_transcript_is_not_read_again_for_that_proof() {
    let mut m = watching(&[(WORKER, working())]);
    let proof = standing(&m);
    tick(&mut m);
    answer(&mut m, proof.clone(), Ok(Probe::NoTranscript));
    let due = m.clock.after(PROBE_EVERY * 5);
    assert_eq!(probes(&tick_at(&mut m, due)), []);
    newer(&mut m);
    let due = m.clock.after(PROBE_EVERY * 6);
    assert_eq!(
        probes(&tick_at(&mut m, due)).len(),
        1,
        "a new proof asks again"
    );
}

#[test]
fn an_interrupted_agent_is_shown_as_stopped_and_its_transcript_is_still_watched() {
    let mut m = watching(&[(WORKER, State::Interrupted)]);
    let (_, entry) = m
        .snapshot()
        .and_then(|s| s.entry(&name(WORKER)))
        .expect("listed");
    assert!(matches!(
        m.status(entry),
        crate::model::AgentStatus::Interrupted { .. }
    ));
    assert_eq!(probes(&tick(&mut m)).len(), 1, "it may carry on");
}
