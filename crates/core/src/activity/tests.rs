use super::*;
use crate::transcript::{CallSeen, CallsSeen, Probe};

fn at(secs: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
}

fn run(events: Vec<(u64, Reported)>) -> Activity {
    let mut activity = None;
    for (secs, reported) in events {
        activity = Some(Activity::next(activity, reported, at(secs)));
    }
    activity.expect("succeeds")
}

fn main(event: impl Into<MainEvent>) -> Reported {
    Reported::main(event)
}

fn in_one(reported: Reported) -> Reported {
    reported.at_transcript(Some(TranscriptRef::new("one")))
}

fn sub(id: &str, event: impl Into<SubagentEvent>) -> Reported {
    Reported::subagent(AgentId::new(id), event)
}

fn pid(raw: u32) -> Pid {
    Pid::new(raw).expect("nonzero")
}

fn fresh(raw: u32) -> MainEvent {
    launched_into("old", Join::Fresh(pid(raw)))
}

fn untraced() -> MainEvent {
    MainEvent::Launched(Launched::Marked)
}

fn unspoken(at: &str) -> Current {
    Current {
        at: TranscriptRef::new(at),
        talk: Talk::Unspoken,
    }
}

fn launched_into(at: &str, join: Join) -> MainEvent {
    MainEvent::Launched(Launched::Into {
        join,
        opens: unspoken(at),
        run: Run::Again,
    })
}

fn start(id: &str, tool: &str) -> Common {
    Common::ToolStarted {
        id: ToolId::new(id),
        tool: tool.into(),
        target: None,
    }
}

fn end(id: &str) -> Common {
    Common::ToolFinished {
        id: ToolId::new(id),
    }
}

fn user(text: &str) -> MainEvent {
    MainEvent::Prompted(Input::User(text.into()))
}

fn asked(question: &str) -> Common {
    Common::Asked {
        question: question.into(),
        about: About::Unknown,
    }
}

fn finished(running: &[&str]) -> MainEvent {
    finished_with(running, &[])
}

fn command(id: &str, line: &str) -> ListedCommand {
    ListedCommand {
        id: id.parse().expect("shows"),
        command: line.parse().expect("not blank"),
        description: None,
    }
}

fn listing(commands: Vec<ListedCommand>) -> MainEvent {
    MainEvent::Finished {
        summary: None,
        running: Vec::new(),
        commands: CommandListing::Listed(commands),
    }
}

fn unknown_listing() -> MainEvent {
    MainEvent::Finished {
        summary: None,
        running: Vec::new(),
        commands: CommandListing::Unknown,
    }
}

fn running_at_least(activity: &Activity) -> Vec<(&str, Duration)> {
    activity
        .commands()
        .map(|commands| {
            commands
                .iter()
                .map(|c| (c.id.as_str(), c.running_at_least))
                .collect()
        })
        .unwrap_or_default()
}

fn tracked(activity: &Activity) -> Vec<&str> {
    activity
        .commands()
        .map(|commands| commands.iter().map(|c| c.id.as_str()).collect())
        .unwrap_or_default()
}

fn finished_with(running: &[&str], commands: &[&str]) -> MainEvent {
    MainEvent::Finished {
        summary: None,
        commands: CommandListing::Listed(
            commands.iter().map(|id| command(id, "sleep 9")).collect(),
        ),
        running: running
            .iter()
            .map(|id| Background {
                id: AgentId::new(*id),
                kind: "general-purpose".into(),
                description: None,
            })
            .collect(),
    }
}

fn started() -> SubagentEvent {
    SubagentEvent::Started {
        kind: "general-purpose".into(),
    }
}

fn stopped() -> SubagentEvent {
    SubagentEvent::Stopped
}

fn launched(tool: &str) -> SubagentEvent {
    SubagentEvent::Launched {
        tool: ToolId::new(tool),
        kind: "general-purpose".into(),
        description: "review".into(),
    }
}

fn questions(activity: &Activity) -> Vec<&str> {
    activity.asks.iter().map(|a| a.question.as_str()).collect()
}

#[test]
fn only_a_prompt_from_the_user_begins_an_activity_even_when_it_repeats_the_words() {
    let working = run(vec![
        (0, main(MainEvent::Started)),
        (1, main(user("fix it"))),
    ]);
    let next = |before: &Activity, event: MainEvent| {
        Activity::next(Some(before.clone()), main(event), at(9))
    };
    let done = next(&working, finished(&[]));
    assert!(
        !done.has_new_prompt_since(&working),
        "finishing is not beginning"
    );
    assert!(next(&working, user("and this")).has_new_prompt_since(&working));
    assert!(
        next(&done, user("fix it")).has_new_prompt_since(&done),
        "the same words again"
    );

    let delegating = next(&working, finished(&["a"]));
    let back = next(&delegating, MainEvent::Prompted(Input::Notification));
    assert!(
        !back.has_new_prompt_since(&delegating),
        "a subagent's result"
    );
    let woken = next(&done, MainEvent::Prompted(Input::Notification));
    assert!(!woken.has_new_prompt_since(&done), "a wake-up after rest");
    let restarted = next(&done, MainEvent::Started);
    assert!(
        !restarted.has_new_prompt_since(&done),
        "the session starting again"
    );
}

#[test]
fn an_activity_works_through_tools_and_finishes_unseen() {
    let activity = run(vec![
        (0, main(MainEvent::Started)),
        (10, in_one(main(user("fix it")))),
        (12, main(start("t1", "Bash"))),
        (40, main(end("t1"))),
    ]);
    assert_eq!(activity.state, State::Working { tools: Vec::new() });
    assert_eq!(
        activity.since,
        at(10),
        "moving between tools isn't a new state"
    );
    assert_eq!(activity.prompt(), Some("fix it"));
    let done = Activity::next(
        Some(activity),
        main(MainEvent::Finished {
            summary: Some("Fixed.".into()),
            running: Vec::new(),
            commands: CommandListing::Unknown,
        }),
        at(50),
    );
    assert_eq!(
        (done.state.clone(), done.since),
        (
            State::Done {
                summary: Some("Fixed.".into())
            },
            at(50)
        )
    );
    let seen = done.clone().acknowledged(at(60));
    assert_eq!(
        (seen.state, seen.heard, seen.events),
        (State::Idle, done.heard, done.events),
        "seeing isn't news"
    );
}

#[test]
fn parallel_tools_are_tracked_apart() {
    let activity = run(vec![
        (0, main(start("a", "Task"))),
        (1, main(start("b", "Task"))),
        (5, main(end("a"))),
    ]);
    assert_eq!(activity.current_tool().map(|t| t.id.as_str()), Some("b"));
    assert!(!activity.stale(at(900)), "the other task is still running");
}

#[test]
fn a_permission_prompt_is_answered_when_its_tool_ends() {
    let asking = run(vec![
        (0, main(user("go"))),
        (1, main(start("t", "Bash"))),
        (
            2,
            main(Common::Asked {
                question: "Bash: cargo build".into(),
                about: About::Call {
                    tool: "Bash".into(),
                    target: None,
                },
            }),
        ),
        (3, sub("x", launched("other"))),
        (4, main(end("parallel"))),
    ]);
    assert_eq!(
        questions(&asking),
        ["Bash: cargo build"],
        "other tools ending isn't an answer"
    );
    let ran = Activity::next(Some(asking), main(end("t")), at(9));
    assert_eq!(questions(&ran), [""; 0]);
    assert_eq!(
        (ran.state, ran.since),
        (State::Working { tools: Vec::new() }, at(0)),
        "asking isn't a new state"
    );
}

#[test]
fn a_question_without_a_tool_is_answered_by_the_askers_next_tool() {
    let answered = run(vec![
        (0, main(asked("Which DB?"))),
        (5, main(start("t", "Read"))),
    ]);
    assert_eq!(questions(&answered), [""; 0]);
}

#[test]
fn only_whoever_asked_can_answer() {
    let asking = run(vec![
        (0, main(start("agent", "Agent"))),
        (1, sub("a", started())),
        (1, sub("b", started())),
        (2, sub("a", start("x", "Bash"))),
        (3, sub("a", asked("Bash: rm -rf target"))),
        (4, sub("b", start("y", "Read"))),
        (5, sub("b", stopped())),
        (6, main(MainEvent::Compacted)),
    ]);
    assert_eq!(questions(&asking), ["Bash: rm -rf target"]);
    let answered = Activity::next(Some(asking), sub("a", end("x")), at(7));
    assert_eq!(questions(&answered), [""; 0]);
    assert_eq!(
        answered.current_tool().map(|t| t.name.as_str()),
        Some("Agent")
    );
}

#[test]
fn several_questions_wait_side_by_side() {
    let both = run(vec![
        (0, main(start("t", "Agent"))),
        (1, sub("a", launched("t"))),
        (1, sub("a", started())),
        (2, sub("a", asked("Bash: cargo test"))),
        (3, main(start("u", "Bash"))),
        (4, main(asked("Bash: git push"))),
    ]);
    assert_eq!(
        both.waiting().map(|w| (w.oldest.text, w.more)),
        Some(("Bash: cargo test", 1)),
        "longest wait first"
    );
    let one = Activity::next(Some(both), main(end("u")), at(5));
    assert_eq!(questions(&one), ["Bash: cargo test"]);
    let delegating = Activity::next(Some(one), main(finished(&["a"])), at(6));
    assert_eq!(
        (delegating.state.clone(), questions(&delegating)),
        (State::Delegating, vec!["Bash: cargo test"]),
        "a background subagent's prompt outlives the activity"
    );
    let done = Activity::next(Some(delegating), main(finished(&[])), at(7));
    assert_eq!(questions(&done), [""; 0], "its subagent is gone");
}

#[test]
fn a_permission_prompt_belongs_to_the_call_it_names() {
    let asking = run(vec![
        (0, main(start("rm", "Bash"))),
        (1, main(start("read", "Read"))),
        (
            2,
            main(Common::Asked {
                question: "Bash: rm -rf target".into(),
                about: About::Call {
                    tool: "Bash".into(),
                    target: None,
                },
            }),
        ),
        (3, main(end("read"))),
    ]);
    assert_eq!(
        questions(&asking),
        ["Bash: rm -rf target"],
        "the parallel Read ending isn't an answer"
    );
    let declined = Activity::next(Some(asking), main(Common::Declined), at(4));
    assert_eq!(questions(&declined), [""; 0]);
    assert_eq!(
        declined.current_tool(),
        None,
        "the declined call isn't running"
    );
}

