use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::*;
use crate::activity::{Busy, Current, Input, Talk};
use crate::handoff::{HandoffPreview, SwitchMode};
use crate::ops::switching::switch_within;
use crate::ports::{Profile, SurvivorState};
use crate::testing::{FakeHarness, Lurking, Step};
use crate::transcript::{ConversationHistory, TranscriptSpeaker, TranscriptTurn};

fn to(harness: &HarnessId) -> SwitchTo {
    SwitchTo {
        harness: harness.clone(),
        model: None,
        mode: SwitchMode::Transfer,
    }
}

fn free(approval: SwitchApproval) -> Switch {
    match approval {
        SwitchApproval::Free(go) => go,
        SwitchApproval::Needs(would_switch) => {
            panic!("it would stop {:?}", would_switch.stops())
        }
        SwitchApproval::Already(_) => panic!("it runs that already"),
    }
}

/// Switches the main checkout, which stops nothing.
fn switch_api(w: &World, harness: &HarnessId) -> Result<Launch> {
    let approval = plan_repo_switch(w.svc(), &w.vcs.root, to(harness))?;
    switch_within(w.svc(), free(approval), NOW)
}

/// A world with the agent `fix` and the harness it can be switched to.
fn fix(doing: Doing) -> (World, Startable, HarnessId) {
    let mut w = World::new();
    let other = w.add_harness("other");
    let at = w.agent("fix", doing);
    (w, at, other)
}

fn plan(w: &World, at: &Startable, other: &HarnessId) -> SwitchApproval {
    plan_switch(w.svc(), at.clone(), Asked::ByName, to(other)).expect("plans")
}

fn go(w: &World, at: &Startable, other: &HarnessId) -> Switch {
    free(plan(w, at, other))
}

fn would_switch(w: &World, at: &Startable, other: &HarnessId) -> WouldSwitch {
    match plan(w, at, other) {
        SwitchApproval::Needs(would_switch) => would_switch,
        other => panic!("nothing to stop: {other:?}"),
    }
}

fn store(w: &World, name: &str, record: AgentRecord) {
    let mut records = w.store.records.lock().expect("lock");
    records.insert(session(name), record);
}

fn stored(w: &World, name: &str) -> AgentRecord {
    let record = w.store.record(&session(name)).expect("reads");
    record.expect("some")
}

fn harness_of_fix(w: &World) -> HarnessId {
    stored(w, "fix").harness().clone()
}

/// The main checkout's agent was launched into a conversation.
fn api_launched(w: &World) {
    let record = AgentRecord::new(w.harness().id().clone(), None)
        .at_home(w.vcs.root.path())
        .launched_into(TranscriptRef::new("/t/old.jsonl"));
    store(w, "api", record);
}

/// The harness reads this as the agent's conversation, or as what it would find.
fn has_turns(harness: &FakeHarness, turns: &[(TranscriptSpeaker, &str)]) {
    let turns = turns.iter().map(|(speaker, text)| TranscriptTurn {
        speaker: *speaker,
        text: (*text).into(),
    });
    let history = ConversationHistory::new(turns.collect(), false).expect("history");
    *harness.conversation.lock().expect("lock") = Some(history);
}

fn pending(record: &AgentRecord) -> String {
    let waits = record.pending().expect("a prompt waits");
    waits.prompt().to_string()
}

/// Nothing was stopped or started, and `fix` keeps its harness.
fn assert_untouched(w: &World, before: &[Step]) {
    assert_eq!(w.journal().steps(), before);
    assert_eq!(&harness_of_fix(w), w.harness().id());
}

#[test]
fn an_idle_agent_switches_without_being_forced() {
    let (w, at, other) = fix(Doing::Idle);
    switch_within(w.svc(), go(&w, &at, &other), NOW).expect("switches");
    assert_eq!(w.host.killed(), [session("fix")]);
    assert_eq!(harness_of_fix(&w), other);
}

#[test]
fn a_working_agent_is_switched_only_when_forced() {
    let (w, at, other) = fix(Doing::Working);
    let interrupting = would_switch(&w, &at, &other);
    assert_eq!(
        interrupting.stops().activity(),
        Some(Interrupts::Session(Busy::Working))
    );
    assert_untouched(&w, &[]);
    switch_within(w.svc(), interrupting.force(), NOW).expect("forced");
    assert_eq!(w.host.killed(), [session("fix")]);
    assert_eq!(harness_of_fix(&w), other);
}

