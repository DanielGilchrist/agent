//! Moving an agent with no repo to a new one.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use super::*;
use crate::contents::Work;
use crate::contents::own_repo::OwnRepo;
use crate::model::{Entry, EntryState, Revival};
use crate::names::Title;
use crate::ops::moving::{landed, move_within};
use crate::ops::switching::switch_within;
use crate::ops::{DestinationError, GoesOn, movable, typed_destination, usual_parent};
use crate::ports::SurvivorState;
use crate::record::{Launches, Seen};
use crate::testing::{FAKE_NOTICE, Lurking, Mishap, Step};

const TASK: &str = "pull stats\nand rank them";
const THEIRS: &str = "/t/idea";

/// The agent `idea` in its own folder, which holds `notes.md` and `.env`, and
/// where in `repos` it is to be moved to. It is in a conversation, has seen
/// its task, and has an activity, a scratch directory and a pin.
struct Idea {
    w: World,
    folder: OwnFolder,
    to: PathBuf,
}

impl Idea {
    fn new() -> Self {
        Self::going_to("stats")
    }

    fn going_to(name: &str) -> Self {
        let w = World::new();
        let folder = w.own_folder("idea");
        for file in ["notes.md", ".env"] {
            std::fs::write(folder.path().join(file), "mine").expect("writes");
        }
        let repos = w.layout.root().with_file_name("repos");
        std::fs::create_dir(&repos).expect("creates");
        let to = repos.join(name);
        w.vcs.not_repos.lock().expect("lock").push(repos);
        let root = RepoRoot::new(to.clone()).expect("absolute");
        let mut others = w.vcs.other_repos.lock().expect("lock");
        others.insert(to.clone(), root);
        drop(others);
        let idea = Self { w, folder, to };
        let mut record = idea.untold().launched_into(TranscriptRef::new(THEIRS));
        record.acknowledge(Seen::at(SystemTime::now()));
        idea.record(record);
        idea.w.store.activities.lock().expect("lock").insert(
            session("idea"),
            Activity::next(
                None,
                Reported::main(MainEvent::Started).at_transcript(Some(TranscriptRef::new(THEIRS))),
                SystemTime::UNIX_EPOCH,
            ),
        );
        idea.w.store.scratch(&session("idea")).expect("makes one");
        pin_in(&idea.w, "idea");
        idea
    }

    fn live() -> Self {
        let idea = Self::new();
        idea.session(|cwd| SessionStatus::Live { cwd });
        idea
    }

    /// The title shown beside its new main checkout.
    fn title_beside(&self) -> Option<Title> {
        let (snapshot, _) = snapshot(self.w.svc()).expect("discovers");
        let (_, entry) = snapshot.entry(&self.new_name()).expect("listed");
        entry.title_beside().cloned()
    }

    fn untold(&self) -> AgentRecord {
        AgentRecord::with_no_repo(self.w.harness().id().clone(), prompt(TASK))
    }

    fn record(&self, record: AgentRecord) {
        let mut records = self.w.store.records.lock().expect("lock");
        records.insert(session("idea"), record);
    }

    fn session(&self, status: fn(Option<PathBuf>) -> SessionStatus) {
        self.w.host.sessions.lock().expect("lock").clear();
        let cwd = Some(self.folder.path().to_path_buf());
        self.w.add_session("idea", status(cwd));
    }

    fn try_plan(&self) -> Result<MovePlan> {
        plan_move(self.w.svc(), &self.folder, &self.to)?.elsewhere()
    }

    fn plan(&self) -> MovePlan {
        self.try_plan().expect("plans")
    }

    fn go(&self, plan: MovePlan) -> Result<Moved> {
        move_within(self.w.svc(), plan, NOW)
    }

    fn root(&self) -> RepoRoot {
        RepoRoot::new(self.to.clone()).expect("absolute")
    }

    /// The agent's name once it was moved.
    fn new_name(&self) -> SessionName {
        session(&self.root().name())
    }

    fn startable(&self) -> Startable {
        let home = Home::Folder(self.folder.clone());
        home.startable(self.w.host.name_limit()).expect("hosted")
    }

    fn stored(&self) -> AgentRecord {
        let record = self.w.store.record(&session("idea")).expect("reads");
        record.expect("kept")
    }

    fn is_here(&self) -> bool {
        self.folder.path().exists()
    }

    /// The user's files are in one place, and an agent is listed for it.
    fn assert_files_are_an_agents(&self, context: &str) {
        let at = if self.is_here() {
            assert!(!self.to.exists(), "{context}");
            self.folder.path()
        } else {
            &self.to
        };
        for file in ["notes.md", ".env"] {
            let kept = std::fs::read_to_string(at.join(file)).expect("kept");
            assert_eq!(kept, "mine", "{context}");
        }
        let (snapshot, _) = snapshot(self.w.svc()).expect("discovers");
        let mut entries = snapshot.entries();
        // One that keeps its name is shown as its old session until that is
        // deleted, and starting that finishes the move.
        let is_left = |entry: &Entry| {
            *entry.name() == self.new_name()
                && entry.state() == EntryState::Exited(Revival::Resurrect)
                && landed(self.w.svc(), entry.name()).is_some()
        };
        let starts = |entry: &Entry| entry.path() == Some(at) && entry.startable().is_ok();
        assert!(
            entries.any(|(_, entry)| starts(entry) || is_left(entry)),
            "{context}: no agent is listed for {}",
            at.display()
        );
    }

    /// The names that have a record, an activity, a scratch directory, a pin
    /// and a session.
    fn names(&self) -> [Vec<SessionName>; 5] {
        let store = &self.w.store;
        let sessions = self.w.host.sessions.lock().expect("lock");
        [
            store.recorded().expect("reads"),
            store.activities().expect("reads").into_keys().collect(),
            store.scratches.lock().expect("lock").clone(),
            pins(&self.w),
            sessions.iter().map(|s| s.name.clone()).collect(),
        ]
    }

    fn assert_here(&self, context: &str) {
        self.assert_files_are_an_agents(context);
        assert!(self.is_here(), "{context}");
        for names in self.names() {
            assert_eq!(names, [session("idea")], "{context}");
        }
    }

    /// It is the one agent, running in the main checkout of its repo.
    fn assert_there(&self, context: &str) {
        self.assert_files_are_an_agents(context);
        assert!(!self.is_here(), "{context}");
        for names in self.names() {
            assert_eq!(names, [self.new_name()], "{context}");
        }
        assert_eq!(
            running(&self.w, self.new_name().as_str()).listed().cwd,
            Some(self.to.clone())
        );
        let listed = self.w.store.repos.lock().expect("lock").clone();
        assert_eq!(listed, [self.root()]);
    }

    /// The conversation its harness opens in the new repo, and what it is sent.
    fn launches(&self) -> (OwnConversation, Vec<String>) {
        let name = self.new_name();
        let spec = exec_spec(self.w.svc(), &name, &self.to).expect("launches");
        let launched = self.w.harnesses.0.launched_in.lock().expect("lock");
        let sent = spec
            .arguments()
            .iter()
            .map(|a| a.to_string_lossy().into_owned());
        (launched.last().expect("launched").clone(), sent.collect())
    }
}

fn continues() -> OwnConversation {
    last_in(THEIRS)
}