#[test]
fn a_new_prompt_drops_questions_from_subagents_it_interrupted() {
    let next = run(vec![
        (0, main(start("t", "Agent"))),
        (1, sub("a", started())),
        (2, sub("a", asked("Bash: ls"))),
        (3, sub("b", launched("u"))),
        (4, sub("b", asked("Bash: pwd"))),
        (9, main(user("never mind"))),
    ]);
    assert_eq!(
        questions(&next),
        ["Bash: pwd"],
        "the background one still waits"
    );
}

#[test]
fn an_activity_left_waiting_on_background_subagents_is_delegating_until_they_report_back() {
    let delegating = run(vec![
        (0, main(user("review it"))),
        (1, main(start("t", "Agent"))),
        (2, sub("a", launched("t"))),
        (3, sub("a", started())),
        (4, main(finished(&["a"]))),
        (60, sub("a", start("x", "Read"))),
    ]);
    assert_eq!(delegating.state, State::Delegating);
    let subagent = &delegating.subagents[&AgentId::new("a")];
    assert_eq!(
        (
            subagent.launch,
            subagent.description.as_deref(),
            subagent.since
        ),
        (Launch::Background, Some("review"), at(2)),
        "a start after the launch keeps when it began"
    );
    let handed_back = run(vec![
        (0, in_one(main(user("review it")))),
        (1, sub("a", launched("t"))),
        (3, main(finished(&["a"]))),
        (90, main(MainEvent::Prompted(Input::Notification))),
        (91, sub("a", stopped())),
    ]);
    assert_eq!(
        handed_back.prompt(),
        Some("review it"),
        "a notification isn't the user's prompt"
    );
    assert_eq!(handed_back.running(at(92)), 0);
    assert!(
        handed_back.subagents[&AgentId::new("a")].is_finished(),
        "the finished one stays until the next prompt"
    );
    let done = Activity::next(Some(handed_back), main(finished(&[])), at(95));
    assert_eq!(done.state, State::Done { summary: None });
}

#[test]
fn a_subagent_asking_after_the_activity_stays_delegating() {
    let asking = run(vec![
        (0, sub("a", launched("t"))),
        (1, main(finished(&["a"]))),
        (2, sub("a", start("x", "Bash"))),
        (5, sub("a", asked("Bash: cargo test"))),
    ]);
    assert_eq!(
        (asking.state.clone(), questions(&asking)),
        (State::Delegating, vec!["Bash: cargo test"])
    );
    let answered = Activity::next(Some(asking), sub("a", end("x")), at(9));
    assert_eq!((answered.state, answered.since), (State::Delegating, at(1)));
}

fn lost_after() -> u64 {
    STALE_AFTER.as_secs() + 1
}

#[test]
fn a_background_subagent_nobody_has_heard_from_stops_counting_as_running() {
    let a = run(vec![
        (0, main(user("review it"))),
        (1, sub("a", launched("t"))),
        (2, main(finished(&["a"]))),
    ]);
    let a_id = AgentId::new("a");
    assert_eq!(a.running(at(2 + STALE_AFTER.as_secs())), 1);
    let later = at(2 + lost_after());
    assert_eq!(a.running(later), 0);
    assert_eq!(
        a.liveness(&a_id, later),
        Some(Liveness::Lost { since: at(2) })
    );
}

#[test]
fn a_quiet_subagent_with_a_tool_running_is_not_lost() {
    let a = run(vec![
        (1, sub("a", launched("t"))),
        (2, sub("a", start("x", "Bash"))),
    ]);
    assert_eq!(a.running(at(2 + 10 * lost_after())), 1);
}

#[test]
fn a_lost_subagent_that_reports_again_is_running_again() {
    let lost = run(vec![(1, sub("a", launched("t")))]);
    assert_eq!(lost.running(at(1 + lost_after())), 0);
    let back = Activity::next(Some(lost), sub("a", started()), at(1 + lost_after()));
    assert_eq!(back.running(at(2 + lost_after())), 1);
}

#[test]
fn a_finished_activity_listing_a_subagent_as_running_vouches_for_it() {
    let a = run(vec![
        (1, sub("a", launched("t"))),
        (2 + lost_after(), main(finished(&["a"]))),
    ]);
    assert_eq!(a.running(at(3 + lost_after())), 1);
}

#[test]
fn a_finished_activity_drops_a_background_subagent_it_does_not_list() {
    let a = run(vec![
        (1, sub("a", launched("t"))),
        (2, sub("b", launched("u"))),
        (3, main(finished(&["b"]))),
    ]);
    assert_eq!(
        a.subagents.keys().map(AgentId::as_str).collect::<Vec<_>>(),
        ["b"]
    );
}

#[test]
fn a_stop_that_arrives_before_the_start_leaves_the_subagent_finished() {
    let a = run(vec![
        (1, sub("a", stopped())),
        (2, sub("a", started())),
        (3, sub("a", start("x", "Bash"))),
    ]);
    assert_eq!(a.running(at(3)), 0);
    assert_eq!(
        a.liveness(&AgentId::new("a"), at(3)),
        Some(Liveness::Finished { at: at(1) })
    );
}

#[test]
fn a_background_launch_after_its_stop_keeps_it_finished_and_described() {
    let a = run(vec![(1, sub("a", stopped())), (2, sub("a", launched("t")))]);
    let subagent = &a.subagents[&AgentId::new("a")];
    assert!(subagent.is_finished());
    assert_eq!(
        (subagent.launch, subagent.label()),
        (Launch::Background, Some("review"))
    );
}

#[test]
fn a_stop_for_a_subagent_nothing_listed_is_never_drawn_or_counted() {
    let a = run(vec![(1, main(user("go"))), (2, sub("late", stopped()))]);
    assert!(a.subagents.is_empty());
    assert_eq!(a.running(at(3)), 0);
}

#[test]
fn a_listing_of_running_background_subagents_cannot_revive_one_that_already_stopped() {
    let a = run(vec![
        (1, main(user("go"))),
        (2, sub("late", stopped())),
        (3, main(finished(&["late"]))),
    ]);
    assert!(a.subagents.is_empty(), "{:?}", a.subagents);
}

#[test]
fn a_new_session_forgets_the_stops_it_was_holding() {
    let a = run(vec![
        (1, sub("a", stopped())),
        (2, main(MainEvent::Started)),
        (3, sub("a", started())),
    ]);
    assert_eq!(a.running(at(3)), 1);
}

#[test]
fn a_subagent_asking_is_waiting_not_lost() {
    let a = run(vec![
        (1, sub("a", launched("t"))),
        (2, sub("a", asked("Bash: rm -rf target"))),
    ]);
    let later = at(2 + 10 * lost_after());
    assert_eq!(a.running(later), 1);
    assert_eq!(a.lost(later), 0);
    let answered = Activity::next(Some(a), sub("a", end("x")), later);
    assert_eq!(answered.lost(later), 0, "answering is hearing from it");
}

#[test]
fn a_subagent_stored_without_when_it_was_heard_counts_from_when_its_agent_last_reported() {
    let time = r#"{"secs_since_epoch":10,"nanos_since_epoch":0}"#;
    let a = old_file(&format!(
        r#","subagents":{{"a":{{"kind":"Explore","description":null,"launch":"background","since":{time},"tools":[]}}}}"#
    ));
    assert_eq!(
        a.lost(at(10 + lost_after())),
        0,
        "counted from when its agent last reported, not from when it began"
    );
    assert_eq!(a.lost(at(20 + lost_after())), 1);
}

#[test]
fn a_subagent_keeps_when_it_was_heard_through_a_round_trip() {
    let a = run(vec![(1, sub("a", launched("t"))), (9, sub("a", started()))]);
    let json = serde_json::to_string(&a).expect("serializes");
    let back: Activity = serde_json::from_str(&json).expect("parses");
    assert_eq!(back.subagents[&AgentId::new("a")].heard, at(9));
}

#[test]
fn a_subagent_that_stops_takes_its_question_with_it() {
    let gone = run(vec![
        (0, sub("a", started())),
        (1, sub("a", asked("Bash: ls"))),
        (2, sub("a", stopped())),
    ]);
    assert_eq!(questions(&gone), [""; 0]);
}

#[test]
fn a_foreground_subagent_keeps_its_tool_running() {
    let working = run(vec![
        (0, main(start("t", "Agent"))),
        (1, sub("a", started())),
        (700, sub("a", start("x", "Bash"))),
    ]);
    assert_eq!(
        working.subagents[&AgentId::new("a")].launch,
        Launch::Foreground
    );
    assert!(!working.stale(at(2000)), "the Agent tool is still running");
    let back = run(vec![
        (0, main(start("t", "Agent"))),
        (1, sub("a", started())),
        (5, sub("a", stopped())),
        (6, main(end("t"))),
    ]);
    assert_eq!(back.running(at(6)), 0);
    let next = Activity::next(
        Some(back),
        Reported::main(MainEvent::Prompted(Input::User("again".into()))),
        at(6),
    );
    assert_eq!(
        next.subagents,
        BTreeMap::new(),
        "the next prompt clears them"
    );
}

#[test]
fn the_foreground_subagents_of_an_interrupted_activity_are_dropped_by_the_next_prompt() {
    let next = run(vec![
        (0, main(start("t", "Agent"))),
        (1, sub("a", started())),
        (2, sub("b", launched("u"))),
        (9, main(user("try again"))),
    ]);
    assert_eq!(
        next.subagents.keys().collect::<Vec<_>>(),
        [&AgentId::new("b")]
    );
}

#[test]
fn delegating_goes_stale_only_when_no_subagent_is_running_a_tool() {
    let quiet = run(vec![
        (0, sub("a", launched("t"))),
        (1, main(finished(&["a"]))),
    ]);
    assert!(!quiet.stale(at(200)));
    assert!(
        quiet.stale(at(400)),
        "interrupted, or its subagents died with the session"
    );
    let building = run(vec![
        (0, sub("a", launched("t"))),
        (1, main(finished(&["a"]))),
        (2, sub("a", start("x", "Bash"))),
    ]);
    assert!(
        !building.stale(at(3600)),
        "a subagent's long build isn't stuck"
    );
}