#[test]
fn an_idle_agent_running_a_background_command_is_switched_only_when_forced() {
    let (w, at, other) = fix(Doing::Idle);
    w.runs_commands("fix", &[("b1", "cargo test")]);
    let interrupting = would_switch(&w, &at, &other);
    assert_eq!(interrupting.stops().label(), "running 1 background command");
    assert_untouched(&w, &[]);
    switch_within(w.svc(), interrupting.force(), NOW).expect("forced");
    assert_eq!(w.host.killed(), [session("fix")]);
    assert_eq!(harness_of_fix(&w), other);
}

#[test]
fn an_agent_that_is_still_starting_is_switched_only_when_forced() {
    let (w, at, other) = fix(Doing::Idle);
    let started = Reported::main(MainEvent::Started);
    w.store.report(&session("fix"), started).expect("reports");
    let before = w.journal().steps();
    let interrupting = would_switch(&w, &at, &other);
    assert_eq!(
        interrupting.stops().activity(),
        Some(Interrupts::Session(Busy::Booting))
    );
    assert_untouched(&w, &before);
    switch_within(w.svc(), interrupting.force(), NOW).expect("forced");
    assert_eq!(harness_of_fix(&w), other);
}

#[test]
fn a_session_started_while_its_conversation_is_handed_over_keeps_its_harness() {
    let (w, at, other) = talking(None);
    let approved = go(&w, &at, &other);
    let w = Arc::new(w);
    let (world, cwd) = (Arc::downgrade(&w), at.cwd().to_path_buf());
    *w.harnesses.0.while_read.lock().expect("lock") = Some(Box::new(move || {
        let world = world.upgrade().expect("still there");
        world.launched_in("fix", Some(&cwd));
    }));
    let refused = switch_within(w.svc(), approved, NOW);
    assert!(matches!(refused, Err(Error::Changed(_))), "{refused:?}");
    assert_eq!(&harness_of_fix(&w), w.harness().id());
}

#[test]
fn an_agent_whose_launch_is_recorded_as_it_is_stopped_is_still_switched() {
    let (w, at, other) = fix(Doing::Idle);
    let approved = go(&w, &at, &other);
    let launched = stored(&w, "fix")
        .at_home(at.cwd())
        .launched_into(TranscriptRef::new("/t/fix"));
    let records = Arc::clone(&w.store.records);
    w.journal().meanwhile(move |nth| {
        if nth == 0 {
            let mut records = records.lock().expect("lock");
            records.insert(session("fix"), launched.clone());
        }
    });
    switch_within(w.svc(), approved, NOW).expect("switches");
    assert_eq!(harness_of_fix(&w), other);
}

#[test]
fn an_agent_of_a_harness_that_isnt_known_switches_away_only_while_it_isnt_running() {
    let (w, at, other) = fix(Doing::Idle);
    let unknown: HarnessId = "gone".parse().expect("parses");
    store(
        &w,
        "fix",
        AgentRecord::new(unknown.clone(), Some(prompt("go"))),
    );
    assert!(matches!(
        plan_switch(w.svc(), at.clone(), Asked::ByName, to(&other)),
        Err(Error::UnknownHarness(id)) if id == unknown
    ));
    w.host.sessions.lock().expect("lock").clear();
    switch_within(w.svc(), go(&w, &at, &other), NOW).expect("switches");
    assert_eq!(harness_of_fix(&w), other);
    assert_eq!(pending(&stored(&w, "fix")), "go");
}