#[test]
fn an_agent_moves_with_its_files_conversation_pin_and_scratch_directory() {
    for status in LAUNCHED {
        let idea = Idea::new();
        idea.session(status);
        let plan = idea.plan();
        assert_eq!(plan.destination().path(), idea.to);
        assert_eq!(*plan.session(), session("stats"));
        let becomes_one = matches!(
            plan.does(),
            Does::Move {
                makes: OwnRepo::New(_),
                ..
            }
        );
        assert!(becomes_one);
        idea.assert_here("planned");

        let moved = idea.go(plan).expect("moves");
        assert_eq!(moved.launch.expect("starts").session, session("stats"));
        assert_eq!(moved.repo.path(), idea.to);
        idea.assert_there("moved");
        assert!(idea.to.join(".git").is_dir());
        assert_eq!(idea.launches(), (continues(), Vec::new()));
        let record = idea.w.store.record(&session("stats")).expect("reads");
        assert_eq!(
            record.expect("kept").launches(),
            &Launches::Into(TranscriptRef::new(THEIRS))
        );
        assert_eq!(idea.launches().0, continues(), "and the next time");
    }
}

#[test]
fn what_was_reported_under_the_new_name_before_is_dropped() {
    let idea = Idea::live();
    idea.go(idea.plan()).expect("moves").launch.expect("starts");
    let theirs = Reported::main(MainEvent::Prompted(Input::User("theirs".into())))
        .at_transcript(Some(TranscriptRef::new("/t/theirs")));
    let name = session("stats");
    idea.w.store.report(&name, theirs).expect("reports");
    let title = "Theirs".parse().expect("a title");
    let titled = &TranscriptRef::new("/t/theirs");
    idea.w.store.entitle(&name, titled, &title).expect("stored");
    assert_eq!(idea.title_beside(), None);
    assert_eq!(idea.launches().0, continues());
    let activity = idea.w.store.activity(&name).expect("reads").expect("one");
    assert_eq!(activity.transcript(), Some(&TranscriptRef::new(THEIRS)));
    assert!(!activity.has_taken_a_prompt());
    assert!(activity.earlier().is_empty());
}

#[test]
fn the_last_prompt_and_the_title_go_along_only_in_their_own_conversation() {
    let at = |file: &str| Some(TranscriptRef::new(file));
    let asked = || Reported::main(MainEvent::Prompted(Input::User("graph it".into())));
    let started = || Reported::main(MainEvent::Started);
    let told = || Reported::main(MainEvent::Prompted(Input::Notification));
    let elsewhere = "/t/another";
    for (reports, opens, kept) in [
        (
            vec![asked().at_transcript(at(THEIRS))],
            None,
            Some("graph it"),
        ),
        (vec![asked().at_transcript(at(THEIRS))], at(elsewhere), None),
        (
            vec![
                asked().at_transcript(at(THEIRS)),
                started().at_transcript(at("/t/cleared")),
            ],
            None,
            None,
        ),
        (
            vec![
                asked().at_transcript(at(THEIRS)),
                started().at_transcript(at("/t/cleared")),
                told().at_transcript(at("/t/cleared")),
            ],
            None,
            None,
        ),
        (Vec::new(), None, None),
    ] {
        let context = format!("{reports:?} {opens:?}");
        let idea = Idea::live();
        for report in reports {
            let name = session("idea");
            idea.w.store.report(&name, report).expect("reports");
        }
        let title = "Venues".parse().expect("a title");
        let titled = idea
            .w
            .store
            .entitle(&session("idea"), &TranscriptRef::new(THEIRS), &title);
        titled.expect("stored");
        let old = idea.w.store.activity(&session("idea"));
        let old = old.expect("reads").expect("one").current.expect("in one");
        *idea.w.harnesses.0.opens.lock().expect("lock") = opens;
        idea.go(idea.plan()).expect("moves").launch.expect("starts");
        let shown = old.title.as_ref().map(|title| title.title().clone());
        assert_eq!(idea.title_beside(), shown, "{context}: before its launch");
        idea.launches();
        let activity = idea.w.store.activity(&session("stats"));
        let activity = activity.expect("reads").expect("one");
        assert_eq!(activity.prompt(), kept, "{context}");
        let still_there = activity.transcript() == Some(&TranscriptRef::new(THEIRS));
        let title = still_there.then_some(title);
        assert!(!activity.has_taken_a_prompt(), "{context}");
        let left = activity.earlier().contains_key(&old.current.at);
        assert_eq!(
            left,
            activity.transcript() != Some(&old.current.at),
            "{context}"
        );
        assert_eq!(
            idea.title_beside(),
            title.as_ref().map(|t| t.title().clone()),
            "{context}"
        );
        assert_eq!(activity.current.expect("in one").title, title, "{context}");
    }
}

#[test]
fn an_agent_never_launched_or_whose_conversation_isnt_known_starts_with_its_whole_task() {
    type Record = fn(&Idea) -> AgentRecord;
    let records: [(Record, &str); 4] = [
        (Idea::untold, TASK),
        (
            |idea| {
                let mut record = idea.untold().launched_unrecorded();
                record.acknowledge(Seen::at(SystemTime::now()));
                record
            },
            TASK,
        ),
        (
            |idea| {
                let mut record = idea.untold().launched_unrecorded();
                record.acknowledge(Seen::at(SystemTime::now()));
                record.relaunched(Some(prompt("and by week")))
            },
            "pull stats\nand rank them\n\nand by week",
        ),
        (
            |idea| idea.untold().relaunched(Some(prompt("and by week"))),
            "pull stats\nand rank them\n\nand by week",
        ),
    ];
    for (record, sent) in records {
        let idea = Idea::live();
        idea.w.store.activities.lock().expect("lock").clear();
        idea.record(record(&idea));
        let moved = idea.go(idea.plan()).expect("moves");
        assert_eq!(moved.launch.expect("starts").delivery, Delivery::AtLaunch);
        idea.assert_there(sent);
        assert_eq!(
            idea.launches(),
            (OwnConversation::NotYet, vec![sent.to_string()])
        );
    }
}

#[test]
fn a_prompt_its_conversation_hasnt_seen_is_sent_there_without_the_intro() {
    let into = || TranscriptRef::new(THEIRS);
    for (record, sent) in [
        (Idea::untold as fn(&Idea) -> AgentRecord, TASK),
        (
            |idea| {
                let mut record = idea.untold();
                record.acknowledge(Seen::at(SystemTime::now()));
                record.relaunched(Some(prompt("and by week")))
            },
            "and by week",
        ),
    ] {
        let idea = Idea::live();
        idea.record(record(&idea).launched_into(into()));
        idea.go(idea.plan()).expect("moves");
        assert_eq!(idea.launches(), (continues(), vec![sent.to_string()]));
    }
}

#[test]
fn a_task_sent_again_after_a_switch_and_a_move_isnt_sent_where_it_was_asked() {
    let idea = Idea::live();
    cut_short_once_landed(&idea);
    let leaving = idea.stored();
    let own = OwnConversation::of(&idea.w.store, &session("idea")).expect("reads");
    let other = "other".parse().expect("parses");
    let switched = leaving.clone().switched(other, None, &own);
    let by = leaving.leaving().expect("leaving");
    let arriving = switched.arriving(by, &OwnConversation::NotYet);
    let waits = arriving.pending().expect("its task").prompt();
    assert_eq!(waits.as_str(), TASK);
    let back = arriving.switched_back(leaving.harness()).expect("a way");
    assert_eq!(back.pending(), None);
    assert!(matches!(back.launches(), Launches::Continuing { .. }));
}