#[test]
fn a_new_or_ended_session_forgets_its_subagents_and_questions() {
    let resumed = run(vec![
        (0, sub("a", launched("t"))),
        (1, main(finished(&["a"]))),
        (2, sub("a", asked("Bash: ls"))),
        (9, main(MainEvent::Started)),
    ]);
    assert!(resumed.subagents.is_empty() && resumed.asks.is_empty());
    let stopped = run(vec![(0, sub("a", launched("t"))), (9, main(finished(&[])))]);
    assert!(
        stopped.subagents.is_empty(),
        "the activity's end says what's still running"
    );
}

#[test]
fn compacting_keeps_what_it_was_doing() {
    let compacting = run(vec![
        (0, main(start("t", "Read"))),
        (5, main(MainEvent::Compacted)),
    ]);
    assert_eq!(
        compacting.current_tool().map(|t| t.name.as_str()),
        Some("Read")
    );
    assert_eq!((compacting.heard, compacting.events), (at(5), 2));
}

#[test]
fn seeing_only_clears_done() {
    let asking = run(vec![(0, main(asked("run rm?")))]).acknowledged(at(5));
    assert_eq!(questions(&asking), ["run rm?"]);
}

#[test]
fn only_an_idle_wait_without_a_tool_goes_stale() {
    let thinking = run(vec![(0, main(user("go")))]);
    assert!(!thinking.stale(at(120)));
    assert!(thinking.stale(at(400)));
    let building = run(vec![(0, main(start("t", "Bash")))]);
    assert!(!building.stale(at(3600)), "a long build isn't stuck");
}

#[test]
fn files_from_earlier_versions_still_load() {
    let time = r#"{"secs_since_epoch":0,"nanos_since_epoch":0}"#;
    let old = format!(
        r#"{{"state":{{"kind":"asking","question":"run rm?"}},"since":{time},"prompt":null,"heard":{time},"events":3}}"#
    );
    let activity: Activity = serde_json::from_str(&old).expect("json");
    assert_eq!(
        (activity.events, questions(&activity)),
        (3, vec!["run rm?"])
    );
    let working = format!(
        r#"{{"state":{{"kind":"working","tools":[]}},"since":{time},"prompt":"go","heard":{time},"events":1}}"#
    );
    let activity: Activity = serde_json::from_str(&working).expect("json");
    assert!(activity.subagents.is_empty() && activity.asks.is_empty());
    let states = [
        State::Idle,
        State::Working {
            tools: vec![Tool {
                id: ToolId::new("t"),
                name: "Bash".into(),
                target: None,
                since: at(0),
            }],
        },
        State::Delegating,
        State::Done { summary: None },
        State::Failed {
            reason: "overloaded".into(),
        },
        State::Interrupted,
        State::Exited,
    ];
    for state in states {
        let mut activity = run(vec![
            (0, sub("a", started())),
            (1, sub("a", asked("Bash: ls"))),
            (2, main(asked("Edit"))),
        ]);
        activity.state = state;
        let json = serde_json::to_string(&activity).expect("json");
        assert_eq!(
            serde_json::from_str::<Activity>(&json).expect("succeeds"),
            activity,
            "{json}"
        );
    }
}

#[test]
fn a_session_that_only_just_started_gets_time_to_show_a_dialog() {
    let a = run(vec![
        (10, main(finished(&[]))),
        (20, main(MainEvent::Started)),
    ]);
    assert!(matches!(a.state, State::Idle) && a.session.is_booting());
    assert_eq!(a.hold(at(21)), Some(Hold::Booting));
    assert_eq!(a.hold(at(20 + BOOT_QUIET.as_secs())), None);
    let a = run(vec![
        (20, main(MainEvent::Started)),
        (21, main(user("go"))),
        (22, main(finished(&[]))),
    ]);
    assert!(!a.session.is_booting());
    assert_eq!(a.hold(at(23)), None);
}

#[test]
fn a_launched_agent_is_held_until_it_reports_or_the_launch_is_given_up_on() {
    let a = run(vec![(10, main(finished(&[]))), (20, main(fresh(7)))]);
    assert!(matches!(a.state, State::Idle) && a.session.is_booting());
    assert_eq!(a.hold(at(21)), Some(Hold::Booting));
    assert_eq!(
        a.hold(at(20 + LAUNCH_GRACE.as_secs() - 1)),
        Some(Hold::Booting)
    );
    let a = run(vec![
        (10, main(finished(&[]))),
        (20, main(fresh(7))),
        (21, main(MainEvent::Started)),
    ]);
    assert!(matches!(a.state, State::Idle) && a.session.is_booting());
    assert_eq!(a.hold(at(22)), Some(Hold::Booting));
    assert_eq!(a.hold(at(21 + BOOT_QUIET.as_secs())), None);
    let a = run(vec![(10, main(finished(&[]))), (20, main(fresh(7)))]);
    assert_eq!(
        a.hold(at(20 + LAUNCH_GRACE.as_secs())),
        None,
        "a launch that never came up doesn't refuse text for good"
    );
    assert!(a.asks.is_empty() && a.subagents.is_empty());
}

#[test]
fn a_launch_is_not_work_and_is_launching_only_until_the_grace_runs_out() {
    let a = run(vec![(10, main(user("go"))), (20, main(fresh(7)))]);
    assert!(!a.state.is_going(), "{:?}", a.state);
    assert_eq!(a.boot(at(21)), Some(Boot::Launching { since: at(20) }));
    assert_eq!(a.boot(at(20 + LAUNCH_GRACE.as_secs())), None);
    let reported = Activity::next(Some(a), main(MainEvent::Started), at(22));
    assert_eq!(
        reported.boot(at(23)),
        Some(Boot::Starting { since: at(22) })
    );
    assert_eq!(reported.boot(at(22 + BOOT_QUIET.as_secs())), None);
}

#[test]
fn a_working_agent_takes_text_because_the_harness_queues_it() {
    let working = run(vec![(10, main(user("go"))), (11, main(MainEvent::Started))]);
    let working = Activity::next(Some(working), main(user("go")), at(30));
    assert!(matches!(working.state, State::Working { .. }));
    assert_eq!(working.hold(at(31)), None);
    let delegating = run(vec![(10, main(user("go"))), (11, main(finished(&["a"])))]);
    assert!(matches!(delegating.state, State::Delegating));
    assert_eq!(delegating.hold(at(100)), None);
}

#[test]
fn an_open_question_holds_the_text_whoever_asked() {
    let asking = run(vec![(10, main(user("go"))), (11, main(asked("Bash: ls")))]);
    assert_eq!(asking.hold(at(100)), Some(Hold::Asking));
    let sub_asking = run(vec![
        (10, main(user("go"))),
        (11, sub("a", started())),
        (12, sub("a", asked("Bash: ls"))),
    ]);
    assert_eq!(sub_asking.hold(at(100)), Some(Hold::Asking));
    let answered = Activity::next(Some(asking), main(end("t")), at(101));
    assert_eq!(answered.hold(at(102)), None);
}

#[test]
fn an_ended_session_holds_the_text_so_it_cannot_reach_a_shell() {
    let ended = run(vec![(10, main(user("go"))), (11, main(MainEvent::Ended))]);
    assert_eq!(ended.hold(at(100)), Some(Hold::Ended));
}

#[test]
fn busy_names_what_a_restart_would_interrupt_and_agrees_with_hold() {
    let working = working_on_a_prompt();
    assert_eq!(working.busy(at(100)), Some(Busy::Working));
    let delegating = run(vec![(10, main(user("go"))), (11, main(finished(&["a"])))]);
    assert_eq!(delegating.busy(at(100)), Some(Busy::Delegating));
    let asking = run(vec![(10, main(user("go"))), (11, main(asked("Bash: ls")))]);
    assert_eq!(asking.busy(at(100)), Some(Busy::Asking));
    let booting = run(vec![(10, main(finished(&[]))), (20, main(fresh(7)))]);
    assert_eq!(booting.busy(at(21)), Some(Busy::Booting));
    assert_eq!(booting.busy(at(20 + LAUNCH_GRACE.as_secs())), None);
    let ended = run(vec![(10, main(user("go"))), (11, main(MainEvent::Ended))]);
    assert_eq!(
        ended.busy(at(100)),
        None,
        "an ended session has nothing to interrupt"
    );
    let idle = run(vec![(10, main(finished(&[])))]);
    assert_eq!(idle.busy(at(100)), None);
    for activity in [&working, &delegating, &asking, &booting, &ended, &idle] {
        let now = at(21);
        let expected = match activity.hold(now) {
            Some(Hold::Asking) => Some(Busy::Asking),
            Some(Hold::Booting) => Some(Busy::Booting),
            Some(Hold::Ended) => None,
            None => match activity.state {
                State::Working { .. } => Some(Busy::Working),
                State::Delegating => Some(Busy::Delegating),
                _ => None,
            },
        };
        assert_eq!(activity.busy(now), expected, "{:?}", activity.state);
    }
}

fn working_on_a_prompt() -> Activity {
    run(vec![(10, main(user("go"))), (11, main(started_tool("t1")))])
}

fn started_tool(id: &str) -> Common {
    Common::ToolStarted {
        id: ToolId::new(id),
        tool: "Bash".into(),
        target: None,
    }
}

fn asks_to_run(tool: &str, target: Option<&str>) -> Common {
    Common::Asked {
        question: tool.into(),
        about: About::Call {
            tool: tool.into(),
            target: target.map(Into::into),
        },
    }
}

/// Working on `t1` since 11, and asking to run it since 12.
fn asking_to_run_t1() -> Activity {
    Activity::next(
        Some(working_on_a_prompt()),
        main(asks_to_run("Bash", None)),
        at(12),
    )
}

fn stamp() -> crate::transcript::TranscriptStamp {
    crate::transcript::TranscriptStamp::new(1, None)
}

fn showing(calls: &[(&str, CallSeen)]) -> Probe {
    let calls = calls.iter().map(|(id, seen)| (ToolId::new(*id), *seen));
    Probe::Calls(stamp(), CallsSeen::of(calls).expect("one seen"))
}

fn started_at(secs: u64) -> CallSeen {
    CallSeen::Started(at(secs))
}

fn over_at(secs: u64) -> CallSeen {
    CallSeen::Over(at(secs))
}

fn proved(activity: &Activity, found: &Probe) -> Option<Move> {
    activity.standing()?.moved_by(found)
}

/// `activity` once a read of its transcript found `calls` as given.
fn shown(activity: Activity, calls: &[(&str, CallSeen)]) -> Activity {
    match proved(&activity, &showing(calls)) {
        Some(to) => activity.moved(&to, at(100)),
        None => activity,
    }
}