#[test]
fn a_prompt_the_agent_never_saw_goes_to_the_next_harness_and_one_it_saw_doesnt() {
    for (seen, waits) in [(false, Some("fix the tests")), (true, None)] {
        for mode in [SwitchMode::Transfer, SwitchMode::ResumeLatest] {
            let mut w = World::new();
            let other = w.add_harness("other");
            let at = w.agent("fix", Doing::Idle);
            w.host.sessions.lock().expect("lock").clear();
            *w.host.create_fails.lock().expect("lock") = true;
            store(
                &w,
                "fix",
                AgentRecord::new(w.harness().id().clone(), Some(prompt("fix the tests"))),
            );
            start(w.svc(), &at, w.harness(), None).expect_err("no host");
            *w.host.create_fails.lock().expect("lock") = false;
            if seen {
                launch_fix(&w, &at);
                w.harnesses.0.active.store(true, Ordering::SeqCst);
            }

            let to = SwitchTo { mode, ..to(&other) };
            let approval = plan_switch(w.svc(), at, Asked::ByName, to).expect("plans");
            switch_within(w.svc(), free(approval), NOW).expect("switches");
            let record = stored(&w, "fix");
            assert_eq!(record.harness(), &other);
            assert_eq!(
                record.pending().map(|p| p.prompt().to_string()).as_deref(),
                waits
            );
            let launches = match waits {
                Some(_) => Launches::Never,
                None => Launches::ResumeLatest,
            };
            assert_eq!(record.launches(), &launches);
        }
    }
}

/// How the harness an agent was switched to got on. The last two are launched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Went {
    NeverStarted,
    Crashed,
    /// It never said that it saw its prompt.
    Worked,
}

const ASKED: (TranscriptSpeaker, &str) = (TranscriptSpeaker::User, "refactor auth");
/// Two turns nobody asked the agent for.
const FOUND: [(TranscriptSpeaker, &str); 2] = [
    (TranscriptSpeaker::User, "someone else's"),
    (TranscriptSpeaker::Assistant, "done"),
];
/// Three turns the agent had with the harness it was switched to.
const WORK: [(TranscriptSpeaker, &str); 3] = [
    (TranscriptSpeaker::User, "rename the token"),
    (TranscriptSpeaker::Assistant, "renamed"),
    (TranscriptSpeaker::User, "thanks"),
];

/// `fix`, launched into `/t/fix`, where `refactor auth` was asked. `typed`
/// waits, unseen. Every other harness would find someone else's conversation.
fn talking(typed: Option<&str>) -> (World, Startable, HarnessId) {
    let (w, at, other) = fix(Doing::Idle);
    has_turns(&w.harnesses.0, &[ASKED]);
    has_turns(&w.harnesses.1[0], &FOUND);
    let record = AgentRecord::new(w.harness().id().clone(), typed.map(prompt))
        .at_home(at.cwd())
        .launched_into(TranscriptRef::new("/t/fix"));
    store(&w, "fix", record);
    (w, at, other)
}

/// Nothing says which conversation `fix` is in, so one is guessed.
fn launched_unrecorded(w: &World, at: &Startable) {
    let guessed = AgentRecord::new(w.harness().id().clone(), None).launched_unrecorded();
    store(w, "fix", guessed.at_home(at.cwd()));
    w.store.activities.lock().expect("lock").clear();
}

fn try_switch(w: &World, at: &Startable, harness: &HarnessId, mode: SwitchMode) -> Result<Launch> {
    let to = SwitchTo {
        mode,
        ..to(harness)
    };
    let approval = plan_switch(w.svc(), at.clone(), Asked::ByName, to).expect("plans");
    switch_within(w.svc(), free(approval), NOW)
}

fn switch_and_exit(w: &World, at: &Startable, harness: &HarnessId, mode: SwitchMode, went: Went) {
    if went == Went::NeverStarted {
        *w.host.create_fails.lock().expect("lock") = true;
        try_switch(w, at, harness, mode).expect_err("no host");
        *w.host.create_fails.lock().expect("lock") = false;
        return;
    }
    try_switch(w, at, harness, mode).expect("switches");
    launch_fix(w, at);
    w.host.sessions.lock().expect("lock").clear();
    let mut others = w.harnesses.1.iter();
    let harness = others.find(|other| other.id() == harness).expect("added");
    match went {
        Went::Worked => has_turns(harness, &WORK),
        Went::NeverStarted | Went::Crashed => {
            *harness.conversation.lock().expect("lock") = None;
        }
    }
}

/// What the harness of `fix` is told as it starts.
fn launch_fix(w: &World, at: &Startable) -> Vec<String> {
    let spec = exec_spec(w.svc(), &session("fix"), at.cwd()).expect("launches");
    let told = spec.arguments().iter();
    told.map(|arg| arg.to_string_lossy().into_owned()).collect()
}

