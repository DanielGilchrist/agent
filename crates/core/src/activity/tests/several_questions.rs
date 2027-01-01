use super::*;

fn running(calls: &[(&str, &str)]) -> Vec<(u64, Reported)> {
    std::iter::once((0, main(user("go"))))
        .chain(calls.iter().map(|(id, tool)| (1, main(start(id, tool)))))
        .collect()
}

fn then(activity: Activity, secs: u64, reported: Reported) -> Activity {
    Activity::next(Some(activity), reported, at(secs))
}

/// `calls` started at 1, then asked about in the order of `asks` from
/// 10 on, a second apart.
fn asking(calls: &[(&str, &str)], asks: &[Common]) -> Activity {
    (10..)
        .zip(asks)
        .fold(run(running(calls)), |activity, (secs, ask)| {
            then(activity, secs, main(ask.clone()))
        })
}

fn wants(tool: &str) -> Common {
    asks_to_run(tool, None)
}

fn about(id: &str, question: &str) -> Common {
    Common::Asked {
        question: question.into(),
        about: About::Tool(ToolId::new(id)),
    }
}

/// The calls with a question open and when each was asked.
fn open(activity: &Activity) -> Vec<(&str, u64)> {
    activity
        .asks
        .iter()
        .map(|ask| {
            let id = match &ask.answered_by {
                Answer::ToolEnding(id) | Answer::PerhapsEnding(id) => id.as_str(),
                Answer::AnyTool => "any",
            };
            let asked = ask.since.duration_since(SystemTime::UNIX_EPOCH);
            (id, asked.expect("after").as_secs())
        })
        .collect()
}

fn counted(activity: &Activity) -> Option<(&str, Option<&str>, usize)> {
    let Questions { oldest, more } = activity.waiting()?;
    Some((oldest.text, oldest.call.map(ToolId::as_str), more))
}

fn holds(activity: &Activity) -> bool {
    activity.hold(at(50)) == Some(Hold::Asking)
}

const BOTH: [(&str, &str); 2] = [("a", "Bash"), ("b", "Edit")];
const ALIKE: [(&str, &str); 2] = [("a", "Bash"), ("b", "Bash")];

#[test]
fn a_call_ending_leaves_the_question_asked_before_it_about_another_open() {
    let asking = asking(&BOTH, &[wants("Edit"), wants("Bash")]);
    assert_eq!(counted(&asking), Some(("Edit", Some("b"), 1)));
    let one = then(asking, 20, main(end("a")));
    assert_eq!((open(&one), holds(&one)), (vec![("b", 10)], true));
    let none = then(one, 21, main(end("b")));
    assert_eq!((open(&none), holds(&none)), (vec![], false));
}

#[test]
fn a_question_matching_no_running_call_stays_until_every_call_running_then_ends() {
    for ask in [wants("mcp__db__query"), asked("Pick one")] {
        let asking = asking(&BOTH, &[ask]);
        assert_eq!(open(&asking), [("a", 10), ("b", 10)]);
        let other = then(asking, 20, main(start("c", "Read")));
        let other = then(other, 21, main(end("c")));
        assert_eq!(open(&other), [("a", 10), ("b", 10)]);
        let one = then(other, 22, main(end("a")));
        assert!(holds(&one));
        assert!(!holds(&then(one, 23, main(end("b")))));
    }
}

#[test]
fn a_request_like_several_calls_is_one_question_until_all_of_them_end() {
    let asking = asking(&ALIKE, &[wants("Bash")]);
    assert_eq!(counted(&asking), Some(("Bash", None, 0)));
    let one = then(asking, 20, main(end("b")));
    assert_eq!(counted(&one), Some(("Bash", Some("a"), 0)));
    assert!(holds(&one));
    assert!(!holds(&then(one, 21, main(end("a")))));
}