fn seen(activity: Activity, starts: &[(&str, u64)]) -> Activity {
    let calls: Vec<_> = starts.iter().map(|(id, s)| (*id, started_at(*s))).collect();
    shown(activity, &calls)
}

fn seen_starting(activity: Activity, secs: u64) -> Activity {
    let calls: Vec<String> = looked_for(&activity);
    let calls: Vec<(&str, u64)> = calls.iter().map(|id| (id.as_str(), secs)).collect();
    if calls.is_empty() {
        return activity;
    }
    seen(activity, &calls)
}

fn looked_for(activity: &Activity) -> Vec<String> {
    activity
        .standing()
        .iter()
        .flat_map(Standing::calls)
        .map(|id| id.as_str().to_string())
        .collect()
}

fn interrupts(activity: &Activity, secs: u64) -> Move {
    proved(activity, &Probe::Interrupted(stamp(), at(secs))).expect("going")
}

fn resumes(activity: &Activity) -> Move {
    proved(activity, &Probe::Going(stamp())).expect("stopped")
}

#[test]
fn a_call_that_starts_after_its_question_answers_it_and_is_what_the_agent_works_on() {
    let asking = asking_to_run_t1();
    assert_eq!(looked_for(&asking), ["t1"]);
    assert_eq!(asking.hold(at(13)), Some(Hold::Asking));
    let ran = seen_starting(asking.clone(), 13);
    assert_eq!(questions(&ran), [""; 0]);
    assert_eq!(ran.hold(at(13)), None);
    assert_eq!((&ran.state, ran.since), (&asking.state, asking.since));
    assert_eq!(
        ran.current_tool().map(|t| t.id.as_str()),
        Some("t1"),
        "it runs until its own end is reported"
    );
    assert_eq!(looked_for(&ran), [""; 0], "nothing is left to look for");
}

#[test]
fn a_call_that_started_no_later_than_its_question_leaves_it_open() {
    for secs in [11, 12] {
        let asking = seen_starting(asking_to_run_t1(), secs);
        assert_eq!(asking.hold(at(20)), Some(Hold::Asking), "started at {secs}");
    }
}

#[test]
fn a_call_that_asks_again_after_starting_waits_for_a_start_later_than_that() {
    let ran = seen_starting(asking_to_run_t1(), 13);
    let again = Activity::next(Some(ran), main(asks_to_run("Bash", None)), at(14));
    assert_eq!(questions(&seen_starting(again.clone(), 13)), ["Bash"]);
    assert_eq!(questions(&seen_starting(again, 15)), [""; 0]);
}

#[test]
fn a_start_proved_before_the_call_asked_again_cannot_answer_the_newer_question() {
    let asking = asking_to_run_t1();
    let allowed = proved(&asking, &showing(&[("t1", started_at(13))])).expect("allowed");
    let again = Activity::next(Some(asking), main(asks_to_run("Bash", None)), at(14));
    assert_eq!(again.clone().moved(&allowed, at(15)), again);
}

#[test]
fn a_call_turned_down_is_over_and_the_agent_works_on() {
    let asking = asking_to_run_t1();
    let refused = shown(asking.clone(), &[("t1", over_at(900))]);
    assert_eq!(questions(&refused), [""; 0]);
    assert_eq!(refused.hold(at(901)), None);
    assert_eq!(refused.state, State::Working { tools: Vec::new() });
    assert_eq!(refused.since, asking.since);
    assert!(
        !refused.stale(at(901)),
        "however long the question was open"
    );
}

#[test]
fn a_result_no_later_than_the_question_changes_nothing() {
    for secs in [11, 12] {
        let asking = asking_to_run_t1();
        assert_eq!(shown(asking.clone(), &[("t1", over_at(secs))]), asking);
    }
}

#[test]
fn a_call_with_both_a_start_and_a_result_is_over_whichever_is_read_first() {
    let (start, end) = (("t1", started_at(14)), ("t1", over_at(14)));
    for calls in [[start, end], [end, start]] {
        let over = shown(asking_to_run_t1(), &calls);
        assert_eq!((questions(&over), over.current_tool()), (vec![], None));
    }
}

#[test]
fn an_approved_call_already_seen_starting_runs_until_its_end_is_reported() {
    let ran = seen_starting(asking_to_run_t1(), 13);
    assert_eq!(shown(ran.clone(), &[("t1", over_at(14))]), ran);
    let over = Activity::next(Some(ran), main(end("t1")), at(15));
    assert_eq!((over.hold(at(15)), over.current_tool()), (None, None));
}

#[test]
fn a_result_and_the_hook_for_the_same_end_do_no_harm_in_either_order() {
    let asking = Activity::next(Some(asking_to_run_t1()), main(start("t2", "Edit")), at(13));
    let asking = Activity::next(Some(asking), main(asks_to_run("Edit", None)), at(14));
    let result = proved(&asking, &showing(&[("t1", over_at(15))])).expect("over");
    let hook = |activity| Activity::next(Some(activity), main(end("t1")), at(16));

    let read_first = hook(asking.clone().moved(&result, at(16)));
    let hook_first = hook(asking);
    assert_eq!(hook_first.clone().moved(&result, at(17)), hook_first);
    for activity in [read_first, hook_first] {
        assert_eq!(questions(&activity), ["Edit"]);
        assert_eq!(activity.current_tool().map(|t| t.id.as_str()), Some("t2"));
    }
}

#[test]
fn a_started_call_answers_only_the_question_about_it() {
    let mut asking = asking_to_run_t1();
    asking.asks.push(Ask {
        asker: Origin::Main,
        question: "which?".into(),
        answered_by: Answer::ToolEnding(ToolId::new("t2")),
        since: at(12),
    });
    let ran = seen_starting(asking, 13);
    assert_eq!(questions(&ran), ["which?"]);
    assert_eq!(ran.hold(at(14)), Some(Hold::Asking));
}

#[test]
fn a_transcript_is_read_only_for_a_harness_that_sends_no_events_and_named_one() {
    let transcript = TranscriptRef::new("/t/s.jsonl");
    let asking = asking_to_run_t1();
    for activity in [
        working_on_a_prompt(),
        asking.clone(),
        interrupted(working_on_a_prompt()),
    ] {
        let with = |interrupts, transcript: Option<&TranscriptRef>| Activity {
            interrupts,
            current: transcript.map(|at| unspoken(at.as_str()).into()),
            ..activity.clone()
        };
        assert_eq!(
            with(InterruptSignal::Transcript, Some(&transcript)).probeable(),
            activity.standing().map(|standing| (&transcript, standing))
        );
        for unread in [
            with(InterruptSignal::Reported, Some(&transcript)),
            with(InterruptSignal::Transcript, None),
        ] {
            assert_eq!(unread.probeable(), None);
        }
    }
}

#[test]
fn no_start_is_looked_for_without_a_question_about_a_running_call_of_the_agents_own() {
    let nothing_runs = run(vec![(10, main(user("go"))), (12, main(asked("Bash")))]);
    let subagents = run(vec![
        (0, main(start("agent", "Agent"))),
        (1, sub("a", started())),
        (2, sub("a", start("x", "Bash"))),
        (3, sub("a", asks_to_run("Bash", None))),
    ]);
    assert_eq!(
        subagents.waiting().and_then(|w| w.oldest.call),
        Some(&ToolId::new("x"))
    );
    for activity in [nothing_runs, subagents] {
        assert_eq!(looked_for(&activity), [""; 0]);
        assert_eq!(seen_starting(activity, 20).asks.len(), 1);
    }
}

#[test]
fn a_started_call_answers_its_own_question_and_not_a_subagents() {
    let both = run(vec![
        (0, main(start("t", "Agent"))),
        (1, sub("a", launched("t"))),
        (2, sub("a", start("x", "Bash"))),
        (3, sub("a", asks_to_run("Bash", None))),
        (4, main(start("y", "Bash"))),
        (5, main(asks_to_run("Bash", None))),
    ]);
    assert_eq!(both.asks.len(), 2);
    let one = seen_starting(both, 6);
    assert_eq!(
        one.asks.iter().map(|a| &a.asker).collect::<Vec<_>>(),
        [&Origin::Subagent(AgentId::new("a"))]
    );
    assert_eq!(one.hold(at(7)), Some(Hold::Asking));
}

mod several_questions;

#[test]
fn an_agent_that_is_asking_can_still_be_found_interrupted() {
    let asking = asking_to_run_t1();
    let to = interrupts(&asking, 13);
    let stopped = asking.moved(&to, at(14));
    assert_eq!(
        (&stopped.state, stopped.since),
        (&State::Interrupted, at(13))
    );
    assert_eq!(questions(&stopped), [""; 0]);
}

fn interrupted(working: Activity) -> Activity {
    let to = interrupts(&working, 20);
    working.moved(&to, at(21))
}

fn prompted_again(activity: Activity) -> Activity {
    Activity::next(Some(activity), main(user("and another")), at(15))
}

#[test]
fn an_interrupt_proved_at_the_current_report_takes_a_working_agent_to_rest() {
    let stopped = interrupted(working_on_a_prompt());
    assert_eq!(stopped.state, State::Interrupted);
    assert_eq!(stopped.since, at(20));
    assert_eq!(stopped.hold(at(21)), None);
}

#[test]
fn a_delegating_agent_is_going_and_an_interrupt_ends_it() {
    let delegating = run(vec![
        (10, main(user("go"))),
        (11, sub("a", launched("t"))),
        (12, main(finished(&["a"]))),
    ]);
    assert!(matches!(delegating.state, State::Delegating));
    assert_eq!(interrupted(delegating).state, State::Interrupted);
}

#[test]
fn an_interrupt_proved_before_a_newer_prompt_cannot_idle_the_newer_turn() {
    let working = working_on_a_prompt();
    let stale = interrupts(&working, 20);
    let newer = prompted_again(working);
    let after = newer.clone().moved(&stale, at(21));
    assert_eq!(after, newer, "unchanged");
    assert!(matches!(after.state, State::Working { .. }));
}

#[test]
fn an_interrupt_proved_before_any_later_report_is_dropped_too() {
    let working = working_on_a_prompt();
    let stale = interrupts(&working, 20);
    let later = Activity::next(Some(working), main(started_tool("t2")), at(15));
    assert_eq!(later.clone().moved(&stale, at(21)), later);
}