fn last_launched_in(harness: &FakeHarness) -> OwnConversation {
    let launched = harness.launched_in.lock().expect("lock");
    launched.last().expect("launched").clone()
}

fn in_its_own() -> OwnConversation {
    let current = Current {
        at: TranscriptRef::new("/t/fix"),
        talk: Talk::Unspoken,
    };
    crate::testing::last_in(current, [])
}

fn turns_to_hand_over(w: &World, at: &Startable) -> usize {
    match handoff_preview(w.svc(), at).expect("something to transfer") {
        HandoffPreview::Read { turns, .. } => turns,
        HandoffPreview::Waiting => panic!("it can be read"),
    }
}

const MODES: [SwitchMode; 2] = [SwitchMode::Transfer, SwitchMode::ResumeLatest];

#[test]
fn a_second_switch_goes_by_what_the_agent_did_after_the_first() {
    let whens = MODES.map(|first| {
        [Went::NeverStarted, Went::Crashed, Went::Worked].map(|went| {
            MODES.map(|then| {
                [None, Some("and the tests")]
                    .map(|typed| [false, true].map(|back| (first, went, then, typed, back)))
            })
        })
    });
    for when in whens.iter().flatten().flatten().flatten().flatten() {
        let (first, went, then, typed, back) = *when;
        let (mut w, at, other) = talking(typed);
        let third = w.add_harness("third");
        switch_and_exit(&w, &at, &other, first, went);
        let worked = went == Went::Worked;
        let turns = if worked { WORK.len() } else { 1 };
        assert_eq!(turns_to_hand_over(&w, &at), turns, "{when:?}");

        let target = if back { w.harness().id() } else { &third };
        try_switch(&w, &at, target, then).expect("switches");
        let record = stored(&w, "fix");
        assert_eq!(record.harness(), target, "{when:?}");
        let told = launch_fix(&w, &at).pop();
        let launched_in = last_launched_in(if back {
            &w.harnesses.0
        } else {
            &w.harnesses.1[1]
        });

        let waits = typed.filter(|_| !worked);
        if back && !worked {
            assert_eq!(launched_in, in_its_own(), "{when:?}");
            assert_eq!(told.as_deref(), waits, "{when:?}");
            continue;
        }
        match then {
            SwitchMode::Transfer => {
                let told = told.expect("handed over");
                let asked = if worked { WORK[0].1 } else { ASKED.1 };
                let others = [ASKED.1, FOUND[0].1, WORK[0].1];
                let has: Vec<_> = others.into_iter().filter(|t| told.contains(t)).collect();
                assert_eq!(has, [asked], "{when:?}: {told}");
                assert_eq!(told.matches("You are continuing").count(), 1, "{told}");
                let ends = waits.map(|typed| format!("instruction.\n\n{typed}"));
                let ends = ends.as_deref().unwrap_or("instruction.");
                assert!(told.ends_with(ends), "{when:?}: {told}");
                assert_eq!(launched_in, OwnConversation::NotYet, "{when:?}");
            }
            SwitchMode::ResumeLatest => {
                assert_eq!(told.as_deref(), waits, "{when:?}");
                let resumes = matches!(launched_in, OwnConversation::Unrecorded { .. });
                assert_eq!(resumes, waits.is_none(), "{when:?}");
            }
        }
    }
}

#[test]
fn the_way_back_outlives_every_switch_until_the_agent_does_something() {
    for then in MODES {
        let (mut w, at, other) = talking(Some("and the tests"));
        let third = w.add_harness("third");
        *w.harnesses.1[1].finds.lock().expect("lock") = Some(TranscriptRef::new("/t/found"));
        switch_and_exit(&w, &at, &other, SwitchMode::Transfer, Went::Crashed);
        switch_and_exit(&w, &at, &third, SwitchMode::ResumeLatest, Went::Crashed);
        store(
            &w,
            "older",
            AgentRecord::new(other, None).launched_unrecorded(),
        );
        let older = OwnConversation::of(&w.store, &session("older")).expect("reads");
        let OwnConversation::Unrecorded { others } = older else {
            panic!("nothing says: {older:?}");
        };
        assert!(others.contains(&TranscriptRef::new("/t/fix")), "{others:?}");

        try_switch(&w, &at, w.harness().id(), then).expect("switches back");
        assert_eq!(launch_fix(&w, &at), ["and the tests"]);
        assert_eq!(last_launched_in(&w.harnesses.0), in_its_own());
    }
}