#[test]
fn a_question_unlike_any_running_call_waits_beside_the_calls_own_and_outlasts_its_start() {
    for unrelated in [wants("mcp__db__query"), asked("Pick one")] {
        let guess = asking(&BOTH[..1], std::slice::from_ref(&unrelated));
        assert_eq!(open(&seen(guess, &[("a", 12)])), [("a", 10)]);

        let both = asking(&BOTH, &[wants("Bash"), unrelated]);
        assert_eq!(open(&both), [("a", 10), ("a", 11), ("b", 11)]);
        assert_eq!(counted(&both), Some(("Bash", Some("a"), 1)));

        let one = then(both.clone(), 20, main(end("b")));
        assert_eq!(open(&one), [("a", 10), ("a", 11)]);
        assert_eq!(counted(&one), Some(("Bash", Some("a"), 1)));
        assert_eq!(open(&then(one, 21, main(end("a")))), []);

        let started = seen(both, &[("a", 12)]);
        assert_eq!(open(&started), [("a", 11), ("b", 11)]);
        assert_eq!(looked_for(&started), [""; 0]);
    }
}

#[test]
fn a_calls_own_question_does_not_replace_one_only_assumed_to_be_about_it() {
    let asking = asking(&BOTH[..1], &[asked("Pick one"), wants("Bash")]);
    assert_eq!(questions(&asking), ["Pick one", "Bash"]);
    assert_eq!(counted(&asking), Some(("Pick one", None, 1)));
}

#[test]
fn a_call_asking_again_is_not_answered_by_its_start_before_that_once_its_double_ends() {
    let first = asking(&ALIKE[..1], &[wants("Bash")]);
    let doubled = then(first, 11, main(start("b", "Bash")));
    let again = then(doubled, 13, main(wants("Bash")));
    let one = then(again, 14, main(end("b")));
    let read = seen(one, &[("a", 12)]);
    assert_eq!((open(&read), holds(&read)), (vec![("a", 13)], true));
}

#[test]
fn a_start_leaves_a_request_like_two_calls_open_about_the_other() {
    let asking = asking(&ALIKE, &[wants("Bash")]);
    assert_eq!(looked_for(&asking), ["a", "b"]);
    let one = seen(asking, &[("a", 11)]);
    assert_eq!((open(&one), holds(&one)), (vec![("b", 10)], true));
    assert!(!holds(&seen(one, &[("b", 12)])));
}

#[test]
fn a_call_turned_down_leaves_the_question_about_another_open() {
    let asking = asking(&BOTH, &[wants("Bash"), wants("Edit")]);
    let one = shown(asking, &[("a", over_at(20))]);
    assert_eq!((open(&one), holds(&one)), (vec![("b", 11)], true));
    assert_eq!(one.current_tool().map(|t| t.id.as_str()), Some("b"));
    assert!(!holds(&shown(one, &[("b", over_at(21))])));
}

#[test]
fn a_result_ends_a_guess_tied_to_its_call_unless_that_was_asked_since() {
    let asking = asking(&BOTH[..1], &[wants("Bash"), asked("Pick one")]);
    assert_eq!(open(&asking), [("a", 10), ("a", 11)]);
    assert_eq!(open(&shown(asking.clone(), &[("a", over_at(12))])), []);
    let since = shown(asking, &[("a", over_at(11))]);
    assert_eq!((open(&since), holds(&since)), (vec![("a", 11)], true));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Begin(usize),
    /// The call's permission menu opens, reported without its id.
    Permission(usize),
    /// A menu that isn't about the call opens and stays while it runs.
    Dialog(usize),
    /// The user lets the call run, which only the transcript shows.
    Start(usize),
    /// The user turns the call down and the agent carries on, which
    /// only the transcript shows.
    Refuse(usize),
    /// The call's end is reported, late when it was already over.
    End(usize),
    /// The call is denied, reported without its id.
    Deny(usize),
}

/// What is on the screen and in the transcript, whatever was reported.
#[derive(Debug, Clone, Default)]
struct Screen {
    running: [bool; 2],
    permission: [bool; 2],
    dialog: [bool; 2],
    transcript: BTreeMap<usize, CallSeen>,
}