#[test]
fn a_folder_that_is_a_repo_moves_as_it_is() {
    let idea = Idea::live();
    let root = idea.folder.path().to_path_buf();
    idea.w.nested(root, Some(Work::default()));
    let plan = idea.plan();
    let is_one = matches!(
        plan.does(),
        Does::Move {
            makes: OwnRepo::Already,
            ..
        }
    );
    assert!(is_one);
    idea.go(plan).expect("moves");
    idea.assert_there("moved");
}

#[test]
fn what_a_record_says_of_a_move_and_of_the_conversation_it_continues_can_be_stored() {
    let idea = Idea::live();
    cut_short_once_landed(&idea);
    let leaving = idea.stored();
    let own = OwnConversation::of(&idea.w.store, &session("idea")).expect("reads");
    let arriving = leaving.arriving(leaving.leaving().expect("leaving"), &own);
    assert!(matches!(arriving.launches(), Launches::Continuing { .. }));
    for record in [leaving, arriving] {
        let json = serde_json::to_string(&record).expect("serializes");
        let read: AgentRecord = serde_json::from_str(&json).expect("reads");
        assert_eq!(read, record);
    }
}

/// How the user goes on after a move that didn't get to its end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Then {
    Moves,
    StartsTheOldName,
    StartsTheRepo,
    /// The agent as it is listed.
    Restarts,
    /// As planned before the move.
    RestartsAsPlanned,
}

const THENS: [Then; 5] = [
    Then::Moves,
    Then::StartsTheOldName,
    Then::StartsTheRepo,
    Then::Restarts,
    Then::RestartsAsPlanned,
];

fn restart_of(idea: &Idea, at: Startable) -> Restart {
    let plan = plan_restart(idea.w.svc(), at, Asked::ByName).expect("plans");
    match plan.elsewhere().expect("not own") {
        RestartApproval::Free(go) => go,
        RestartApproval::Needs(would_stop) => would_stop.force(),
    }
}

fn go_on(idea: &Idea, then: Then, planned: Restart, context: &str) {
    let w = &idea.w;
    let was_here = idea.is_here();
    let halfway = landed(w.svc(), &session("idea")).is_some();
    let restart = |go| restart_within(w.svc(), go, NOW).expect(context);
    match then {
        Then::Moves if was_here || halfway => {
            let moved = idea.go(idea.plan()).expect("moves");
            moved.launch.expect("starts");
        }
        Then::StartsTheOldName if was_here || halfway => {
            attach(w.svc(), &agent("idea"), None, None, w.harness()).expect("starts");
        }
        Then::RestartsAsPlanned if halfway => {
            restart(planned);
        }
        Then::Restarts => {
            let (snapshot, _) = snapshot(w.svc()).expect("discovers");
            let at = if was_here {
                idea.folder.path()
            } else {
                &idea.to
            };
            let mut entries = snapshot.entries();
            match entries.find(|(_, entry)| entry.path() == Some(at)) {
                Some((_, entry)) => {
                    restart(restart_of(idea, entry.startable().expect("startable")));
                }
                None => {
                    resurrect(w.svc(), &session("idea")).expect("starts");
                }
            }
        }
        // The restart is of the session from before.
        Then::StartsTheRepo | Then::RestartsAsPlanned if was_here => return,
        Then::Moves | Then::StartsTheOldName | Then::StartsTheRepo | Then::RestartsAsPlanned => {
            open_repo(w.svc(), &idea.root(), w.harness()).expect("starts");
        }
    }
    if was_here && then != Then::Moves {
        idea.assert_here(context);
        let conversation = OwnConversation::of(&w.store, &session("idea"));
        assert_eq!(conversation.expect("reads"), continues(), "{context}");
    } else {
        idea.assert_there(context);
        assert_eq!(idea.launches().0, continues(), "{context}");
    }
}

#[test]
fn a_move_that_fails_or_is_cut_short_at_any_step_is_carried_on_or_leaves_the_agent_as_it_was() {
    for to in ["stats", "idea"] {
        for mishap in [Mishap::Fails, Mishap::CutShort] {
            for then in THENS {
                for with_session in [true, false] {
                    sweep_mishaps(to, mishap, then, with_session);
                }
            }
        }
    }
}

fn sweep_mishaps(to: &str, mishap: Mishap, then: Then, with_session: bool) {
    let mut left = [0; 2];
    for step in 0.. {
        let context = format!("{to} {mishap:?} {step} {then:?} {with_session}");
        let idea = Idea::going_to(to);
        if with_session {
            idea.session(|cwd| SessionStatus::Live { cwd });
        }
        let planned = restart_of(&idea, idea.startable());
        let plan = idea.plan();
        idea.w.journal().goes_wrong_after(step, mishap);
        let ended = catch_unwind(AssertUnwindSafe(|| idea.go(plan)));
        if idea.w.journal().went_well() {
            ended.expect("ends").expect("moves").launch.expect("starts");
            idea.assert_there(&context);
            break;
        }
        assert_eq!(ended.is_err(), mishap == Mishap::CutShort, "{context}");
        idea.assert_files_are_an_agents(&context);
        left[usize::from(idea.is_here())] += 1;
        if idea.is_here() && mishap == Mishap::Fails {
            let live = is_live(idea.w.svc(), &session("idea")).expect("lists");
            assert_eq!(live, with_session, "{context}");
            assert_eq!(idea.w.store.repos().expect("reads"), [], "{context}");
            assert_eq!(idea.stored().leaving(), None, "{context}");
        }
        go_on(&idea, then, planned, &context);
    }
    let after_the_rename = if to == "idea" { 3 } else { 6 };
    assert!(left[0] >= after_the_rename && left[1] >= 3, "{left:?}");
}

/// Cuts a move short just after its folder was renamed.
fn cut_short_once_landed(idea: &Idea) {
    let (from, plan) = (idea.folder.path().to_path_buf(), idea.plan());
    idea.w.journal().meanwhile(move |_| {
        if !from.exists() {
            std::panic::resume_unwind(Box::new(()));
        }
    });
    assert!(catch_unwind(AssertUnwindSafe(|| idea.go(plan))).is_err());
    idea.w.journal().alone();
    assert!(landed(idea.w.svc(), &session("idea")).is_some());
}

/// An agent of the new name that was started since isn't the one that was
/// shown.
#[test]
fn a_switch_planned_before_its_agent_was_moved_never_stops_one_started_there_since() {
    for started_since in [false, true] {
        let mut idea = Idea::live();
        let to = SwitchTo {
            harness: idea.w.add_harness("other"),
            model: None,
            mode: crate::handoff::SwitchMode::Transfer,
        };
        let planned = plan_switch(idea.w.svc(), idea.startable(), Asked::ByName, to);
        let Ok(SwitchApproval::Free(go)) = planned else {
            panic!("free: {planned:?}");
        };
        cut_short_once_landed(&idea);
        if started_since {
            let cwd = Some(idea.to.clone());
            idea.w.add_session("stats", SessionStatus::Live { cwd });
        }
        let killed = idea.w.host.killed();
        let switched = switch_within(idea.w.svc(), go, NOW);
        assert_eq!(idea.w.host.killed(), killed);
        let record = idea.w.store.record(&session("stats")).expect("reads");
        let runs = record.expect("moved").harness().to_string();
        if started_since {
            assert!(matches!(switched, Err(Error::Changed(_))), "{switched:?}");
            assert_eq!(runs, "fake");
        } else {
            assert_eq!(switched.expect("switches").session, session("stats"));
            assert_eq!(runs, "other");
        }
    }
}