#[test]
fn only_a_going_activity_can_be_proved_going_and_only_an_interrupted_one_stopped() {
    for state in [
        State::Idle,
        State::Done { summary: None },
        State::Failed {
            reason: "overloaded".into(),
        },
        State::Exited,
    ] {
        let mut resting = working_on_a_prompt();
        resting.state = state;
        assert_eq!(resting.standing(), None);
    }
    let working = working_on_a_prompt();
    assert!(matches!(working.standing(), Some(Standing::Going(_))));
    let stopped = interrupted(working);
    assert!(matches!(stopped.standing(), Some(Standing::Stopped(_))));
}

#[test]
fn the_proof_says_from_when_a_transcript_record_counts() {
    let working = working_on_a_prompt();
    assert_eq!(
        working.standing().as_ref().map(Standing::after),
        Some(at(10))
    );
    let stopped = interrupted(working);
    assert_eq!(
        stopped.standing().as_ref().map(Standing::after),
        Some(at(20))
    );
}

#[test]
fn an_interrupt_closes_questions_and_foreground_subagents_but_not_background_ones() {
    let working = run(vec![
        (10, main(user("go"))),
        (11, sub("fg", started())),
        (
            12,
            Reported::subagent(
                AgentId::new("bg"),
                SubagentEvent::Launched {
                    tool: ToolId::new("launch"),
                    kind: "Explore".into(),
                    description: "look".into(),
                },
            ),
        ),
        (13, sub("fg", asked("Bash: ls"))),
        (14, sub("bg", asked("Read"))),
        (15, main(asked("Edit"))),
    ]);
    assert_eq!(working.asks.len(), 3);
    let stopped = interrupted(working);
    assert_eq!(
        stopped
            .subagents
            .keys()
            .map(AgentId::as_str)
            .collect::<Vec<_>>(),
        ["bg"]
    );
    assert_eq!(questions(&stopped), ["Read"]);
    assert_eq!(
        stopped.running(at(20)),
        1,
        "a background subagent still runs"
    );
}

#[test]
fn a_tool_finishing_late_does_not_wake_an_interrupted_agent() {
    let stopped = interrupted(working_on_a_prompt());
    let late = Activity::next(Some(stopped), main(end("t1")), at(21));
    assert_eq!(late.state, State::Interrupted);
}

#[test]
fn the_next_prompt_after_an_interrupt_starts_a_new_activity() {
    let next = Activity::next(
        Some(interrupted(working_on_a_prompt())),
        in_one(main(user("try again"))),
        at(30),
    );
    assert!(matches!(next.state, State::Working { .. }));
    assert_eq!(next.prompt(), Some("try again"));
}

#[test]
fn an_interrupted_agent_goes_back_to_work_only_under_a_proof_that_is_still_current() {
    let stopped = interrupted(working_on_a_prompt());
    let on = resumes(&stopped);
    let resumed = stopped.clone().moved(&on, at(40));
    assert!(matches!(resumed.state, State::Working { ref tools } if tools.is_empty()));
    assert_eq!(resumed.since, at(40));
    let moved_on = Activity::next(Some(stopped), main(user("again")), at(35));
    assert_eq!(moved_on.clone().moved(&on, at(40)), moved_on);
}

#[test]
fn a_move_leaves_every_other_proof_made_before_it_out_of_date() {
    let asking = asking_to_run_t1();
    let allowed = proved(&asking, &showing(&[("t1", started_at(13))])).expect("allowed");
    let interrupted = interrupts(&asking, 13);
    let stopped = self::interrupted(working_on_a_prompt());
    let on = resumes(&stopped);
    for (activity, first, second) in [
        (asking.clone(), &allowed, &interrupted),
        (asking, &interrupted, &allowed),
        (stopped, &on, &on),
    ] {
        let once = activity.moved(first, at(30));
        assert_eq!(once.clone().moved(second, at(40)), once);
    }
}

#[test]
fn a_tool_that_just_started_does_not_hold_typing() {
    let working = working_on_a_prompt();
    assert_eq!(working.hold(at(11)), None);
    let delegating = run(vec![
        (10, main(user("go"))),
        (11, sub("a", started())),
        (12, sub("a", started_tool("s1"))),
    ]);
    assert_eq!(delegating.hold(at(12)), None);
}

#[test]
fn reports_from_a_replaced_process_are_ignored_after_a_launch() {
    let from = |pids: &[u32], event| {
        main(event).from_lineage(Lineage::Traced(
            pids.iter().filter_map(|p| Pid::new(*p)).collect(),
        ))
    };
    let a = run(vec![
        (10, main(finished(&[]))),
        (20, main(fresh(7))),
        (21, from(&[99, 98], finished(&[]))),
    ]);
    assert!(matches!(a.state, State::Idle) && a.session.is_booting());
    assert_eq!(a.heard, at(20));
    let a = run(vec![
        (20, main(fresh(7))),
        (21, from(&[50, 7, 3], MainEvent::Started)),
    ]);
    assert!(matches!(a.state, State::Idle));
}

fn sent_by(process: u32, transcript: &str, reported: Reported) -> Reported {
    reported
        .from_lineage(Lineage::Traced(vec![pid(50), pid(process)]))
        .at_transcript(Some(TranscriptRef::new(transcript)))
}

fn talking_in_the_old_transcript() -> Vec<(u64, Reported)> {
    vec![
        (10, main(fresh(7))),
        (11, sent_by(7, "old", main(user("go")))),
        (12, sent_by(7, "old", main(finished(&[])))),
    ]
}

fn moved_to_a_worker() -> Vec<(u64, Reported)> {
    let mut reports = talking_in_the_old_transcript();
    reports.push((
        20,
        sent_by(99, "new", main(user("more"))).continuing(TranscriptRef::new("old")),
    ));
    reports
}

#[test]
fn a_conversation_that_moved_to_another_process_is_still_heard() {
    let a = run(moved_to_a_worker());
    assert!(matches!(a.state, State::Working { .. }));
    assert_eq!(a.transcript(), Some(&TranscriptRef::new("new")));
}

#[test]
fn a_worker_that_starts_a_new_conversation_is_still_heard() {
    let mut reports = moved_to_a_worker();
    reports.push((21, sent_by(99, "cleared", main(MainEvent::Started))));
    reports.push((22, sent_by(99, "cleared", main(finished(&[])))));
    assert_eq!(run(reports).heard, at(22));
}

#[test]
fn a_subagent_can_be_the_first_heard_after_a_move() {
    let mut reports = talking_in_the_old_transcript();
    reports.push((
        20,
        sent_by(99, "new", sub("a", started())).continuing(TranscriptRef::new("old")),
    ));
    reports.push((21, sent_by(99, "new", main(finished(&[])))));
    let a = run(reports);
    assert_eq!(a.heard, at(21));
    assert_eq!(a.transcript(), Some(&TranscriptRef::new("new")));
}

#[test]
fn whichever_transcript_a_subagent_names_is_not_recorded_as_the_agents() {
    let mut reports = talking_in_the_old_transcript();
    reports.push((20, sent_by(7, "other", sub("a", started()))));
    let a = run(reports);
    assert_eq!(a.heard, at(20));
    assert_eq!(a.transcript(), Some(&TranscriptRef::new("old")));
}

#[test]
fn the_process_a_conversation_left_cannot_end_it() {
    for worker_descends_from in [99, 7] {
        let mut reports = talking_in_the_old_transcript();
        reports.push((
            20,
            sent_by(worker_descends_from, "new", main(user("more")))
                .continuing(TranscriptRef::new("old")),
        ));
        reports.push((21, sent_by(7, "old", main(MainEvent::Ended))));
        let a = run(reports);
        assert!(matches!(a.state, State::Working { .. }));
        assert_eq!(a.transcript(), Some(&TranscriptRef::new("new")));
    }
}

#[test]
fn the_process_a_conversation_left_cannot_end_it_when_the_move_went_unseen() {
    let mut reports = talking_in_the_old_transcript();
    reports.push((20, sent_by(7, "new", main(user("more")))));
    reports.push((21, sent_by(7, "old", main(MainEvent::Ended))));
    assert_eq!(run(reports).heard, at(20));
}

#[test]
fn the_first_process_cannot_end_a_conversation_that_moved_twice() {
    let mut reports = moved_to_a_worker();
    reports.push((
        21,
        sent_by(98, "newer", main(user("more"))).continuing(TranscriptRef::new("new")),
    ));
    reports.push((22, sent_by(7, "old", main(MainEvent::Ended))));
    assert_eq!(run(reports).heard, at(21));
}

#[test]
fn the_process_a_conversation_left_cannot_finish_or_end_it() {
    let mut reports = moved_to_a_worker();
    reports.push((21, sent_by(7, "old", main(finished(&[])))));
    reports.push((22, sent_by(7, "old", main(MainEvent::Ended))));
    let a = run(reports);
    assert!(matches!(a.state, State::Working { .. }));
    assert_eq!(a.transcript(), Some(&TranscriptRef::new("new")));
}

#[test]
fn the_transcript_a_conversation_left_is_remembered_through_a_save() {
    let moved = run(moved_to_a_worker());
    let json = serde_json::to_string(&moved).expect("serializes");
    let read: Activity = serde_json::from_str(&json).expect("reads");
    assert_eq!(read, moved);
}

#[test]
fn a_prompt_in_the_transcript_it_left_is_the_agent_back_in_it() {
    let mut reports = moved_to_a_worker();
    reports.push((21, sent_by(7, "old", main(user("back")))));
    reports.push((22, sent_by(7, "old", main(finished(&[])))));
    let a = run(reports);
    assert!(matches!(a.state, State::Done { .. }), "{:?}", a.state);
    assert_eq!(a.transcript(), Some(&TranscriptRef::new("old")));
}

#[test]
fn a_session_whose_subagent_reported_first_can_still_end() {
    let mut reports = talking_in_the_old_transcript();
    reports.push((20, main(launched_into("another", Join::Untraced))));
    reports.push((
        21,
        sent_by(
            8,
            "another",
            Reported::subagent(AgentId::new("a"), start("t", "Bash")),
        ),
    ));
    reports.push((22, sent_by(8, "another", main(MainEvent::Ended))));
    assert!(matches!(run(reports).state, State::Exited));
}

#[test]
fn a_subagent_of_the_last_run_reporting_late_does_not_lose_the_conversation() {
    let mut reports = talking_in_the_old_transcript();
    reports.push((20, main(untraced())));
    reports.push((21, sent_by(7, "old", sub("a", started()))));
    assert_eq!(run(reports).transcript(), Some(&TranscriptRef::new("old")));
}