#[test]
fn a_conversation_that_was_only_found_is_no_work_until_the_agent_is_prompted_there() {
    for prompted in [false, true] {
        let (w, at, other) = talking(None);
        let found = TranscriptRef::new("/t/found");
        *w.harnesses.1[0].finds.lock().expect("lock") = Some(found.clone());
        try_switch(&w, &at, &other, SwitchMode::ResumeLatest).expect("switches");
        launch_fix(&w, &at);
        if prompted {
            let user = MainEvent::Prompted(Input::User("go on".into()));
            let reported = Reported::main(user).at_transcript(Some(found));
            w.store.report(&session("fix"), reported).expect("reports");
        }
        w.host.sessions.lock().expect("lock").clear();
        assert_eq!(
            turns_to_hand_over(&w, &at),
            if prompted { FOUND.len() } else { 1 }
        );
    }
}

#[test]
fn a_handover_that_cant_be_read_again_waits_for_whichever_harness_is_next() {
    let (mut w, at, other) = talking(None);
    let third = w.add_harness("third");
    launched_unrecorded(&w, &at);
    switch_and_exit(&w, &at, &other, SwitchMode::Transfer, Went::NeverStarted);
    assert_eq!(handoff_preview(w.svc(), &at), Some(HandoffPreview::Waiting));
    let handed = pending(&stored(&w, "fix"));
    assert!(handed.contains(ASKED.1), "{handed}");
    switch_and_exit(&w, &at, &third, SwitchMode::Transfer, Went::NeverStarted);
    try_switch(&w, &at, w.harness().id(), SwitchMode::Transfer).expect("switches");
    assert_eq!(launch_fix(&w, &at), [handed]);
    assert_eq!(last_launched_in(&w.harnesses.0), OwnConversation::NotYet);
}

#[test]
fn what_a_harness_that_never_started_would_find_is_never_handed_over() {
    let (mut w, at, other) = talking(None);
    let third = w.add_harness("third");
    launched_unrecorded(&w, &at);
    switch_and_exit(
        &w,
        &at,
        &other,
        SwitchMode::ResumeLatest,
        Went::NeverStarted,
    );
    assert_eq!(handoff_preview(w.svc(), &at), None);
    try_switch(&w, &at, &third, SwitchMode::Transfer).expect("switches");
    assert_eq!(launch_fix(&w, &at), [""; 0]);
}

#[test]
fn a_prompt_typed_after_a_switch_joins_what_waits_unless_that_was_seen() {
    for mode in MODES {
        for went in [Went::NeverStarted, Went::Worked] {
            let (w, at, other) = talking(Some("and the tests"));
            switch_and_exit(&w, &at, &other, mode, went);
            let waited = pending(&stored(&w, "fix"));
            *w.host.create_fails.lock().expect("lock") = went == Went::Worked;
            let more = Some(prompt("then the docs"));
            let started = start(w.svc(), &at, &w.harnesses.1[0], more);
            if went == Went::Worked {
                started.expect_err("no host");
                *w.host.create_fails.lock().expect("lock") = false;
                assert_eq!(stored(&w, "fix").pending(), None, "it saw what waited");
                continue;
            }
            let told = pending(&stored(&w, "fix"));
            assert_eq!(told, format!("{waited}\n\nthen the docs"), "{mode:?}");
            w.host.sessions.lock().expect("lock").clear();
            try_switch(&w, &at, w.harness().id(), mode).expect("switches back");
            assert_eq!(
                launch_fix(&w, &at),
                ["and the tests\n\nthen the docs"],
                "{mode:?}"
            );
        }
    }
}