#[test]
fn an_agent_moved_while_a_handover_waits_still_goes_back_to_the_conversation_it_had() {
    let mut idea = Idea::live();
    let other = idea.w.add_harness("other");
    let to = |harness: &HarnessId| SwitchTo {
        harness: harness.clone(),
        model: None,
        mode: crate::handoff::SwitchMode::Transfer,
    };
    let free = |planned: SwitchApproval| match planned {
        SwitchApproval::Free(go) => go,
        planned => panic!("free: {planned:?}"),
    };
    let turn = crate::transcript::TranscriptTurn {
        speaker: crate::transcript::TranscriptSpeaker::User,
        text: TASK.into(),
    };
    *idea.w.harnesses.0.conversation.lock().expect("lock") =
        crate::transcript::ConversationHistory::new(vec![turn], false);
    let typed = idea.stored().relaunched(Some(prompt("and by week")));
    idea.record(typed);

    let there = plan_switch(idea.w.svc(), idea.startable(), Asked::ByName, to(&other));
    *idea.w.host.create_fails.lock().expect("lock") = true;
    switch_within(idea.w.svc(), free(there.expect("plans")), NOW).expect_err("no host");
    *idea.w.host.create_fails.lock().expect("lock") = false;
    idea.go(idea.plan()).expect("moves");
    let record = idea.w.store.record(&session("stats")).expect("reads");
    let waiting = pending_text(&record.expect("moved")).expect("waits");
    assert!(waiting.starts_with(TASK), "{waiting}");
    assert!(waiting.contains("You are continuing"), "{waiting}");
    idea.w.host.sessions.lock().expect("lock").clear();

    let back = plan_repo_switch(idea.w.svc(), &idea.root(), to(idea.w.harness().id()));
    switch_within(idea.w.svc(), free(back.expect("plans")), NOW).expect("switches back");
    assert_eq!(
        idea.launches(),
        (continues(), vec!["and by week".to_string()])
    );
}

#[test]
fn what_an_agent_reported_after_its_new_record_was_stored_goes_with_it_too() {
    let idea = Idea::live();
    cut_short_once_landed(&idea);
    idea.w.journal().goes_wrong_after(2, Mishap::Fails);
    idea.go(idea.plan()).expect_err("a mishap");
    let name = session("stats");
    assert!(idea.w.store.record(&name).expect("reads").is_some());
    let late = TranscriptRef::new("/t/late");
    let late = Reported::main(MainEvent::Started).at_transcript(Some(late));
    let old = session("idea");
    idea.w.store.report(&old, late).expect("reports");
    idea.go(idea.plan()).expect("moves").launch.expect("starts");
    idea.assert_there("finished");
    let OwnConversation::Last { current, .. } = idea.launches().0 else {
        panic!("its own");
    };
    assert_eq!(current.current.at, TranscriptRef::new("/t/late"));
}

#[test]
fn a_move_another_run_finished_meanwhile_leaves_the_agent_that_one_started() {
    let idea = Idea::live();
    cut_short_once_landed(&idea);
    let own = OwnConversation::of(&idea.w.store, &session("idea")).expect("reads");
    let old = idea.stored();
    let started = old
        .arriving(old.leaving().expect("leaving"), &own)
        .launched_into(TranscriptRef::new(THEIRS));
    let plan = idea.plan();
    let (records, theirs) = (Arc::clone(&idea.w.store.records), started.clone());
    idea.w.journal().meanwhile(move |_| {
        let mut records = records.lock().expect("lock");
        records.insert(session("stats"), theirs.clone());
    });
    assert!(matches!(
        idea.go(plan),
        Err(Error::Move(MoveError::Unfinished { .. }))
    ));
    let kept = idea.w.store.record(&session("stats")).expect("reads");
    assert_eq!(kept, Some(started));
}

#[test]
fn a_run_that_finds_the_old_record_forgotten_keeps_the_new_one_as_it_was() {
    let idea = Idea::live();
    cut_short_once_landed(&idea);
    let own = OwnConversation::of(&idea.w.store, &session("idea")).expect("reads");
    let old = idea.stored();
    let theirs = old.arriving(old.leaving().expect("leaving"), &own);
    let plan = idea.plan();
    let (records, arrived) = (Arc::clone(&idea.w.store.records), theirs.clone());
    idea.w.journal().meanwhile(move |_| {
        let mut records = records.lock().expect("lock");
        if records.remove(&session("idea")).is_some() {
            records.insert(session("stats"), arrived.clone());
        }
    });
    assert!(matches!(
        idea.go(plan),
        Err(Error::Move(MoveError::Unfinished { why, .. })) if matches!(*why, Error::Changed(_))
    ));
    let kept = idea.w.store.record(&session("stats")).expect("reads");
    assert_eq!(kept, Some(theirs));
}

#[test]
fn a_landed_move_is_not_launched_under_the_old_name() {
    let idea = Idea::live();
    cut_short_once_landed(&idea);
    let name = session("idea");
    let before = (idea.stored(), idea.w.store.activity(&name).expect("reads"));
    let launched = exec_spec(idea.w.svc(), &name, idea.folder.path());
    assert!(matches!(
        launched,
        Err(Error::Move(MoveError::Elsewhere { to, .. })) if to == idea.to
    ));
    let after = (idea.stored(), idea.w.store.activity(&name).expect("reads"));
    assert_eq!(after, before);
    let launched = idea.w.harnesses.0.launched_in.lock().expect("lock");
    assert!(launched.is_empty());
}

/// A move to a repo of the agent's own name, cut off between listing the repo
/// and renaming the folder.
fn cut_off_once_listed() -> Idea {
    let idea = Idea::going_to("idea");
    idea.session(|cwd| SessionStatus::Live { cwd });
    let plan = idea.plan();
    idea.w.journal().goes_wrong_after(1, Mishap::CutShort);
    assert!(catch_unwind(AssertUnwindSafe(|| idea.go(plan))).is_err());
    idea.w.store.list_repo(&idea.root()).expect("lists");
    idea
}

#[test]
fn a_repo_left_listed_by_a_cut_off_move_is_unlisted_when_moving_there_again_fails() {
    let idea = cut_off_once_listed();
    let plan = idea.plan();
    idea.w.journal().goes_wrong_after(1, Mishap::Fails);
    idea.go(plan).expect_err("a mishap");
    idea.assert_here("failed again");
    assert_eq!(idea.w.store.repos().expect("reads"), []);
}

#[test]
fn a_repo_left_listed_by_a_cut_off_move_is_unlisted_by_a_move_elsewhere() {
    let mut idea = cut_off_once_listed();
    idea.to = idea.to.with_file_name("other");
    let root = idea.root();
    let mut others = idea.w.vcs.other_repos.lock().expect("lock");
    others.insert(idea.to.clone(), root.clone());
    drop(others);
    let moved = idea.go(idea.plan()).expect("moves");
    moved.launch.expect("starts");
    assert_eq!(idea.w.store.repos().expect("reads"), [root]);
}