#[test]
fn every_transcript_the_agent_was_in_is_kept_across_launches_and_a_save() {
    let left = |ids: &[(&str, u64)]| {
        let left = ids
            .iter()
            .map(|(id, when)| (TranscriptRef::new(*id), at(*when)));
        left.collect::<BTreeMap<_, _>>()
    };
    let mut reports = moved_to_a_worker();
    reports.push((21, main(launched_into("next", Join::Untraced))));
    let a = run(reports.clone());
    assert_eq!(*a.earlier(), left(&[("old", 20), ("new", 21)]));
    let json = serde_json::to_string(&a).expect("serializes");
    assert_eq!(serde_json::from_str::<Activity>(&json).expect("reads"), a);

    reports.push((22, sent_by(7, "old", main(user("back")))));
    assert_eq!(*run(reports).earlier(), left(&[("new", 21), ("next", 22)]));
}

#[test]
fn a_file_from_before_earlier_transcripts_were_kept_has_the_ones_left_behind() {
    let moved = run(moved_to_a_worker());
    let mut json = serde_json::to_value(&moved).expect("serializes");
    json.as_object_mut().expect("an object").remove("earlier");
    assert_eq!(
        serde_json::from_value::<Activity>(json).expect("reads"),
        moved
    );
}

#[test]
fn a_session_launched_into_the_transcript_it_left_is_heard() {
    let mut reports = moved_to_a_worker();
    reports.push((21, main(fresh(8))));
    reports.push((22, sent_by(8, "old", main(finished(&[])))));
    assert_eq!(run(reports).heard, at(22));
}

#[test]
fn the_first_process_cannot_finish_a_conversation_that_moved_twice() {
    let mut reports = moved_to_a_worker();
    reports.push((
        21,
        sent_by(98, "newer", main(user("more"))).continuing(TranscriptRef::new("new")),
    ));
    reports.push((22, sent_by(7, "old", main(finished(&[])))));
    reports.push((23, sent_by(99, "new", main(finished(&[])))));
    assert_eq!(run(reports).heard, at(21));
}

#[test]
fn a_question_from_the_transcript_it_left_is_shown() {
    let mut reports = moved_to_a_worker();
    let asked = Common::Asked {
        question: "which?".into(),
        about: About::Tool(ToolId::new("q")),
    };
    reports.push((21, sent_by(7, "old", main(asked))));
    assert_eq!(run(reports).asks.len(), 1);
}

#[test]
fn a_worker_that_resumes_the_transcript_it_left_is_heard() {
    let mut reports = moved_to_a_worker();
    reports.push((21, sent_by(99, "old", main(MainEvent::Started))));
    reports.push((22, sent_by(99, "old", main(MainEvent::Ended))));
    let a = run(reports);
    assert!(matches!(a.state, State::Exited));
    assert_eq!(a.transcript(), Some(&TranscriptRef::new("old")));
}

#[test]
fn a_launched_session_that_ends_before_reporting_anything_else_has_ended() {
    let mut reports = talking_in_the_old_transcript();
    reports.push((20, main(fresh(8))));
    reports.push((21, sent_by(8, "old", main(MainEvent::Ended))));
    assert!(matches!(run(reports).state, State::Exited));
}

#[test]
fn a_background_session_attached_to_can_end_before_reporting_anything_else() {
    let mut reports = talking_in_the_old_transcript();
    reports.push((20, main(launched_into("old", Join::Untraced))));
    let ended = sent_by(99, "stub", main(MainEvent::Ended));
    reports.push((21, ended.continuing(TranscriptRef::new("old"))));
    assert!(matches!(run(reports).state, State::Exited));
}

#[test]
fn an_untraced_process_of_another_conversation_cannot_move_or_end_a_launched_agent() {
    for late in [MainEvent::Ended, finished(&[]), MainEvent::Compacted] {
        for join in [Join::Fresh(pid(7)), Join::Untraced] {
            let launched = run(vec![(20, main(launched_into("mine", join)))]);
            let late = main(late.clone()).at_transcript(Some(TranscriptRef::new("theirs")));
            let after = Activity::next(Some(launched.clone()), late, at(21));
            assert_eq!(after, launched);
        }
    }
}

#[test]
fn a_background_session_of_a_removed_agent_cannot_move_a_new_one_that_joined_a_session() {
    let joined = run(vec![(
        20,
        main(MainEvent::Launched(Launched::Into {
            join: Join::Untraced,
            opens: unspoken("mine"),
            run: Run::First {
                current: None,
                earlier: BTreeMap::new(),
            },
        })),
    )]);
    let asks = || Common::Asked {
        question: "may I?".into(),
        about: About::Unknown,
    };
    for late in [
        main(finished(&[])),
        main(MainEvent::Compacted),
        main(MainEvent::Ended),
        main(asks()),
        sub("a", asks()),
    ] {
        let theirs = Some(TranscriptRef::new("theirs"));
        for late in [
            sent_by(99, "theirs", late.clone()),
            late.at_transcript(theirs),
        ] {
            let after = Activity::next(Some(joined.clone()), late, at(21));
            assert_eq!(after, joined);
        }
    }
    let own = Activity::next(
        Some(joined),
        sent_by(98, "mine", main(finished(&[]))),
        at(22),
    );
    assert_eq!(own.heard, at(22));
}

#[test]
fn a_first_launch_has_nothing_of_what_was_reported_under_its_name() {
    let mut reports = moved_to_a_worker();
    let first = MainEvent::Launched(Launched::Into {
        join: Join::Fresh(pid(8)),
        opens: unspoken("mine"),
        run: Run::First {
            current: None,
            earlier: BTreeMap::new(),
        },
    });
    reports.push((21, main(first.clone())));
    assert_eq!(run(reports), run(vec![(21, main(first))]));
}

#[test]
fn a_conversation_is_spoken_in_once_prompted_and_a_move_carries_that() {
    let talk = |reports| run(reports).current.expect("in one").current.talk;
    assert_eq!(talk(vec![(10, main(fresh(7)))]), Talk::Unspoken);
    assert_eq!(talk(talking_in_the_old_transcript()), Talk::Spoken);
    let mut moved = talking_in_the_old_transcript();
    let on = sent_by(99, "new", main(finished(&[])));
    moved.push((20, on.continuing(TranscriptRef::new("old"))));
    assert_eq!(talk(moved), Talk::Spoken);
    let mut cleared = talking_in_the_old_transcript();
    cleared.push((20, sent_by(7, "cleared", main(MainEvent::Started))));
    assert_eq!(talk(cleared), Talk::Unspoken);
}

#[test]
fn a_title_stays_with_its_conversation_through_a_save_and_a_restart_and_no_further() {
    let old = TranscriptRef::new("old");
    let titled = || {
        let titled = run(talking_in_the_old_transcript());
        let titled = titled.entitled(&old, "Graph".parse().expect("a title"));
        let saved = serde_json::to_vec(&titled).expect("writes");
        serde_json::from_slice::<Activity>(&saved).expect("reads")
    };
    let after = |event: Reported| {
        let next = Activity::next(Some(titled()), event, at(20));
        let now = next.current.expect("in one");
        (now.current.at, now.title.map(String::from))
    };
    let graph = Some("Graph".to_string());
    assert_eq!(titled().events, run(talking_in_the_old_transcript()).events);
    assert_eq!(
        after(Reported::main(launched_into("old", Join::Untraced))),
        (old.clone(), graph.clone())
    );
    let moved = sent_by(99, "new", main(finished(&[]))).continuing(old.clone());
    assert_eq!(after(moved), (TranscriptRef::new("new"), graph.clone()));
    let cleared = TranscriptRef::new("cleared");
    assert_eq!(
        after(sent_by(7, "cleared", main(MainEvent::Started))),
        (cleared.clone(), None)
    );
    assert_eq!(
        after(Reported::main(launched_into("cleared", Join::Untraced))),
        (cleared.clone(), None)
    );
    let late = titled().entitled(&cleared, "Other".parse().expect("a title"));
    assert_eq!(late.current.expect("in one").title.map(String::from), graph);
}

#[test]
fn a_prompt_stays_with_the_conversation_it_was_given_in() {
    let asked = || run(talking_in_the_old_transcript());
    let after = |events: Vec<Reported>| {
        events
            .into_iter()
            .fold(asked(), |a, event| Activity::next(Some(a), event, at(20)))
    };
    let notified = || main(MainEvent::Prompted(Input::Notification));
    let cleared = || sent_by(7, "cleared", main(MainEvent::Started));
    let moved = sent_by(99, "new", notified()).continuing(TranscriptRef::new("old"));
    for kept in [
        vec![sent_by(7, "old", notified())],
        vec![main(launched_into("old", Join::Untraced))],
        vec![moved],
    ] {
        assert_eq!(after(kept.clone()).prompt(), Some("go"), "{kept:?}");
    }
    for left in [
        vec![cleared()],
        vec![cleared(), sent_by(7, "cleared", notified())],
        vec![main(launched_into("cleared", Join::Untraced))],
    ] {
        assert_eq!(after(left.clone()).prompt(), None, "{left:?}");
    }
}

#[test]
fn a_file_has_the_prompt_where_an_older_binary_does() {
    let asked = run(talking_in_the_old_transcript());
    let mut json = serde_json::to_value(&asked).expect("json");
    assert_eq!(json["prompt"], "go");
    let read = |json| serde_json::from_value::<Activity>(json).expect("reads");
    assert_eq!(read(json.clone()), asked);
    json["talk"] = "unspoken".into();
    assert_eq!(read(json).prompt(), None, "kept from before a clear");
}

#[test]
fn a_prompt_kept_before_prompts_were_counted_is_still_read() {
    let mut json = serde_json::to_value(run(talking_in_the_old_transcript())).expect("json");
    let fields = json.as_object_mut().expect("an object");
    fields.remove("talk").expect("talk");
    fields.remove("prompts").expect("prompts");
    let read = serde_json::from_value::<Activity>(json).expect("reads");
    assert_eq!(read.prompt().map(ToString::to_string), Some("go".into()));
}

#[test]
fn another_conversations_process_is_not_heard() {
    let mut reports = talking_in_the_old_transcript();
    reports.push((20, sent_by(99, "other", main(user("more")))));
    reports.push((
        21,
        sent_by(99, "new", main(user("more"))).continuing(TranscriptRef::new("elsewhere")),
    ));
    assert_eq!(run(reports).heard, at(12));
}