#[test]
fn a_prompt_typed_for_an_agent_that_would_resume_what_it_finds_starts_a_new_conversation() {
    let (w, at, other) = fix(Doing::Idle);
    switch_and_exit(
        &w,
        &at,
        &other,
        SwitchMode::ResumeLatest,
        Went::NeverStarted,
    );
    assert_eq!(stored(&w, "fix").launches(), &Launches::ResumeLatest);

    let start_other = |task| start(w.svc(), &at, &w.harnesses.1[0], task);
    *w.host.create_fails.lock().expect("lock") = true;
    start_other(Some(prompt("the docs"))).expect_err("no host");
    *w.host.create_fails.lock().expect("lock") = false;
    let withdrawn = stored(&w, "fix");
    assert_eq!(withdrawn.launches(), &Launches::ResumeLatest);

    start_other(Some(prompt("the docs"))).expect("starts");
    assert_eq!(launch_fix(&w, &at), ["the docs"]);
    assert_eq!(last_launched_in(&w.harnesses.1[0]), OwnConversation::NotYet);
}

#[test]
fn an_older_build_reads_what_a_switch_left_as_a_prompt_that_was_moved() {
    for mode in MODES {
        let (w, at, other) = talking(Some("and the tests"));
        switch_and_exit(&w, &at, &other, mode, Went::NeverStarted);
        let record = stored(&w, "fix");
        let mut json = serde_json::to_value(&record).expect("serializes");
        let read = |json: &serde_json::Value| -> AgentRecord {
            serde_json::from_value(json.clone()).expect("reads")
        };
        assert_eq!(read(&json), record);

        let whole = json.as_object_mut().expect("a record");
        whole.remove("came_from").expect("what it can't read");
        assert_eq!(whole["launches"], "never");
        let waits = json["pending"].as_object_mut().expect("a prompt waits");
        let handed = waits.remove("handed_over");
        assert_eq!(handed.is_some(), mode == SwitchMode::Transfer);
        assert_eq!(waits["opening"], "moved");
        assert_eq!(pending(&read(&json)), pending(&record));
    }
}

#[test]
fn an_agent_that_runs_the_harness_already_is_only_opened_unless_it_got_another_since() {
    let (w, at, other) = fix(Doing::Working);
    let already = || {
        let to = SwitchTo {
            model: Some("sonnet-4".parse().expect("model")),
            ..to(w.harness().id())
        };
        match plan_switch(w.svc(), at.clone(), Asked::ByName, to).expect("plans") {
            SwitchApproval::Already(already) => already,
            other => panic!("a switch: {other:?}"),
        }
    };
    let model = already().unset_model().map(ToString::to_string);
    assert_eq!(model.as_deref(), Some("sonnet-4"));
    already().open(w.svc()).expect("joins");
    assert_untouched(&w, &[]);

    let stale = already();
    store(&w, "fix", AgentRecord::new(other.clone(), None));
    let refused = stale.open(w.svc());
    assert!(matches!(refused, Err(Error::Changed(_))), "{refused:?}");
    assert_eq!(w.journal().steps(), []);
}

#[test]
fn an_agent_that_started_working_since_its_switch_was_planned_is_left_alone() {
    let (w, at, other) = fix(Doing::Idle);
    let approved = go(&w, &at, &other);
    w.prompts("fix");
    assert!(matches!(
        switch_within(w.svc(), approved, NOW),
        Err(Error::WouldStop { stops, .. }) if stops.activity() == Some(Interrupts::Session(Busy::Working))
    ));
    assert_untouched(&w, &[]);
}

#[test]
fn a_forced_switch_stops_no_command_that_started_since_it_was_shown() {
    let (w, at, other) = fix(Doing::Working);
    let forced = would_switch(&w, &at, &other).force();
    w.runs_commands("fix", &[("b1", "cargo test")]);
    assert!(matches!(
        switch_within(w.svc(), forced, NOW),
        Err(Error::WouldStop { stops, .. }) if stops.commands().is_some() && stops.activity().is_none()
    ));
    assert_untouched(&w, &[]);
}

#[test]
fn a_switch_of_a_session_started_again_since_the_plan_is_refused_untouched() {
    let (w, at, other) = fix(Doing::Idle);
    let stale = go(&w, &at, &other);
    let restart = plan_restart(w.svc(), at, Asked::ByName).expect("plans");
    let restart = restart.elsewhere().expect("not own").proceed();
    restart_within(w.svc(), restart, NOW).expect("restarts");
    let before = w.journal().steps();
    let refused = switch_within(w.svc(), stale, NOW);
    assert!(matches!(refused, Err(Error::Changed(_))), "{refused:?}");
    assert_untouched(&w, &before);
}

