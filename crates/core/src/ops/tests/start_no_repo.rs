//! Starting an agent with no repo.

use super::taken::{KEPT, SITES, Take};
use super::*;
use crate::activity::{Current, Join, Talk};
use crate::ports::Replaced;
use crate::sessions::{Began, Reason};

const TASK: &str = "pull stats\nand rank them";
const NAME: &str = "pull-stats-rank-them";

fn new(w: &World) -> Result<Launch> {
    start_no_repo(w.svc(), &prompt(TASK), w.harness())
}

fn folders(w: &World) -> Vec<String> {
    let folders = w.layout.own_folders().expect("scans");
    folders.iter().map(|f| f.name().to_string()).collect()
}

fn folder(w: &World) -> PathBuf {
    w.layout.own_folder(agent(NAME)).path().to_path_buf()
}

#[test]
fn it_starts_in_a_folder_of_its_own_with_its_whole_task_on_the_record_first() {
    let w = World::new();
    let launch = new(&w).expect("starts");
    assert_eq!(launch.session, session(NAME));
    assert_eq!(launch.delivery, Delivery::AtLaunch);
    assert_eq!(std::fs::read_dir(folder(&w)).expect("lists").count(), 0);
    {
        let created = w.host.created.lock().expect("lock");
        assert_eq!(created[0].pane.cwd(), folder(&w));
        let record = created[0].record.as_ref().expect("stored before");
        assert_eq!(record.task().map(Prompt::as_str), Some(TASK));
        let sent = pending_text(record).expect("a prompt");
        assert!(sent.starts_with("You are in a folder of your own"));
        assert!(sent.ends_with(TASK), "{sent}");
    }
    let (snapshot, _) = snapshot(w.svc()).expect("discovers");
    let (_, entry) = snapshot.entry(&session(NAME)).expect("listed");
    assert_eq!(entry.called().as_str(), "pull stats");
    assert_eq!(launch.wait(), Ok(Reached::Running));
    assert_eq!(folders(&w), [NAME]);
}

#[test]
fn a_name_anything_has_in_any_case_is_passed_over() {
    let other_case = "Pull-Stats-Rank-Them";
    let file: Take = |w, name| {
        let dir = w.layout.own_folders_dir();
        std::fs::create_dir_all(&dir).expect("creates");
        std::fs::write(dir.join(name), "").expect("writes");
    };
    let in_either_case = KEPT.into_iter().chain(SITES);
    let takes =
        in_either_case.flat_map(|(what, take)| [(what, take, NAME), (what, take, other_case)]);
    for (what, take, name) in takes.chain([("a file", file, NAME)]) {
        let w = World::new();
        take(&w, name);
        let launch = new(&w).expect("starts");
        assert_eq!(launch.session.as_str(), "pull-stats-rank-2", "{what}");
    }
}

#[test]
fn a_name_with_a_main_checkout_or_a_scratch_directory_is_passed_over() {
    let mut w = World::new();
    let root = w.layout.root().with_file_name("Pull-Stats-Rank-Them");
    std::fs::create_dir_all(&root).expect("creates");
    w.vcs = crate::testing::FakeVcs::new(&root);
    w.add_session("other", SessionStatus::Live { cwd: Some(root) });
    w.store
        .scratch(&session("pull-stats-rank-2"))
        .expect("makes one");
    let launch = new(&w).expect("starts");
    assert_eq!(launch.session.as_str(), "pull-stats-rank-3");
}

#[test]
fn starts_at_the_same_time_each_get_an_agent() {
    let w = World::new();
    let together = std::sync::Barrier::new(6);
    let started: std::collections::BTreeSet<String> = std::thread::scope(|scope| {
        let starts: Vec<_> = (0..6)
            .map(|_| {
                scope.spawn(|| {
                    together.wait();
                    new(&w).expect("starts").session.to_string()
                })
            })
            .collect();
        let ended = starts.into_iter().map(|start| start.join().expect("ends"));
        ended.collect()
    });
    assert_eq!(started.len(), 6);
    assert_eq!(folders(&w), started.into_iter().collect::<Vec<_>>());
    assert_eq!(w.store.recorded().expect("reads").len(), 6);
}

#[test]
fn a_harness_that_isnt_installed_is_found_out_before_anything_is_made() {
    let w = World::new();
    w.harnesses.0.missing.store(true, Ordering::SeqCst);
    assert!(matches!(new(&w), Err(Error::NotInstalled { .. })));
    assert!(!w.layout.root().exists());
}

/// Starts it again, and gives the prompt its harness is launched with.
fn sent_when_started_again(w: &World) -> String {
    let again = attach(w.svc(), &agent(NAME), None, None, w.harness()).expect("starts");
    assert_eq!(again.delivery, Delivery::AtLaunch);
    exec_spec(w.svc(), &session(NAME), &folder(w)).expect("launches");
    launched_with(w).expect("a prompt")
}