#[test]
fn a_replaced_process_is_not_heard_before_the_new_one_reports() {
    let mut reports = talking_in_the_old_transcript();
    reports.push((20, main(fresh(8))));
    reports.push((21, sent_by(7, "old", main(user("more")))));
    reports.push((
        22,
        sent_by(99, "new", main(user("more"))).continuing(TranscriptRef::new("old")),
    ));
    assert_eq!(run(reports).heard, at(20));
}

#[test]
fn a_replaced_process_on_the_same_transcript_cannot_end_the_new_session() {
    for mut reports in [talking_in_the_old_transcript(), moved_to_a_worker()] {
        reports.push((30, main(fresh(8))));
        reports.push((31, sent_by(8, "old", main(user("again")))));
        reports.push((32, sent_by(7, "old", main(MainEvent::Ended))));
        reports.push((33, sent_by(99, "new", main(MainEvent::Ended))));
        assert_eq!(run(reports).heard, at(31));
    }
}

#[test]
fn untraceable_or_unrecorded_reports_are_accepted() {
    let a = run(vec![(20, main(fresh(7))), (21, main(MainEvent::Started))]);
    assert!(matches!(a.state, State::Idle), "no lineage");
    let a = run(vec![
        (20, main(untraced())),
        (
            21,
            main(MainEvent::Started).from_lineage(Lineage::Traced(vec![pid(99)])),
        ),
    ]);
    assert!(matches!(a.state, State::Idle), "reattached session");
    let a = run(vec![(
        21,
        main(MainEvent::Started).from_lineage(Lineage::Traced(vec![pid(99)])),
    )]);
    assert!(matches!(a.state, State::Idle), "old record");
}

#[test]
fn a_launch_vouches_only_for_its_own_boot() {
    let launched = run(vec![(0, main(untraced()))]);
    assert_eq!(launched.session.launched_at(), Some(at(0)));
    let started = Activity::next(Some(launched.clone()), main(MainEvent::Started), at(1));
    assert_eq!(
        started.session.launched_at(),
        None,
        "its session has reported, so heard takes over"
    );
    let ended = Activity::next(Some(launched), main(MainEvent::Ended), at(2));
    assert_eq!(
        ended.session.launched_at(),
        None,
        "a gone session can't vouch for the next"
    );
}

#[test]
fn a_tool_starting_after_its_subagent_stopped_isnt_running() {
    let a = run(vec![
        (0, sub("a", started())),
        (1, sub("a", stopped())),
        (2, sub("a", start("x", "Bash"))),
    ]);
    let subagent = &a.subagents[&AgentId::new("a")];
    assert_eq!(
        (subagent.status.clone(), subagent.tools().len()),
        (SubagentStatus::Finished { at: at(1) }, 0)
    );
    assert!(!a.stale(at(3)) && a.running(at(3)) == 0);
    let working = run(vec![(0, main(user("go")))]);
    assert!(working.stale(at(400)), "no subagent keeps it busy");
    let a = run(vec![
        (0, main(user("go"))),
        (1, sub("a", launched("t"))),
        (2, sub("a", stopped())),
        (3, sub("a", start("x", "Bash"))),
    ]);
    assert!(a.stale(at(400)), "a stopped subagent's tool can't hold it");
}

fn old_file(extra: &str) -> Activity {
    let time = r#"{"secs_since_epoch":20,"nanos_since_epoch":0}"#;
    let json = format!(
        r#"{{"state":{{"kind":"idle"}},"since":{time},"prompt":null,"heard":{time},"events":1{extra}}}"#
    );
    serde_json::from_str(&json).expect("json")
}