#[test]
fn a_switch_is_planned_only_for_the_session_that_was_shown() {
    let (w, at, other) = fix(Doing::Idle);
    let ask = |shown| plan_switch(w.svc(), at.clone(), Asked::Shown(shown), to(&other));
    ask(w.host.sessions().expect("lists").pop()).expect("plans what was shown");
    assert!(matches!(ask(None), Err(Error::Changed(_))));
}

#[test]
fn a_conversation_open_in_another_terminal_refuses_the_switch_before_and_after_the_plan() {
    let (w, at, other) = fix(Doing::Idle);
    let approved = go(&w, &at, &other);
    w.harnesses.0.lurk(at.cwd(), Lurking::Elsewhere);
    let refused = switch_within(w.svc(), approved, NOW);
    assert!(
        matches!(refused, Err(Error::OpenElsewhere { label: "fake", .. })),
        "{refused:?}"
    );
    assert!(matches!(
        plan_switch(w.svc(), at, Asked::ByName, to(&other)),
        Err(Error::OpenElsewhere { .. })
    ));
    assert_untouched(&w, &[]);
}

#[test]
fn an_exited_agent_whose_process_is_mid_task_is_switched_only_when_forced() {
    let mut w = World::new();
    let other = w.add_harness("other");
    let at = w.ghost("fix", Lurking::Survivor(SurvivorState::Busy));
    let interrupting = would_switch(&w, &at, &other);
    assert_eq!(interrupting.stops().activity(), Some(Interrupts::Survivor));
    assert_untouched(&w, &[]);
    switch_within(w.svc(), interrupting.force(), NOW).expect("forced");
    let steps = w.journal().steps();
    let at_step = |wanted: Step| steps.iter().position(|step| *step == wanted);
    let stopped = at_step(Step::Stop(at.cwd().to_path_buf())).expect("stopped");
    assert!(Some(stopped) < at_step(Step::Create(session("fix"))));
    assert_eq!(harness_of_fix(&w), other);
}

#[test]
fn a_running_session_with_no_record_is_never_stopped_by_a_switch() {
    let (w, at, other) = fix(Doing::Idle);
    w.store.records.lock().expect("lock").clear();
    assert!(matches!(
        plan_switch(w.svc(), at, Asked::ByName, to(&other)),
        Err(Error::NoRecord(name)) if name == session("fix")
    ));
    assert_eq!(w.journal().steps(), []);
}

#[test]
fn an_agent_with_no_record_is_started_with_the_harness_unless_it_got_a_session_since() {
    let (w, at, other) = fix(Doing::Idle);
    w.store.records.lock().expect("lock").clear();
    let sessions = std::mem::take(&mut *w.host.sessions.lock().expect("lock"));
    let stale = go(&w, &at, &other);
    *w.host.sessions.lock().expect("lock") = sessions;
    let refused = switch_within(w.svc(), stale, NOW);
    assert!(matches!(refused, Err(Error::Changed(_))), "{refused:?}");
    assert_eq!(w.journal().steps(), []);
    assert_eq!(w.store.record(&session("fix")).expect("reads"), None);

    w.host.sessions.lock().expect("lock").clear();
    switch_within(w.svc(), go(&w, &at, &other), NOW).expect("starts");
    assert_eq!(harness_of_fix(&w), other);
}

#[test]
fn a_switch_of_an_agent_switched_to_another_harness_since_is_refused() {
    let (mut w, at, other) = fix(Doing::Idle);
    let third = w.add_harness("third");
    w.host.sessions.lock().expect("lock").clear();
    let stale = go(&w, &at, &other);
    let record = AgentRecord::new(third.clone(), None).at_home(at.cwd());
    store(&w, "fix", record);
    let refused = switch_within(w.svc(), stale, NOW);
    assert!(matches!(refused, Err(Error::Changed(_))), "{refused:?}");
    assert_eq!(harness_of_fix(&w), third);
}