#[test]
fn an_agent_removed_or_moved_by_another_run_meanwhile_isnt_started_again() {
    type Meanwhile = fn(&mut HashMap<SessionName, AgentRecord>, &Path);
    let changes: [(&str, Meanwhile); 3] = [
        ("removed", |records, folder| {
            records.clear();
            std::fs::remove_dir_all(folder).expect("removes");
        }),
        ("another folder", |_, folder| {
            std::fs::rename(folder, folder.with_file_name("moved")).expect("moves");
            std::fs::create_dir(folder).expect("creates");
        }),
        ("another run", |records, _| {
            let record = records.remove(&session("idea")).expect("kept");
            let by = record.leaving().expect("leaving").clone();
            let other = RepoRoot::new("/r/other".into()).expect("absolute");
            let record = record.set_out(by.but_to(other));
            records.insert(session("idea"), record);
        }),
    ];
    for (what, change) in changes {
        let idea = Idea::live();
        let plan = idea.plan();
        let records = Arc::clone(&idea.w.store.records);
        let folder = idea.folder.path().to_path_buf();
        // The third change, with the agent stopped, lists the repo.
        idea.w.journal().meanwhile(move |nth| {
            if nth == 2 {
                change(&mut records.lock().expect("lock"), &folder);
            }
        });
        idea.w.journal().goes_wrong_after(2, Mishap::Fails);
        idea.go(plan).expect_err(what);
        assert_eq!(idea.w.host.killed(), [session("idea")], "{what}");
        assert_eq!(idea.w.host.created.lock().expect("lock").len(), 0, "{what}");
        let kept = idea.w.store.record(&session("idea")).expect("reads");
        assert_eq!(kept.is_some(), what != "removed", "{what}");
    }
}

#[test]
fn an_agent_that_ended_after_the_move_was_planned_stays_exited_when_that_fails() {
    let idea = Idea::live();
    let plan = idea.plan();
    idea.session(|cwd| SessionStatus::Exited { cwd });
    idea.w.journal().goes_wrong_after(1, Mishap::Fails);
    idea.go(plan).expect_err("a mishap");
    idea.assert_here("failed");
    assert!(!is_live(idea.w.svc(), &session("idea")).expect("lists"));
}

#[test]
fn what_is_left_of_a_move_that_landed_isnt_removed() {
    for with_session in [true, false] {
        let idea = if with_session {
            Idea::live()
        } else {
            Idea::new()
        };
        let name = session("idea");
        let before = with_session.then(|| {
            idea.session(|cwd| SessionStatus::Exited { cwd });
            let listed = find_session(idea.w.svc(), &name).expect("lists");
            let listed = ListedSession::from(&listed.expect("there"));
            let plan = plan_removal(idea.w.svc(), Removable::Session(listed.clone()));
            let plan = plan.expect("plans").elsewhere().expect("not own");
            (listed, plan.discard())
        });
        cut_short_once_landed(&idea);
        let kept = idea.names();
        let refused = |error: &Error| {
            let there = idea.to.display().to_string();
            assert!(error.to_string().contains(&there), "{error}");
            assert!(matches!(error, Error::Move(MoveError::Elsewhere { .. })));
        };
        refused(&removable(idea.w.svc(), &name).expect_err("refused"));
        if let Some((listed, approved)) = before {
            let planned = plan_removal(idea.w.svc(), Removable::Session(listed));
            refused(&planned.map(drop).expect_err("refused"));
            refused(&remove(idea.w.svc(), approved).expect_err("refused"));
        }
        assert_eq!(idea.names(), kept);
        idea.go(idea.plan()).expect("moves").launch.expect("starts");
        idea.assert_there("finished");
    }
}

#[test]
fn a_move_is_finished_when_something_made_its_old_folder_again() {
    let idea = Idea::live();
    cut_short_once_landed(&idea);
    std::fs::create_dir(idea.folder.path()).expect("creates");
    let w = &idea.w;
    attach(w.svc(), &agent("idea"), None, None, w.harness()).expect("starts");
    assert_eq!(w.store.record(&session("idea")).expect("reads"), None);
    std::fs::remove_dir(idea.folder.path()).expect("is still empty");
    idea.assert_there("finished");
}

#[test]
fn a_repo_another_move_landed_at_stays_listed_when_this_one_fails() {
    let idea = Idea::live();
    let plan = idea.plan();
    let there = idea.to.clone();
    idea.w.journal().meanwhile(move |_| {
        let _ = std::fs::create_dir(&there);
    });
    assert!(matches!(idea.go(plan), Err(Error::Occupied(_))));
    assert_eq!(idea.w.store.repos().expect("reads"), [idea.root()]);
    assert!(is_live(idea.w.svc(), &session("idea")).expect("lists"));
}

#[test]
fn finishing_a_move_lists_its_repo_again() {
    let idea = Idea::live();
    cut_short_once_landed(&idea);
    idea.w.store.repos.lock().expect("lock").clear();
    let w = &idea.w;
    attach(w.svc(), &agent("idea"), None, None, w.harness()).expect("starts");
    idea.assert_there("finished");
}

#[test]
fn a_prompt_given_as_a_move_is_finished_or_later_joins_the_task_it_hasnt_been_sent() {
    let whole = format!("{TASK}\n\nand by week");
    let told = |idea: &Idea| {
        let into = TranscriptRef::new(THEIRS);
        idea.record(idea.untold().launched_into(into));
    };
    let untold = |idea: &Idea| {
        idea.w.store.activities.lock().expect("lock").clear();
        idea.record(idea.untold());
    };
    for prepare in [&told as &dyn Fn(&Idea), &untold] {
        for finished in [false, true] {
            let idea = Idea::live();
            prepare(&idea);
            if finished {
                idea.w.journal().meanwhile(|_| {});
                idea.go(idea.plan()).expect("moves").launch.expect("starts");
                let mut sessions = idea.w.host.sessions.lock().expect("lock");
                let cwd = Some(idea.to.clone());
                sessions[0].status = SessionStatus::Exited { cwd };
            } else {
                cut_short_once_landed(&idea);
            }
            let w = &idea.w;
            let more = prompt("and by week");
            if finished {
                let hosted = HostedRepo::admit(w.host.name_limit(), idea.root());
                let at = Startable::main(hosted.expect("hosted"));
                start(w.svc(), &at, w.harness(), Some(more)).expect("starts");
            } else {
                attach(w.svc(), &agent("idea"), Some(&more), None, w.harness()).expect("starts");
            }
            assert_eq!(idea.launches().1, [whole.as_str()], "{finished}");
        }
    }
}

#[test]
fn the_conversations_it_was_in_before_go_with_it_to_every_launch() {
    let idea = Idea::live();
    let next = TranscriptRef::new("/t/idea-2");
    let cleared = Reported::main(MainEvent::Started).at_transcript(Some(next.clone()));
    let name = session("idea");
    idea.w.store.report(&name, cleared).expect("reports");
    idea.go(idea.plan()).expect("moves");
    for launch in ["first", "second"] {
        let OwnConversation::Last { current, earlier } = idea.launches().0 else {
            panic!("its own");
        };
        assert_eq!(current.current.at, next, "{launch}");
        let known: Vec<_> = earlier.into_keys().collect();
        assert_eq!(known, [TranscriptRef::new(THEIRS)], "{launch}");
    }
}