impl Screen {
    fn after(mut self, step: Step, secs: u64) -> Option<Self> {
        let (Step::Begin(call)
        | Step::Permission(call)
        | Step::Dialog(call)
        | Step::Start(call)
        | Step::Refuse(call)
        | Step::End(call)
        | Step::Deny(call)) = step;
        let is_over = matches!(self.transcript.get(&call), Some(CallSeen::Over(_)));
        let can_happen = match step {
            Step::Begin(_) => !self.running[call],
            Step::End(_) => self.running[call] || is_over,
            _ => self.running[call],
        };
        if !can_happen {
            return None;
        }
        match step {
            Step::Begin(_) => self.running[call] = true,
            Step::Permission(_) => self.permission[call] = true,
            Step::Dialog(_) => self.dialog[call] = true,
            Step::Start(_) => {
                self.permission[call] = false;
                self.transcript.insert(call, started_at(secs));
            }
            Step::Refuse(_) | Step::End(_) | Step::Deny(_) => {
                if matches!(step, Step::Refuse(_)) {
                    self.transcript.insert(call, over_at(secs));
                }
                self.permission[call] = false;
                self.dialog[call] = false;
                self.running[call] = false;
            }
        }
        Some(self)
    }

    fn shows_a_menu(&self) -> bool {
        self.permission.contains(&true) || self.dialog.contains(&true)
    }
}

fn walk(calls: &[(&str, &str); 2], activity: &Activity, screen: &Screen, taken: &mut Vec<Step>) {
    let transcript: Vec<_> = screen
        .transcript
        .iter()
        .map(|(call, seen)| (calls[*call].0, *seen))
        .collect();
    let read = if transcript.is_empty() {
        activity.clone()
    } else {
        shown(activity.clone(), &transcript)
    };
    assert!(
        holds(&read) || !screen.shows_a_menu(),
        "{calls:?} {taken:?}"
    );
    if taken.len() == 6 {
        return;
    }
    let secs = 10 + taken.len() as u64;
    let steps = [
        Step::Begin,
        Step::Permission,
        Step::Dialog,
        Step::Start,
        Step::Refuse,
        Step::End,
        Step::Deny,
    ];
    for step in steps.iter().flat_map(|of| [of(0), of(1)]) {
        let Some(screen) = screen.clone().after(step, secs) else {
            continue;
        };
        let report = match step {
            Step::Begin(call) => Some(start(calls[call].0, calls[call].1)),
            Step::Permission(call) => Some(wants(calls[call].1)),
            Step::Dialog(_) => Some(asked("Pick one")),
            Step::Start(_) | Step::Refuse(_) => None,
            Step::End(call) => Some(end(calls[call].0)),
            Step::Deny(_) => Some(Common::Declined),
        };
        taken.push(step);
        for before in [activity, &read] {
            let next = match &report {
                Some(report) => then(before.clone(), secs, main(report.clone())),
                None => before.clone(),
            };
            walk(calls, &next, &screen, taken);
            if activity == &read {
                break;
            }
        }
        taken.pop();
    }
}

#[test]
fn an_agent_is_held_while_a_menu_is_open_whatever_order_two_calls_go_in() {
    for calls in [BOTH, ALIKE] {
        let nothing_runs = run(running(&[]));
        walk(&calls, &nothing_runs, &Screen::default(), &mut Vec::new());
    }
}

#[test]
fn a_request_like_calls_that_all_have_one_open_renews_each() {
    let asking = asking(&ALIKE, &[wants("Bash"), wants("Bash")]);
    assert_eq!(open(&asking), [("a", 11), ("b", 11)]);
}

#[test]
fn a_request_differing_in_target_alone_is_not_like_the_call() {
    let on = |id: &str, target: &str| Common::ToolStarted {
        id: ToolId::new(id),
        tool: "Bash".into(),
        target: Some(target.into()),
    };
    let asking = run(vec![
        (0, main(on("a", "make"))),
        (1, main(on("b", "ls"))),
        (2, main(asks_to_run("Bash", Some("ls")))),
    ]);
    assert_eq!(open(&asking), [("b", 2)]);
}

#[test]
fn a_call_asking_again_replaces_its_own_question_and_time_alone() {
    let asks = [about("a", "old"), about("b", "other"), about("a", "new")];
    let asking = asking(&BOTH, &asks);
    assert_eq!(open(&asking), [("b", 11), ("a", 12)]);
    assert_eq!(questions(&asking), ["other", "new"]);
}

#[test]
fn asking_again_with_nothing_running_is_one_question_the_next_tool_answers() {
    let asking = asking(&[], &[asked("old"), asked("new")]);
    assert_eq!(counted(&asking), Some(("new", None, 0)));
    assert!(!holds(&then(asking, 20, main(start("a", "Bash")))));
}