#[test]
fn switching_a_repo_session_harness_stops_live_replaces_record_and_checks_target_first() {
    let mut w = World::new();
    let other = w.add_harness("other");
    let cwd = Some(w.vcs.root.path().to_path_buf());
    w.add_session("api", SessionStatus::Live { cwd });
    api_launched(&w);

    w.harnesses.1[0].missing.store(true, Ordering::SeqCst);
    assert!(not_installed(&switch_api(&w, &other)));
    w.harnesses.1[0].missing.store(false, Ordering::SeqCst);
    w.own = Some(session("api"));
    assert!(matches!(
        switch_api(&w, &other),
        Err(Error::OwnSession(name)) if name == session("api")
    ));
    assert_eq!(w.host.killed(), []);
    assert_eq!(stored(&w, "api").harness(), w.harness().id());

    w.own = None;
    switch_api(&w, &other).expect("switches");
    assert_eq!(w.host.killed(), [session("api")]);
    assert_eq!(*w.store.repos.lock().expect("lock"), [w.vcs.root.clone()]);
    let updated = stored(&w, "api");
    assert_eq!(updated.harness(), &other);
    assert_eq!(updated.launches(), &Launches::ResumeLatest);
    // The old harness's activity is still in the store and isn't gone by.
    let late =
        Reported::main(MainEvent::Started).at_transcript(Some(TranscriptRef::new("/t/old.jsonl")));
    w.store.report(&session("api"), late).expect("reports");
    assert!(matches!(
        OwnConversation::of(&w.store, &session("api")).expect("own"),
        OwnConversation::Unrecorded { .. }
    ));
}

#[test]
fn switching_harnesses_with_conversation_history_hands_off_context_and_starts_fresh() {
    let mut w = World::new();
    let other = w.add_harness("other");
    has_turns(
        &w.harnesses.0,
        &[
            (TranscriptSpeaker::User, "refactor auth middleware"),
            (
                TranscriptSpeaker::Assistant,
                "I moved token parsing into auth.rs",
            ),
        ],
    );
    api_launched(&w);

    switch_api(&w, &other).expect("switches");
    let updated = stored(&w, "api");
    assert_eq!(updated.harness(), &other);
    assert_eq!(updated.launches(), &Launches::Never);
    assert!(pending(&updated).contains("refactor auth middleware"));
    assert!(pending(&updated).contains("git status"));
    assert_eq!(
        OwnConversation::of(&w.store, &session("api")).expect("own"),
        OwnConversation::NotYet
    );
}

#[test]
fn switching_a_no_repo_agent_preserves_its_task_and_can_resume_the_latest_conversation() {
    let mut w = World::new();
    let other = w.add_harness("other");
    let task = prompt("investigate logs");
    has_turns(
        &w.harnesses.0,
        &[(TranscriptSpeaker::User, "investigate logs")],
    );
    let folder = w.own_folder("notes");
    let record = AgentRecord::with_no_repo(w.harness().id().clone(), task.clone())
        .at_home(folder.path())
        .launched_into(TranscriptRef::new("/t/notes"));
    store(&w, "notes", record);
    w.harnesses.0.active.store(true, Ordering::SeqCst);
    let home = Home::Folder(folder);
    let at = home.startable(w.host.name_limit()).expect("hosted");

    assert_eq!(turns_to_hand_over(&w, &at), 1);

    let model: crate::names::ModelName = "sonnet-4".parse().expect("model");
    let to = SwitchTo {
        harness: other.clone(),
        model: Some(model.clone()),
        mode: SwitchMode::ResumeLatest,
    };
    let approval = plan_switch(w.svc(), at, Asked::ByName, to).expect("plans");
    switch_within(w.svc(), free(approval), NOW).expect("switches");
    let updated = stored(&w, "notes");
    assert_eq!(updated.harness(), &other);
    assert_eq!(updated.model(), Some(&model));
    assert_eq!(updated.task(), Some(&task));
    assert_eq!(updated.launches(), &Launches::ResumeLatest);
    assert_eq!(updated.pending(), None);
}

#[test]
fn switching_harnesses_when_conversation_read_fails_still_switches() {
    let mut w = World::new();
    let other = w.add_harness("other");
    let fails = &w.harnesses.0.conversation_fails;
    fails.store(true, Ordering::SeqCst);
    api_launched(&w);

    switch_api(&w, &other).expect("switches");
    let updated = stored(&w, "api");
    assert_eq!(updated.harness(), &other);
    assert_eq!(updated.launches(), &Launches::ResumeLatest);
    assert_eq!(updated.pending(), None);
}