#[test]
fn a_repo_with_other_worktrees_or_that_git_doesnt_take_is_refused_before_the_stop() {
    type Refused = fn(&MoveError) -> bool;
    let changes: [(Change, Refused); 2] = [
        (
            |idea| {
                let linked = idea.folder.path().join(".git/worktrees/fix");
                std::fs::create_dir_all(linked).expect("creates");
            },
            |e| matches!(e, MoveError::Worktrees),
        ),
        (
            |idea| idea.w.nested(idea.folder.path().to_path_buf(), None),
            |e| matches!(e, MoveError::NotWhole(_)),
        ),
    ];
    for (change, refused) in changes {
        for planned_before in [false, true] {
            let idea = Idea::live();
            let folder = idea.folder.path().to_path_buf();
            idea.w.nested(folder, Some(Work::default()));
            let plan = planned_before.then(|| idea.plan());
            change(&idea);
            let error = match plan {
                None => idea.try_plan().map(drop),
                Some(plan) => idea.go(plan).map(drop),
            };
            let error = error.expect_err("refused");
            assert!(matches!(&error, Error::Move(e) if refused(e)), "{error}");
            assert_eq!(idea.w.host.killed(), []);
            assert_eq!(idea.stored().leaving(), None);
        }
    }
}

#[test]
fn a_move_whose_folder_cant_be_renamed_starts_the_agent_again_and_lists_no_repo() {
    use std::os::unix::fs::PermissionsExt;
    let idea = Idea::live();
    let repos = idea.to.parent().expect("a parent").to_path_buf();
    let allow = move |mode| {
        let mode = std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(&repos, mode).expect("allowed");
    };
    let plan = idea.plan();
    allow(0o500);
    let refused = idea.try_plan();
    allow(0o700);
    assert!(matches!(
        refused,
        Err(Error::Move(MoveError::Unwritable(_)))
    ));
    let forbid = allow.clone();
    idea.w.journal().meanwhile(move |_| forbid(0o500));
    let failed = idea.go(plan);
    idea.w.journal().alone();
    allow(0o700);
    assert!(matches!(failed, Err(Error::Io { .. })), "{failed:?}");
    idea.assert_here("not renamed");
    assert!(is_live(idea.w.svc(), &session("idea")).expect("lists"));
    assert_eq!(idea.w.store.repos().expect("reads"), []);
    let plan = idea.plan();
    let makes_none = matches!(
        plan.does(),
        Does::Move {
            makes: OwnRepo::Already,
            ..
        }
    );
    assert!(makes_none);
    idea.go(plan).expect("moves").launch.expect("starts");
    idea.assert_there("again");
}

#[test]
fn a_cut_off_move_goes_nowhere_else_and_keeps_to_the_folder_it_was_of() {
    let idea = Idea::live();
    let plan = idea.plan();
    idea.w.journal().goes_wrong_after(1, Mishap::CutShort);
    assert!(catch_unwind(AssertUnwindSafe(|| idea.go(plan))).is_err());
    std::fs::create_dir(&idea.to).expect("creates");
    assert_eq!(landed(idea.w.svc(), &session("idea")), None);
    std::fs::remove_dir(&idea.to).expect("removes");
    std::fs::rename(idea.folder.path(), &idea.to).expect("renames");
    assert!(landed(idea.w.svc(), &session("idea")).is_some());
    let elsewhere = plan_move(idea.w.svc(), &idea.folder, &idea.to.with_file_name("other"));
    assert!(matches!(
        elsewhere,
        Err(Error::Move(MoveError::Elsewhere { to, .. })) if to == idea.to
    ));
}

type Change = fn(&Idea);
/// What it is, how it comes about and how it is refused.
type Refusal = (&'static str, Change, fn(&Error) -> bool);

const REFUSALS: [Refusal; 13] = [
    (
        "an empty directory there",
        |idea| std::fs::create_dir(&idea.to).expect("creates"),
        |e| matches!(e, Error::Occupied(_)),
    ),
    (
        "a file there",
        |idea| std::fs::write(&idea.to, "").expect("writes"),
        |e| matches!(e, Error::Occupied(_)),
    ),
    (
        "a broken link there",
        |idea| std::os::unix::fs::symlink("gone", &idea.to).expect("links"),
        |e| matches!(e, Error::Occupied(_)),
    ),
    (
        "no parent",
        |idea| std::fs::remove_dir(idea.to.parent().expect("one")).expect("removes"),
        |e| matches!(e, Error::Move(MoveError::NoParent(_))),
    ),
    (
        "in a repo",
        |idea| idea.w.vcs.not_repos.lock().expect("lock").clear(),
        |e| matches!(e, Error::Move(MoveError::InRepo { .. })),
    ),
    (
        "a session of the name",
        |idea| {
            idea.w
                .add_session("stats", SessionStatus::Exited { cwd: None });
        },
        |e| matches!(e, Error::Move(MoveError::NameTaken(_))),
    ),
    (
        "a worktree of the name in another case",
        |idea| {
            idea.w.existing_worktree("Stats");
        },
        |e| matches!(e, Error::Move(MoveError::NameTaken(_))),
    ),
    (
        "a scratch directory of the name",
        |idea| {
            idea.w.store.scratch(&session("stats")).expect("makes one");
        },
        |e| matches!(e, Error::Move(MoveError::NameTaken(_))),
    ),
    (
        "no harness",
        |idea| idea.w.harnesses.0.missing.store(true, Ordering::SeqCst),
        |e| matches!(e, Error::NotInstalled { .. }),
    ),
    (
        "no record",
        |idea| idea.w.store.records.lock().expect("lock").clear(),
        |e| matches!(e, Error::NoRecord(_)),
    ),
    (
        "a namesake",
        |idea| {
            idea.w.existing_worktree("idea");
        },
        |e| matches!(e, Error::Move(MoveError::NotItsOwn(_)) | Error::Changed(_)),
    ),
    (
        "another start",
        |idea| {
            let mut sessions = idea.w.host.sessions.lock().expect("lock");
            sessions[0].status = SessionStatus::Live {
                cwd: Some("/elsewhere".into()),
            };
        },
        |e| matches!(e, Error::Move(MoveError::NotItsOwn(_))),
    ),
    (
        "another folder",
        |idea| {
            std::fs::rename(idea.folder.path(), idea.folder.path().with_file_name("x"))
                .expect("renames");
        },
        |e| matches!(e, Error::Changed(_)),
    ),
];

#[test]
fn a_move_that_cant_be_is_refused_before_anything_is_touched() {
    for (what, change, refused) in REFUSALS {
        for planned_before in [false, true] {
            let idea = Idea::live();
            let plan = planned_before.then(|| idea.plan());
            change(&idea);
            let record = idea.w.store.record(&session("idea")).expect("reads");
            let error = match plan {
                None => idea.try_plan().map(drop),
                Some(plan) => idea.go(plan).map(drop),
            }
            .expect_err(what);
            assert!(refused(&error), "{what}: {error:?}");
            assert_eq!(idea.w.host.killed(), [], "{what}");
            let now = idea.w.store.record(&session("idea")).expect("reads");
            assert_eq!(now, record, "{what}");
        }
    }
}

#[test]
fn a_destination_among_the_agents_or_on_another_disk_is_refused() {
    let mut idea = Idea::live();
    idea.to = idea.w.layout.root().join("stats");
    let refused = idea.try_plan();
    assert!(matches!(
        refused,
        Err(Error::Move(MoveError::AmongAgents(_)))
    ));
    let disk = |path: &Path| {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path).expect("there").dev()
    };
    // Always a file system of its own on Linux and macOS.
    let other = PathBuf::from("/dev");
    assert_ne!(disk(&other), disk(idea.folder.path()));
    idea.w
        .vcs
        .not_repos
        .lock()
        .expect("lock")
        .push(other.clone());
    idea.to = other.join("stats");
    let refused = idea.try_plan();
    assert!(matches!(refused, Err(Error::Move(MoveError::OtherDisk(_)))));
}