#[test]
fn one_question_tied_to_every_call_reads_as_one_beside_another() {
    let asking = asking(&BOTH, &[asked("Pick one"), about("q", "Which DB?")]);
    assert_eq!(asking.asks.len(), 3);
    assert_eq!(counted(&asking), Some(("Pick one", None, 1)));
}

#[test]
fn a_question_only_assumed_to_be_about_the_one_running_call_does_not_name_it() {
    let asking = asking(&BOTH[..1], &[asked("Pick one")]);
    assert_eq!(counted(&asking), Some(("Pick one", None, 0)));
}

#[test]
fn a_denial_naming_no_call_changes_nothing_unless_it_can_mean_only_one() {
    let one = &BOTH[..1];
    for (calls, asks) in [
        (&BOTH[..], &[wants("Bash"), wants("Edit")][..]),
        (&BOTH, &[wants("Bash")]),
        (&BOTH, &[asked("Pick one")]),
        (one, &[asked("Pick one")]),
        (one, &[wants("Bash"), asked("Pick one")]),
        (one, &[about("q", "Which DB?")]),
        (&[], &[asked("Pick one")]),
    ] {
        let asking = asking(calls, asks);
        let denied = then(asking.clone(), 20, main(Common::Declined));
        assert_eq!(denied.asks, asking.asks, "{calls:?} {asks:?}");
        assert_eq!(denied.state, asking.state, "{calls:?} {asks:?}");
    }
    let denied = then(asking(one, &[wants("Bash")]), 20, main(Common::Declined));
    assert!(!holds(&denied));
    assert_eq!(denied.current_tool(), None);
}

#[test]
fn a_denial_counts_only_the_calls_and_questions_of_whoever_was_denied() {
    let mut activity = asking(&BOTH[..1], &[wants("Bash")]);
    for (secs, event) in [
        (11, sub("s", started())),
        (12, sub("s", start("x", "Read"))),
        (13, sub("s", wants("Read"))),
    ] {
        activity = then(activity, secs, event);
    }
    assert_eq!(questions(&activity), ["Bash", "Read"]);
    let denied = then(activity, 14, sub("s", Common::Declined));
    assert_eq!(questions(&denied), ["Bash"]);
    assert_eq!(denied.current_tool().map(|t| t.id.as_str()), Some("a"));
}

#[test]
fn a_call_handed_off_to_the_background_is_over_for_the_question_tied_to_it() {
    let asking = asking(&[("t", "Agent"), ("b", "Edit")], &[asked("Pick one")]);
    let launched = then(asking, 20, sub("s", launched("t")));
    assert_eq!(open(&launched), [("b", 10)]);
}

#[test]
fn whatever_ends_the_turn_closes_every_question_of_the_agents_own() {
    let asking = asking(&BOTH, &[wants("Bash"), wants("Edit"), asked("Pick one")]);
    for event in [
        user("never mind"),
        MainEvent::Prompted(Input::Notification),
        finished(&[]),
        MainEvent::Failed("overloaded".into()),
        MainEvent::Ended,
        MainEvent::Started,
        untraced(),
    ] {
        let over = then(asking.clone(), 20, main(event.clone()));
        assert_eq!(open(&over), [], "{event:?}");
    }
    assert_eq!(open(&interrupted(asking)), []);
}

#[test]
fn a_subagent_and_the_agent_asking_at_once_each_wait_for_their_own_calls() {
    let mut reports = running(&[("t", "Agent")]);
    reports.extend([
        (2, sub("s", launched("t"))),
        (3, main(start("a", "Bash"))),
        (4, sub("s", start("x", "Bash"))),
        (5, sub("s", start("y", "Edit"))),
        (6, sub("s", asked("theirs"))),
        (7, main(wants("Bash"))),
    ]);
    let asking = run(reports);
    assert_eq!(open(&asking), [("x", 6), ("y", 6), ("a", 7)]);
    assert_eq!(counted(&asking), Some(("theirs", None, 1)));
    let ours = then(asking.clone(), 8, sub("s", stopped()));
    assert_eq!(open(&ours), [("a", 7)]);
    let theirs = then(asking, 8, main(end("a")));
    assert_eq!(open(&theirs), [("x", 6), ("y", 6)]);
}