#[test]
fn sessions_from_the_separate_fields_still_load() {
    let time = r#"{"secs_since_epoch":20,"nanos_since_epoch":0}"#;
    assert_eq!(
        old_file("").session,
        Session::Live {
            join: Join::Untraced
        }
    );
    assert_eq!(
        old_file(r#","launcher":7"#).session,
        Session::Live {
            join: Join::Fresh(pid(7))
        }
    );
    assert_eq!(
        old_file(r#","booting":true,"launcher":7"#).session,
        Session::Booting {
            join: Join::Fresh(pid(7))
        }
    );
    assert_eq!(
        old_file(&format!(
            r#","booting":true,"launcher":7,"launched":{time}"#
        ))
        .session,
        Session::Launched {
            join: Join::Fresh(pid(7)),
            at: at(20)
        }
    );
    assert_eq!(
        old_file(&format!(r#","booting":false,"launched":{time}"#)).session,
        Session::LaunchReported {
            join: Join::Untraced,
            at: at(20)
        }
    );
    assert_eq!(
        old_file(r#","launcher":0"#).session,
        Session::Live {
            join: Join::Untraced
        },
        "zero was never a process"
    );
}

#[test]
fn subagents_from_the_separate_fields_still_load() {
    let time = r#"{"secs_since_epoch":20,"nanos_since_epoch":0}"#;
    let tool = format!(r#"{{"id":"x","name":"Bash","target":null,"since":{time}}}"#);
    let subagent = |extra: &str| {
        let a = old_file(&format!(
            r#","subagents":{{"a":{{"kind":"Explore","description":null,"launch":"background","since":{time}{extra}}}}}"#
        ));
        a.subagents[&AgentId::new("a")].clone()
    };
    let running = subagent(&format!(r#","tools":[{tool}]"#));
    assert!(matches!(
        running.liveness(at(0), Waiting::Off),
        Liveness::Running { tools } if tools.len() == 1
    ));
    let finished = subagent(&format!(r#","tools":[],"finished":{time}"#));
    assert_eq!(
        finished.liveness(at(0), Waiting::Off),
        Liveness::Finished { at: at(20) }
    );
    let bare = subagent("");
    assert!(matches!(
        bare.liveness(at(0), Waiting::Off),
        Liveness::Running { tools } if tools.is_empty()
    ));
}

#[test]
fn the_session_survives_a_round_trip() {
    let a = run(vec![
        (0, main(fresh(7))),
        (1, sub("a", launched("t"))),
        (2, sub("a", stopped())),
    ]);
    let json = serde_json::to_string(&a).expect("json");
    assert_eq!(serde_json::from_str::<Activity>(&json).expect("json"), a);
}

#[test]
fn an_older_reader_sees_a_booting_session_as_booting() {
    #[derive(Deserialize)]
    struct Before {
        #[serde(default)]
        booting: bool,
        #[serde(default)]
        launcher: Option<u32>,
        #[serde(default)]
        launched: Option<SystemTime>,
    }
    let read = |a: &Activity| {
        let before: Before =
            serde_json::from_str(&serde_json::to_string(a).expect("json")).expect("json");
        (before.booting, before.launcher, before.launched)
    };
    let launched = run(vec![(20, main(fresh(7)))]);
    assert_eq!(read(&launched), (true, Some(7), Some(at(20))));
    let started = Activity::next(Some(launched), main(MainEvent::Started), at(21));
    assert_eq!(read(&started), (true, Some(7), None));
    let live = Activity::next(Some(started), main(user("go")), at(22));
    assert_eq!(read(&live), (false, Some(7), None));
}

#[test]
fn a_report_other_than_starting_ends_the_boot_but_not_the_launch() {
    let a = run(vec![(20, main(untraced())), (21, main(user("go")))]);
    assert_eq!(
        a.session,
        Session::LaunchReported {
            join: Join::Untraced,
            at: at(20)
        }
    );
    assert!(!a.session.is_booting());
}

#[test]
fn the_latest_transcript_reported_is_kept_through_reports_without_one_and_a_save() {
    let first = TranscriptRef::new("/p/one.jsonl");
    let second = TranscriptRef::new("/p/two.jsonl");
    let a = run(vec![
        (1, main(user("go")).at_transcript(Some(first.clone()))),
        (2, main(MainEvent::Common(start("t", "Bash")))),
    ]);
    assert_eq!(a.transcript(), Some(&first));
    let b = Activity::next(
        Some(a),
        main(user("again")).at_transcript(Some(second.clone())),
        at(3),
    );
    assert_eq!(b.transcript(), Some(&second), "a new session names its own");
    let saved = serde_json::to_string(&b).expect("serialises");
    let loaded: Activity = serde_json::from_str(&saved).expect("reads");
    assert_eq!(loaded.transcript(), Some(&second));
    let old = saved.replace(r#""transcript":"/p/two.jsonl","#, "");
    assert_eq!(
        serde_json::from_str::<Activity>(&old)
            .expect("a file from before it")
            .current,
        None
    );
}

#[test]
fn commands_alone_leave_a_finished_activity_done() {
    let a = run(vec![
        (1, main(user("go"))),
        (2, main(finished_with(&[], &["c1"]))),
    ]);
    assert!(matches!(a.state, State::Done { .. }));
    assert_eq!(tracked(&a), ["c1"]);
}

#[test]
fn a_listing_replaces_the_commands_and_drops_those_it_omits() {
    let a = run(vec![
        (
            1,
            main(listing(vec![command("c1", "a"), command("c2", "b")])),
        ),
        (
            2,
            main(listing(vec![command("c2", "b"), command("c3", "c")])),
        ),
    ]);
    assert_eq!(tracked(&a), ["c2", "c3"]);
}

#[test]
fn the_commands_know_their_count_their_listing_time_and_each_one_by_id() {
    let a = run(vec![
        (
            10,
            main(listing(vec![command("c1", "a"), command("c2", "b")])),
        ),
        (
            70,
            main(listing(vec![command("c1", "a"), command("c2", "b")])),
        ),
    ]);
    let commands = a.commands().expect("two are running");
    assert_eq!(commands.count().get(), 2);
    assert_eq!(commands.listed_at(), at(70));
    let c2 = commands.get(&"c2".parse().expect("shows")).expect("listed");
    assert_eq!(c2.command.as_str(), "b");
    assert_eq!(c2.running_at_least, Duration::from_secs(60));
    assert!(commands.get(&"gone".parse().expect("shows")).is_none());
}

#[test]
fn a_command_line_needs_something_visible_in_it() {
    for blank in [
        "",
        "  \t\n",
        "\u{1b}\u{7}",
        "\u{200b}\u{feff}",
        " \u{2060} ",
    ] {
        assert!(blank.parse::<CommandLine>().is_err(), "{blank:?}");
    }
    assert!("\u{200b}ls".parse::<CommandLine>().is_ok());
}

#[test]
fn a_command_line_of_only_invisible_characters_of_any_class_is_refused() {
    for (class, text) in [
        ("soft hyphen", "\u{AD}"),
        ("variation selector", "\u{FE0F}"),
        ("bidi embedding", "\u{202A}\u{202E}"),
        ("bidi isolate", "\u{2066}\u{2069}"),
        ("arabic letter mark", "\u{61C}"),
        ("combining grapheme joiner", "\u{34F}"),
        ("hangul filler", "\u{3164}\u{115F}\u{1160}"),
        ("braille blank", "\u{2800}"),
        ("invisible operators", "\u{2061}\u{2064}"),
        ("tag characters", "\u{E0041}\u{E007F}"),
        ("a lone combining mark", "\u{301}"),
        ("no break space", "\u{A0}"),
    ] {
        assert!(text.parse::<CommandLine>().is_err(), "{class}");
    }
}

#[test]
fn a_command_lines_visible_lines_skip_the_ones_that_show_nothing() {
    let command: CommandLine = "\u{200b}\n  \n\u{fe0f}\nls\n\u{AD}\ncd"
        .parse()
        .expect("shows");
    assert_eq!(command.visible_lines().collect::<Vec<_>>(), ["ls", "cd"]);
}

#[test]
fn the_longest_running_command_is_always_there_to_name() {
    let a = run(vec![
        (10, main(listing(vec![command("c2", "b")]))),
        (
            20,
            main(listing(vec![command("c1", "a"), command("c2", "b")])),
        ),
    ]);
    let commands = a.commands().expect("two are running");
    assert_eq!(commands.longest().id.as_str(), "c2");
    assert_eq!(
        commands.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        ["c2", "c1"]
    );
    let json = serde_json::to_string(&a).expect("serialises");
    let back: Activity = serde_json::from_str(&json).expect("reads");
    assert_eq!(back.commands(), commands.into());
}

#[test]
fn an_explicit_empty_listing_clears_the_commands() {
    let a = run(vec![
        (1, main(listing(vec![command("c1", "a")]))),
        (2, main(listing(Vec::new()))),
    ]);
    assert_eq!(a.commands(), None);
}

#[test]
fn a_listing_that_could_not_be_read_keeps_the_commands_and_their_seen() {
    let a = run(vec![
        (10, main(listing(vec![command("c1", "a")]))),
        (50, main(unknown_listing())),
    ]);
    assert_eq!(running_at_least(&a), [("c1", Duration::ZERO)]);
    let b = Activity::next(Some(a), main(listing(vec![command("c1", "a")])), at(70));
    assert_eq!(running_at_least(&b), [("c1", Duration::from_secs(60))]);
}

#[test]
fn when_an_id_is_listed_twice_the_first_command_wins() {
    let a = run(vec![(
        1,
        main(listing(vec![
            command("c1", "first"),
            command("c1", "second"),
        ])),
    )]);
    let commands: Vec<_> = a
        .commands()
        .expect("tracked")
        .iter()
        .map(|c| c.command.as_str())
        .collect();
    assert_eq!(commands, ["first"]);
}

#[test]
fn seen_is_kept_for_a_command_listed_again_and_set_for_a_new_one() {
    let a = run(vec![
        (10, main(listing(vec![command("c1", "a")]))),
        (
            70,
            main(listing(vec![command("c1", "a"), command("c2", "b")])),
        ),
    ]);
    assert_eq!(
        running_at_least(&a),
        [("c1", Duration::from_secs(60)), ("c2", Duration::ZERO)]
    );
}

#[test]
fn commands_are_iterated_oldest_first_whatever_their_ids() {
    let a = run(vec![
        (10, main(listing(vec![command("z", "a")]))),
        (
            20,
            main(listing(vec![command("z", "a"), command("a", "b")])),
        ),
    ]);
    assert_eq!(tracked(&a), ["z", "a"]);
}

#[test]
fn events_other_than_a_listing_do_not_move_the_time_of_the_listing() {
    let a = run(vec![
        (10, main(listing(vec![command("c1", "a")]))),
        (40, main(listing(vec![command("c1", "a")]))),
        (500, main(MainEvent::Common(start("t", "Bash")))),
    ]);
    assert_eq!(running_at_least(&a), [("c1", Duration::from_secs(30))]);
}

#[test]
fn a_listing_earlier_than_the_one_before_it_leaves_no_negative_duration() {
    let a = run(vec![
        (100, main(listing(vec![command("c1", "a")]))),
        (50, main(listing(vec![command("c1", "a")]))),
    ]);
    assert_eq!(running_at_least(&a), [("c1", Duration::ZERO)]);
}

#[test]
fn commands_survive_prompts_failures_compaction_and_other_reports() {
    let listed = (1, main(listing(vec![command("c1", "a")])));
    for event in [
        main(user("again")),
        main(MainEvent::Prompted(Input::Notification)),
        main(MainEvent::Failed("overloaded".into())),
        main(MainEvent::Compacted),
        main(MainEvent::Common(start("t", "Bash"))),
        main(MainEvent::Common(asked("ok?"))),
        sub("a1", started()),
    ] {
        let a = run(vec![listed.clone(), (2, event)]);
        assert_eq!(tracked(&a), ["c1"]);
    }
}

#[test]
fn commands_survive_an_interrupt() {
    let a = run(vec![
        (1, main(user("go"))),
        (2, main(listing(vec![command("c1", "a")]))),
        (3, main(user("again"))),
    ]);
    let to = interrupts(&a, 4);
    let interrupted = a.moved(&to, at(4));
    assert_eq!(interrupted.state, State::Interrupted);
    assert_eq!(tracked(&interrupted), ["c1"]);
    let on = resumes(&interrupted);
    let resumed = interrupted.moved(&on, at(5));
    assert!(matches!(resumed.state, State::Working { .. }));
    assert_eq!(tracked(&resumed), ["c1"]);
}

#[test]
fn a_launch_a_start_and_an_end_clear_the_commands() {
    let listed = (1, main(listing(vec![command("c1", "a")])));
    for event in [untraced(), MainEvent::Started, MainEvent::Ended] {
        let a = run(vec![listed.clone(), (2, main(event))]);
        assert_eq!(a.commands(), None);
    }
}

#[test]
fn commands_round_trip_through_the_activity_file() {
    let a = run(vec![
        (10, main(listing(vec![command("c1", "a")]))),
        (
            20,
            main(listing(vec![command("c1", "a"), command("c2", "b")])),
        ),
    ]);
    let json = serde_json::to_string(&a).expect("json");
    assert_eq!(serde_json::from_str::<Activity>(&json).expect("json"), a);
}

#[test]
fn a_file_from_before_commands_loads_with_none() {
    let a = run(vec![(10, main(listing(vec![command("c1", "a")])))]);
    let mut json: serde_json::Value = serde_json::to_value(&a).expect("json");
    json.as_object_mut().expect("object").remove("commands");
    let loaded: Activity = serde_json::from_value(json).expect("a file from before it");
    assert_eq!(loaded.commands(), None);
}

fn json_with_commands(commands: serde_json::Value) -> serde_json::Value {
    let a = run(vec![(10, in_one(main(user("go"))))]);
    let mut json = serde_json::to_value(&a).expect("json");
    json.as_object_mut()
        .expect("object")
        .insert("commands".into(), commands);
    json
}

#[test]
fn an_empty_commands_map_loads_as_no_commands() {
    let json = json_with_commands(serde_json::json!({
        "listed": {"secs_since_epoch": 5, "nanos_since_epoch": 0},
        "by_id": {}
    }));
    let loaded: Activity = serde_json::from_value(json).expect("loads");
    assert_eq!(loaded.commands(), None);
}

#[test]
fn a_malformed_commands_block_drops_only_the_commands() {
    let time = serde_json::json!({"secs_since_epoch": 5, "nanos_since_epoch": 0});
    for block in [
        serde_json::json!({"by_id": {"c1": {"command": "a", "description": null, "seen": time}}}),
        serde_json::json!({"listed": time, "by_id": {"c1": {"command": "a", "description": null, "seen": "soon"}}}),
        serde_json::json!({"listed": time, "by_id": {"c1": {"command": "  ", "description": null, "seen": time}}}),
        serde_json::json!("nonsense"),
    ] {
        let loaded: Activity =
            serde_json::from_value(json_with_commands(block)).expect("still loads");
        assert_eq!(loaded.commands(), None);
        assert_eq!(loaded.prompt(), Some("go"));
    }
}

#[test]
fn a_stored_task_id_with_nothing_visible_drops_only_the_commands() {
    let time = serde_json::json!({"secs_since_epoch": 5, "nanos_since_epoch": 0});
    for id in ["", " ", "\u{200b}", "\u{7}", "\u{fe0f}"] {
        let block = serde_json::json!({
            "listed": time,
            "by_id": {id: {"command": "a", "description": null, "seen": time}}
        });
        let loaded: Activity =
            serde_json::from_value(json_with_commands(block)).expect("still loads");
        assert_eq!(loaded.commands(), None, "{id:?}");
        assert_eq!(loaded.prompt(), Some("go"));
    }
    assert!("\u{200b}".parse::<TaskId>().is_err());
    assert!("s1".parse::<TaskId>().is_ok());
}

#[test]
fn a_stored_command_seen_after_its_listing_is_clamped_to_it() {
    let listed = serde_json::json!({"secs_since_epoch": 5, "nanos_since_epoch": 0});
    let later = serde_json::json!({"secs_since_epoch": 9, "nanos_since_epoch": 0});
    let json = json_with_commands(serde_json::json!({
        "listed": listed,
        "by_id": {"c1": {"command": "a", "description": null, "seen": later}}
    }));
    let loaded: Activity = serde_json::from_value(json).expect("loads");
    assert_eq!(running_at_least(&loaded), [("c1", Duration::ZERO)]);
}

#[test]
fn ready_clears_booting_immediately_without_waiting_out_boot_quiet() {
    let launched = run(vec![(20, main(fresh(7)))]);
    assert!(launched.session.is_booting());
    assert!(launched.boot(at(21)).is_some());
    let ready = Activity::next(Some(launched), main(MainEvent::Ready), at(21));
    assert!(!ready.session.is_booting());
    assert_eq!(ready.boot(at(21)), None);
    assert_eq!(ready.state, State::Idle);
}