#[test]
fn a_repo_listed_at_the_destination_that_is_gone_doesnt_take_its_name() {
    let idea = Idea::live();
    let gone = RepoRoot::new(idea.to.clone()).expect("absolute");
    idea.w.store.list_repo(&gone).expect("lists");
    idea.w
        .vcs
        .not_repos
        .lock()
        .expect("lock")
        .push(idea.to.clone());
    idea.plan();
}

#[test]
fn the_callers_own_session_is_planned_and_never_moved() {
    let mut idea = Idea::live();
    let plan = idea.plan();
    idea.w.own = Some(session("idea"));
    let [own, later] = [(); 2].map(|()| {
        let planned = plan_move(idea.w.svc(), &idea.folder, &idea.to).expect("plans");
        let Planned::Own(own) = planned else {
            panic!("its own");
        };
        own.into_plan()
    });
    assert_eq!(own.shown().destination().path(), idea.to);
    assert!(matches!(idea.go(plan), Err(Error::OwnSession(_))));
    idea.assert_here("refused");
    let handed = own.look_again(idea.w.svc()).expect("as shown");
    assert_eq!(*handed.name(), session("idea"));
    assert_eq!(handed.destination(), &idea.root());
    assert_eq!(handed.new_repo_notice(), Some(FAKE_NOTICE));
    idea.w.prompts("idea");
    let refused = later.look_again(idea.w.svc());
    assert!(matches!(refused, Err(Error::WouldStop { .. })));
}

#[test]
fn what_changed_since_it_was_shown_is_refused_before_the_stop() {
    let changes: [Refusal; 4] = [
        (
            "another start",
            |idea| {
                let mut sessions = idea.w.host.sessions.lock().expect("lock");
                sessions[0].identity = Identity::Start(crate::sessions::LaunchId::new("new"));
            },
            |e| matches!(e, Error::Changed(_)),
        ),
        (
            "a repo",
            |idea| std::fs::create_dir(idea.folder.path().join(".git")).expect("creates"),
            |e| matches!(e, Error::Changed(_)),
        ),
        (
            "work",
            |idea| idea.w.prompts("idea"),
            |e| matches!(e, Error::WouldStop { .. }),
        ),
        (
            "a background session",
            |idea| {
                let idle = Lurking::Survivor(SurvivorState::Idle);
                idea.w.harnesses.0.lurk(idea.folder.path(), idle);
            },
            |e| matches!(e, Error::Changed(_)),
        ),
    ];
    for (what, change, refused) in changes {
        let idea = Idea::live();
        let plan = idea.plan();
        change(&idea);
        let error = idea.go(plan).expect_err(what);
        assert!(refused(&error), "{what}: {error:?}");
        assert_eq!(idea.w.host.killed(), [], "{what}");
        assert!(idea.is_here(), "{what}");
    }
}

#[test]
fn a_file_written_as_the_agent_is_stopped_goes_with_the_rest() {
    let idea = Idea::live();
    let last = idea.folder.path().join("last.md");
    *idea.w.host.writes_when_killed.lock().expect("lock") = Some(last);
    idea.go(idea.plan()).expect("moves");
    assert!(idea.to.join("last.md").exists());
}

fn stage(at: &Path) -> PathBuf {
    at.join(format!(".{}-init", crate::command::installed()))
}

#[test]
fn what_a_killed_git_init_left_goes_with_the_next_move() {
    for is_repo in [false, true] {
        let idea = Idea::live();
        if is_repo {
            let root = idea.folder.path().to_path_buf();
            idea.w.nested(root, Some(Work::default()));
        }
        let left = stage(idea.folder.path()).join(".git");
        std::fs::create_dir_all(left.join("objects/pack")).expect("creates");
        std::fs::write(left.join("config.lock"), "").expect("writes");
        idea.go(idea.plan()).expect("moves").launch.expect("starts");
        idea.assert_there("again");
        assert!(!stage(&idea.to).exists());
        assert!(!idea.to.join(".git/config.lock").exists());
    }
}

#[test]
fn what_is_the_users_where_the_repo_is_made_is_refused_before_the_stop_and_kept() {
    let theirs: [fn(&Path); 5] = [
        |at| std::fs::write(at, "mine").expect("writes"),
        |at| std::os::unix::fs::symlink(at.with_file_name("gone"), at).expect("links"),
        |at| std::fs::create_dir_all(at.join("notes")).expect("creates"),
        |at| {
            std::fs::create_dir(at).expect("creates");
            std::fs::write(at.join(".git"), "gitdir: ../other").expect("writes");
        },
        |at| {
            std::fs::create_dir_all(at.join(".git/objects/ab")).expect("creates");
            std::fs::write(at.join(".git/objects/ab/cd"), "").expect("writes");
        },
    ];
    let in_the_way = |refused: &Error, at: &Path| {
        let named = matches!(refused, Error::Move(MoveError::InTheWay(path)) if path == at);
        assert!(named, "{refused}");
        assert!(at.symlink_metadata().is_ok());
    };
    for write in theirs {
        let idea = Idea::live();
        let at = stage(idea.folder.path());
        let plan = idea.plan();
        write(&at);
        in_the_way(&idea.try_plan().expect_err("refused"), &at);
        in_the_way(&idea.go(plan).expect_err("refused"), &at);
        assert_eq!(idea.w.host.killed(), []);

        let idea = Idea::live();
        let at = stage(idea.folder.path());
        let plan = idea.plan();
        let late = at.clone();
        idea.w.journal().meanwhile(move |nth| {
            if nth == 0 {
                write(&late);
            }
        });
        in_the_way(&idea.go(plan).expect_err("refused"), &at);
        idea.w.journal().alone();
        assert_eq!(idea.w.host.killed(), [session("idea")]);
        idea.assert_here("written as it was stopped");

        let idea = Idea::live();
        let root = idea.folder.path().to_path_buf();
        write(&stage(&root));
        idea.w.nested(root, Some(Work::default()));
        idea.go(idea.plan()).expect("moves");
        assert!(stage(&idea.to).symlink_metadata().is_ok());
    }
}