#[test]
fn a_start_that_fails_leaves_a_listed_agent_that_is_sent_its_task_when_started_again() {
    type Fail = fn(&World) -> Error;
    let fails: [(&str, Fail); 3] = [
        ("marking the launch", |w| {
            *w.store.mark_fails.lock().expect("lock") = true;
            let failed = new(w).expect_err("fails");
            *w.store.mark_fails.lock().expect("lock") = false;
            failed
        }),
        ("creating the session", |w| {
            create_fails(w, true);
            let failed = new(w).expect_err("fails");
            create_fails(w, false);
            failed
        }),
        ("running the harness", |w| {
            let why = Began::Failed(Reason::said("no such program"));
            w.host.listens().send(why).expect("is listened to");
            let failed = new(w).expect("creates").wait().expect_err("fails");
            w.host.kill(&running(w, NAME)).expect("kills");
            failed.into()
        }),
    ];
    for (step, fail) in fails {
        let w = World::new();
        let failed = fail(&w).to_string();
        let opens = "pull-stats-rank-them didn't start: ";
        assert!(failed.starts_with(opens), "{step}: {failed}");
        let kept = ". Its prompt is sent when it starts";
        assert!(failed.ends_with(kept), "{step}: {failed}");
        let (snapshot, _) = snapshot(w.svc()).expect("discovers");
        let (_, entry) = snapshot.entry(&session(NAME)).expect("listed");
        assert_eq!(entry.called().as_str(), "pull stats", "{step}");
        let sent = sent_when_started_again(&w);
        assert!(
            sent.starts_with("You are in a folder of your own"),
            "{step}"
        );
        assert!(sent.ends_with(TASK), "{step}: {sent}");
    }
}

#[test]
fn a_start_whose_record_another_stored_first_leaves_no_folder() {
    let w = World::new();
    let theirs = AgentRecord::new(w.harness().id().clone(), Some(prompt("theirs")));
    *w.store.overtaking.lock().expect("lock") = Some(theirs.clone());
    assert!(matches!(new(&w), Err(Error::ChangedWhileStarting(_))));
    assert_eq!(folders(&w), Vec::<String>::new());
    let record = w.store.record(&session(NAME)).expect("reads");
    assert_eq!(record, Some(theirs));
    assert_eq!(*w.store.notes.lock().expect("lock"), Vec::<String>::new());
}

#[test]
fn a_start_another_got_in_before_leaves_the_folder_to_it() {
    let w = World::new();
    let status = SessionStatus::Live {
        cwd: Some(folder(&w)),
    };
    let theirs = SessionInfo {
        name: session(NAME),
        status,
        identity: Identity::Unidentified,
    };
    *w.host.appears.lock().expect("lock") = Some((1, theirs));
    assert!(matches!(new(&w), Err(Error::Host(HostError::Live(_)))));
    assert_eq!(folders(&w), [NAME]);
    assert_eq!(w.host.killed(), []);
    assert!(w.store.record(&session(NAME)).expect("reads").is_some());
}

#[test]
fn it_isnt_started_past_a_link() {
    let w = World::new();
    let outside = w.layout.root().with_file_name("outside");
    std::fs::create_dir_all(&outside).expect("creates");
    std::fs::create_dir_all(w.layout.root()).expect("creates");
    std::os::unix::fs::symlink(&outside, w.layout.own_folders_dir()).expect("links");
    let refused = new(&w).expect_err("refused").to_string();
    assert!(refused.ends_with(".no-repo: it is a link"), "{refused}");
    assert_eq!(std::fs::read_dir(&outside).expect("lists").count(), 0);
}

#[test]
fn it_is_called_what_its_harness_calls_its_conversation_once_that_is_read() {
    let w = World::new();
    let launch = new(&w).expect("starts");
    let called = || {
        let (snapshot, _) = snapshot(w.svc()).expect("discovers");
        let (_, entry) = snapshot.entry(&launch.session).expect("listed");
        entry.called().as_str().to_string()
    };
    let at = TranscriptRef::new("/t/s.jsonl");
    let made = w.store.record(&launch.session).expect("reads");
    let launched = made.clone().expect("kept").launched_into(at.clone());
    let replaced = w
        .store
        .replace_record(&launch.session, made.as_ref(), &launched);
    assert_eq!(replaced.expect("writes"), Replaced::Done);
    let opened = MainEvent::Launched(Launched::Into {
        join: Join::Untraced,
        opens: Current {
            at: at.clone(),
            talk: Talk::Unspoken,
        },
        run: Run::Again,
    });
    let report = |event| w.store.report(&launch.session, Reported::main(event));
    report(opened).expect("reports");
    let read = || read_title(w.svc(), &launch.session, &at, None).expect("reads");
    read();
    assert_eq!(called(), "pull stats");
    *w.harnesses.0.title.lock().expect("lock") = "Weekly stats".parse().ok();
    read();
    assert_eq!(called(), "Weekly stats");
}

#[test]
fn a_task_of_any_length_or_of_symbols_alone_starts_an_agent_titled_by_it() {
    let long = "stats ".repeat(5000);
    for (task, name) in [(long.trim(), "stats-stats-stats"), ("?!", "one-off")] {
        let w = World::new();
        let launch = start_no_repo(w.svc(), &prompt(task), w.harness()).expect("starts");
        assert_eq!(launch.session.as_str(), name);
        let (snapshot, _) = snapshot(w.svc()).expect("discovers");
        let (_, entry) = snapshot.entry(&launch.session).expect("listed");
        assert_eq!(entry.called().as_str(), task);
    }
}