#[test]
fn every_open_call_is_looked_for_at_once_and_each_start_answers_its_own() {
    let asking = asking(&BOTH, &[wants("Bash"), wants("Edit")]);
    assert_eq!(looked_for(&asking), ["a", "b"]);
    for (starts, left) in [
        (&[("a", 11), ("b", 12)][..], &[][..]),
        (&[("a", 11)], &[("b", 11)]),
        (&[("b", 12)], &[("a", 10)]),
        (&[("a", 11), ("b", 11)], &[("b", 11)]),
        (&[("a", 10), ("b", 11)], &[("a", 10), ("b", 11)]),
        (&[("c", 40)], &[("a", 10), ("b", 11)]),
    ] {
        let after = seen(asking.clone(), starts);
        assert_eq!(open(&after), left, "{starts:?}");
        let still: Vec<_> = left.iter().map(|(id, _)| *id).collect();
        assert_eq!(looked_for(&after), still, "{starts:?}");
        assert_eq!(holds(&after), !left.is_empty());
    }
}

/// An activity file as written before questions said how they were
/// placed, when each asker had at most one.
const OLD_FILE: &str = r#"{"state":{"kind":"working","tools":[{"id":"a","name":"Bash","target":null,"since":{"secs_since_epoch":1,"nanos_since_epoch":0}}]},"since":{"secs_since_epoch":0,"nanos_since_epoch":0},"prompt":"go","prompts":1,"prompt_event":1,"heard":{"secs_since_epoch":11,"nanos_since_epoch":0},"events":4,"asks":[{"asker":"main","question":"Bash","answered_by":{"tool_ending":"a"},"since":{"secs_since_epoch":10,"nanos_since_epoch":0}},{"asker":{"subagent":"s"},"question":"Read","answered_by":"any_tool","since":{"secs_since_epoch":11,"nanos_since_epoch":0}}]}"#;

#[test]
fn a_file_from_before_questions_were_kept_side_by_side_reads_as_it_was() {
    let read: Activity = serde_json::from_str(OLD_FILE).expect("reads");
    assert_eq!(open(&read), [("a", 10), ("any", 11)]);
    assert_eq!(counted(&read), Some(("Bash", Some("a"), 1)));
    assert_eq!(open(&then(read, 20, main(end("a")))), [("any", 11)]);
}

#[test]
fn a_start_leaves_a_later_question_an_older_binary_filed_as_known_open() {
    let later = r#"{"asker":"main","question":"Pick one","answered_by":{"tool_ending":"a"},"since":{"secs_since_epoch":20,"nanos_since_epoch":0}}]}"#;
    let file = OLD_FILE.replacen("]}", &format!(",{later}"), 2);
    let file = file.replacen(&format!(",{later}"), "]}", 1);
    let read: Activity = serde_json::from_str(&file).expect("reads");
    assert_eq!(open(&read), [("a", 10), ("any", 11), ("a", 20)]);
    assert_eq!(open(&seen(read, &[("a", 15)])), [("any", 11), ("a", 20)]);
}

#[test]
fn the_questions_written_are_ones_an_older_binary_reads() {
    #[derive(Debug, PartialEq, Deserialize)]
    struct OldAsk {
        asker: Origin,
        question: String,
        answered_by: OldAnswer,
        since: SystemTime,
    }
    #[derive(Debug, PartialEq, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum OldAnswer {
        ToolEnding(ToolId),
        AnyTool,
    }
    #[derive(Deserialize)]
    struct OldFile {
        asks: Vec<OldAsk>,
    }
    let mut asking = asking(&BOTH, &[asked("Pick one")]);
    asking = then(asking, 11, sub("s", asked("Read")));
    let written = serde_json::to_string(&asking).expect("writes");
    let read: OldFile = serde_json::from_str(&written).expect("reads");
    let own = |id: &str| OldAsk {
        asker: Origin::Main,
        question: "Pick one".into(),
        answered_by: OldAnswer::ToolEnding(ToolId::new(id)),
        since: at(10),
    };
    let theirs = OldAsk {
        asker: Origin::Subagent(AgentId::new("s")),
        question: "Read".into(),
        answered_by: OldAnswer::AnyTool,
        since: at(11),
    };
    assert_eq!(read.asks, [own("a"), own("b"), theirs]);
    assert_eq!(
        serde_json::from_str::<Activity>(&written).expect("reads"),
        asking
    );
}