#[test]
fn a_move_whose_repo_is_made_goes_on_when_where_it_was_made_cant_be_cleared() {
    let idea = Idea::live();
    let plan = idea.plan();
    let made_in = stage(idea.folder.path());
    idea.w.journal().meanwhile(move |_| {
        if made_in.exists() {
            std::fs::write(made_in.join("late"), "").expect("writes");
        }
    });
    idea.go(plan).expect("moves").launch.expect("starts");
    idea.w.journal().alone();
    idea.assert_there("moved");
    assert!(stage(&idea.to).join("late").exists());
}

#[test]
fn a_folder_that_became_a_repo_as_the_agent_was_stopped_is_left_as_it_is() {
    let idea = Idea::live();
    let plan = idea.plan();
    let theirs = idea.folder.path().join(".git/theirs");
    let made = theirs.clone();
    idea.w.journal().meanwhile(move |nth| {
        if nth == 0 {
            std::fs::create_dir_all(&made).expect("creates");
        }
    });
    assert!(matches!(idea.go(plan), Err(Error::Changed(_))));
    idea.w.journal().alone();
    assert!(theirs.exists());
    idea.assert_here("refused");
}

#[test]
fn an_agent_another_start_took_over_as_it_was_stopped_stays() {
    let idea = Idea::live();
    let cwd = Some(idea.folder.path().to_path_buf());
    *idea.w.host.taken_over.lock().expect("lock") = Some(SessionStatus::Live { cwd });
    assert!(matches!(idea.go(idea.plan()), Err(Error::Changed(_))));
    idea.assert_here("taken over");
    assert!(is_live(idea.w.svc(), &session("idea")).expect("lists"));
}

#[test]
fn what_the_move_stops_is_shown_and_its_background_session_is_stopped_first() {
    let idea = Idea::live();
    idea.w.prompts("idea");
    let busy = Lurking::Survivor(SurvivorState::Busy);
    idea.w.harnesses.0.lurk(idea.folder.path(), busy);
    let plan = idea.plan();
    let Does::Move {
        stops: Some(_),
        background,
        ..
    } = plan.does()
    else {
        panic!("it stops something");
    };
    let stops = BackgroundFate::Stops(SurvivorState::Busy);
    assert_eq!(*background, stops);
    assert_eq!(idea.go(plan).expect("moves").background, stops);
    let steps = idea.w.journal().steps();
    let at = |step: &Step| steps.iter().position(|s| s == step).expect("done");
    let stop = at(&Step::Stop(idea.folder.path().to_path_buf()));
    assert!(at(&Step::Kill(session("idea"))) < stop);
    assert!(stop < at(&Step::Delete(session("idea"))));
    idea.assert_there("moved");
}

fn listed(repos: &[PathBuf]) -> Vec<RepoRoot> {
    let roots = repos.iter().map(|path| RepoRoot::new(path.clone()));
    roots.collect::<Result<_, _>>().expect("absolute")
}

#[test]
fn a_bare_name_goes_where_most_of_the_listed_repos_that_exist_are() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let made = |path: &str| {
        let at = dir.path().join(path);
        std::fs::create_dir_all(&at).expect("creates");
        at
    };
    let [api, web, dots] = ["code/api", "code/web", "config/dots"].map(made);
    let gone = ["config/a", "config/b", "config/c"].map(|path| dir.path().join(path));
    let code = dir.path().join("code");
    let parent = |repos: &[PathBuf]| usual_parent(&listed(repos)).map(Path::to_path_buf);
    assert_eq!(parent(&[]), None, "no repos");
    assert_eq!(
        parent(std::slice::from_ref(&api)),
        Some(code.clone()),
        "one"
    );
    assert_eq!(parent(&[api.clone(), dots.clone()]), None, "a tie");
    assert_eq!(
        parent(&[api.clone(), web.clone(), dots.clone()]),
        Some(code)
    );
    let mostly_gone: Vec<PathBuf> = [api, web, dots].into_iter().chain(gone.clone()).collect();
    assert_eq!(
        parent(&mostly_gone),
        Some(dir.path().join("code")),
        "missing"
    );
    assert_eq!(parent(&gone), None, "all missing");
}

#[test]
fn only_an_agent_with_no_repo_can_be_moved_also_one_cut_short() {
    let idea = Idea::live();
    let svc = idea.w.svc();
    let found = movable(svc, &session("idea")).expect("its folder");
    assert_eq!(found, idea.folder);
    idea.w.existing_worktree("fix");
    let refused = movable(idea.w.svc(), &session("fix")).expect_err("has a repo");
    assert_eq!(refused.to_string(), "fix already has a repo");
    let unknown = movable(idea.w.svc(), &session("nothing"));
    assert!(matches!(unknown, Err(Error::NotFound(_))));
    cut_short_once_landed(&idea);
    assert!(!idea.is_here());
    let found = movable(idea.w.svc(), &session("idea")).expect("unfinished");
    assert_eq!(found, idea.folder);
}

#[test]
fn a_listed_agent_with_no_folder_is_told_so() {
    let idea = Idea::live();
    std::fs::remove_dir_all(idea.folder.path()).expect("removes");
    let refused = movable(idea.w.svc(), &session("idea")).expect_err("gone");
    assert_eq!(refused.to_string(), "idea has no folder to move");
}

#[test]
fn a_typed_destination_is_trimmed_and_a_name_alone_goes_in_the_usual_directory() {
    let code = Some(Path::new("/code"));
    let (base, home) = (Path::new("/b/c"), Path::new("/h"));
    let to = |typed: &str| typed_destination(typed, base, Some(home), code);
    for (typed, path) in [
        (" named ", "/code/named".into()),
        ("~/x ", "/h/x".into()),
        (" /x/y", "/x/y".into()),
        ("sub/x", "/b/c/sub/x".into()),
        ("../x", "/b/x".into()),
    ] {
        assert_eq!(to(typed), Ok(path), "{typed:?}");
    }
    assert_eq!(to(" "), Err(DestinationError::Empty));
    let other = DestinationError::OtherUser("~bob/x".into());
    assert_eq!(to("~bob/x"), Err(other));
    let no_home = typed_destination("~/x", base, None, code);
    assert_eq!(no_home, Err(DestinationError::NoHome("~/x".into())));
    let nowhere = typed_destination("named", base, Some(home), None);
    let why = DestinationError::NoUsualDirectory("named".into());
    assert_eq!(nowhere, Err(why));
}

#[test]
fn a_plan_says_whether_the_conversation_goes_on_or_the_task_is_sent_again() {
    let goes_on = |idea: &Idea| match idea.plan().does() {
        Does::Move { goes_on, .. } => goes_on,
        Does::Finish => panic!("a whole move"),
    };
    let idea = Idea::live();
    assert_eq!(goes_on(&idea), GoesOn::InItsConversation);
    idea.record(idea.untold());
    assert_eq!(goes_on(&idea), GoesOn::FromItsTask);
}

#[test]
fn a_snapshot_puts_a_name_alone_where_the_listed_repos_are_not_the_others() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let listed = dir.path().join("listed/api");
    std::fs::create_dir_all(&listed).expect("creates");
    let idea = Idea::live();
    idea.w.existing_worktree("fix");
    let root = RepoRoot::new(listed.clone()).expect("absolute");
    idea.w.store.list_repo(&root).expect("lists");
    let (snapshot, _) = snapshot(idea.w.svc()).expect("discovers");
    assert_eq!(snapshot.usual_parent(), listed.parent());
}
