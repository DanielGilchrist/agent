use super::*;
use crate::model::HostedRepo;
use crate::names::GivenTitle;
use crate::tenancy::{Keeper, SessionFate};
use crate::testing::NAME_LIMIT;

fn main_of(repo: &RepoRoot) -> Startable {
    Startable::main(HostedRepo::admit(NAME_LIMIT, repo.clone()).expect("admitted"))
}

fn worktree_at(worktree: AgentWorktree) -> Startable {
    HostedWorktree::admit(NAME_LIMIT, worktree)
        .expect("admitted")
        .into()
}

fn folder_at(folder: OwnFolder) -> Startable {
    let folder = Hosting::admit(NAME_LIMIT, folder);
    folder.startable().expect("admitted")
}

/// Agents that can be called `api`, as the main checkout of [`World`] is.
const NAMESAKES: [fn(&World) -> Startable; 2] = [
    |w| worktree_at(w.existing_worktree("api")),
    |w| folder_at(w.own_folder("api")),
];

fn start_at(w: &World, at: &Startable, task: Option<&str>) -> Result<Launch> {
    start(w.svc(), at, w.harness(), task.map(prompt))
}

/// `at` was started to do `task`, and its session has gone since.
fn was_started(w: &World, at: &Startable, task: &str) {
    start_at(w, at, Some(task)).expect("starts");
    w.host.sessions.lock().expect("lock").clear();
    w.host.created.lock().expect("lock").clear();
}

fn api(w: &World) -> Option<AgentRecord> {
    w.store.record(&session("api")).expect("reads")
}

/// Every way to start `at` is refused for the agent at `holder`, whose record
/// and activity stay as they are.
fn is_refused_for(w: &World, at: &Startable, holder: &Path) {
    let record = api(w);
    let activities = w.store.activities().expect("reads");
    let restarted = plan_restart(w.svc(), at.clone(), Asked::ByName).map(drop);
    for refused in [start_at(w, at, Some("mine")).map(drop), restarted] {
        assert!(
            matches!(&refused, Err(Error::Taken { path, .. }) if path == holder),
            "{refused:?}"
        );
    }
    assert_eq!(api(w), record);
    assert_eq!(w.store.activities().expect("reads"), activities);
    assert!(w.host.created.lock().expect("lock").is_empty());
}

#[test]
fn a_main_checkout_is_never_started_from_the_record_of_an_idle_agent_of_its_name() {
    for namesake in NAMESAKES {
        let w = World::new();
        let theirs = namesake(&w);
        was_started(&w, &theirs, "theirs");
        is_refused_for(&w, &main_of(&w.vcs.root), theirs.cwd());
        let refused = open_repo(w.svc(), &w.vcs.root, w.harness());
        assert_eq!(
            refused.expect_err("refused").to_string(),
            format!("api is taken by {}", theirs.cwd().display())
        );
        start_at(&w, &theirs, None).expect("starts");
        assert!(api(&w).expect("a record").pending().is_some());
    }
}

#[test]
fn an_agent_is_never_started_from_the_record_of_an_idle_main_checkout_of_its_name() {
    for namesake in NAMESAKES {
        let w = World::new();
        w.store.list_repo(&w.vcs.root).expect("lists");
        was_started(&w, &main_of(&w.vcs.root), "theirs");
        is_refused_for(&w, &namesake(&w), w.vcs.root.path());
        open_repo(w.svc(), &w.vcs.root, w.harness()).expect("starts");
    }
}

#[test]
fn an_older_record_with_a_task_is_the_folders() {
    let w = World::new();
    let folder = w.own_folder("api");
    let record = AgentRecord::with_no_repo(w.harness().id().clone(), prompt("theirs"));
    w.store
        .records
        .lock()
        .expect("lock")
        .insert(session("api"), record);
    is_refused_for(&w, &main_of(&w.vcs.root), folder.path());
}

#[test]
fn an_older_record_is_whose_session_there_is_and_the_first_checkouts_without_one() {
    let w = World::new();
    w.store.list_repo(&w.vcs.root).expect("lists");
    let worktree = worktree_at(w.existing_worktree("api"));
    w.records("api");
    is_refused_for(&w, &worktree, w.vcs.root.path());
    let cwd = Some(worktree.cwd().to_path_buf());
    w.add_session("api", SessionStatus::Exited { cwd });
    is_refused_for(&w, &main_of(&w.vcs.root), worktree.cwd());
    start_at(&w, &worktree, None).expect("starts");
}

#[test]
fn a_main_checkout_starts_afresh_after_a_removed_agent_and_a_worktree_made_again_does_not() {
    for namesake in NAMESAKES {
        let w = World::new();
        let removed = namesake(&w);
        was_started(&w, &removed, "theirs");
        std::fs::remove_dir_all(removed.cwd()).expect("removes");
        open_repo(w.svc(), &w.vcs.root, w.harness()).expect("starts");
        let record = api(&w).expect("a record");
        assert_eq!(record.pending(), None);
        assert_eq!(record.launches(), &Launches::Never);
        assert_eq!(record.home(), Some(w.vcs.root.path()));

        let w = World::new();
        let removed = namesake(&w);
        was_started(&w, &removed, "theirs");
        std::fs::remove_dir_all(removed.cwd()).expect("removes");
        start_at(&w, &namesake(&w), None).expect("starts");
        assert!(api(&w).expect("a record").pending().is_some());
    }
}

#[test]
fn a_repo_that_was_moved_goes_on_with_its_record() {
    let w = World::new();
    let old = w.vcs.root.path().with_file_name("old").join("api");
    std::fs::create_dir_all(&old).expect("creates");
    let repo = RepoRoot::new(old.clone()).expect("absolute");
    w.store.list_repo(&repo).expect("lists");
    was_started(&w, &main_of(&repo), "mine");
    std::fs::remove_dir_all(&old).expect("removes");
    w.vcs.not_repos.lock().expect("lock").push(old);
    open_repo(w.svc(), &w.vcs.root, w.harness()).expect("starts");
    let record = api(&w).expect("a record");
    assert!(record.pending().is_some());
    assert_eq!(record.home(), Some(w.vcs.root.path()));
}

#[test]
fn a_main_checkout_is_not_started_over_the_exited_session_of_another_repo() {
    let w = World::new();
    let other = w.vcs.root.path().with_file_name("other").join("api");
    std::fs::create_dir_all(&other).expect("creates");
    let cwd = Some(other.clone());
    w.add_session("api", SessionStatus::Exited { cwd });
    let sessions = w.host.sessions.lock().expect("lock").clone();
    is_refused_for(&w, &main_of(&w.vcs.root), &other);
    assert_eq!(*w.host.sessions.lock().expect("lock"), sessions);
}

#[test]
fn an_idle_agent_whose_record_has_the_name_is_the_one_shown_and_attached_to() {
    for namesake in NAMESAKES {
        let w = World::new();
        w.store.list_repo(&w.vcs.root).expect("lists");
        let theirs = namesake(&w);
        was_started(&w, &theirs, "theirs");
        let (snapshot, _) = snapshot(w.svc()).expect("discovers");
        let (_, shown) = snapshot.entry(&session("api")).expect("listed");
        assert_eq!(shown.startable().expect("startable"), theirs);
        attach(w.svc(), &agent("api"), None, None, w.harness()).expect("attaches");
        let created = w.host.created.lock().expect("lock");
        assert_eq!(created[0].pane.cwd(), theirs.cwd());
    }
}

/// The record of `api` as a build that knew no homes wrote it.
fn older_record(w: &World) {
    w.converses("api");
    assert_eq!(api(w).expect("a record").home(), None);
}

fn launched_at(at: &Startable) -> SessionStatus {
    let cwd = Some(at.cwd().to_path_buf());
    SessionStatus::Exited { cwd }
}

fn rm(w: &World, name: &str) {
    let target = removable(w.svc(), &session(name)).expect("removable");
    let plan = plan_removal(w.svc(), target).expect("plans").elsewhere();
    let approved = plan.expect("not own").approve().expect("loses nothing");
    remove(w.svc(), approved).expect("removes");
}

fn rm_record(w: &World) -> Option<PathBuf> {
    let ToRemove::Record(agent) = to_remove(w.svc(), &session("api")).expect("reads") else {
        return None;
    };
    let home = agent.home().expect("a home").to_path_buf();
    agent.remove(w.svc()).expect("removes");
    Some(home)
}

#[test]
fn a_launch_says_where_an_agent_of_an_older_build_works() {
    let w = World::new();
    older_record(&w);
    let main = main_of(&w.vcs.root);
    exec_spec(w.svc(), &session("api"), main.cwd()).expect("launches");
    assert_eq!(api(&w).expect("a record").home(), Some(main.cwd()));
}

#[test]
fn a_launch_never_opens_the_conversation_of_an_agent_elsewhere() {
    for namesake in NAMESAKES {
        let w = World::new();
        let theirs = namesake(&w);
        was_started(&w, &theirs, "theirs");
        let record = api(&w);
        let refused = exec_spec(w.svc(), &session("api"), w.vcs.root.path());
        assert!(
            matches!(&refused, Err(Error::Taken { path, .. }) if path == theirs.cwd()),
            "{refused:?}"
        );
        assert_eq!(api(&w), record);
    }
}

#[test]
fn an_agent_of_an_older_build_takes_its_record_with_its_session_though_another_has_its_name() {
    for namesake in NAMESAKES {
        let w = World::new();
        w.store.list_repo(&w.vcs.root).expect("lists");
        let other = namesake(&w);
        older_record(&w);
        let main = main_of(&w.vcs.root);
        w.add_session("api", launched_at(&main));
        let listed = ListedSession::from(&w.host.sessions.lock().expect("lock")[0]);
        let plan = plan_removal(w.svc(), Removable::Session(listed)).expect("plans");
        let approved = plan.elsewhere().expect("not own").approve().expect("clean");
        remove(w.svc(), approved).expect("removes");
        assert_eq!(api(&w), None);
        start_at(&w, &other, None).expect("starts");
        assert_eq!(api(&w).expect("a record").launches(), &Launches::Never);
    }
}

#[test]
fn removing_an_agent_leaves_the_record_of_the_one_of_its_name_that_has_it() {
    let w = World::new();
    w.store.list_repo(&w.vcs.root).expect("lists");
    let worktree = w.existing_worktree("api");
    was_started(&w, &main_of(&w.vcs.root), "theirs");
    let record = api(&w);
    let plan = plan_removal(w.svc(), Removable::Worktree(worktree.clone())).expect("plans");
    let approved = plan.elsewhere().expect("not own").approve().expect("clean");
    remove(w.svc(), approved).expect("removes");
    assert!(!worktree.path().exists());
    assert_eq!(api(&w), record);
}

#[test]
fn an_idle_agent_takes_its_record_with_it_though_another_has_its_name() {
    for namesake in NAMESAKES {
        let w = World::new();
        w.store.list_repo(&w.vcs.root).expect("lists");
        let removed = namesake(&w);
        was_started(&w, &removed, "theirs");
        rm(&w, "api");
        assert!(!removed.cwd().exists());
        assert_eq!(api(&w), None);
    }
}

#[test]
fn an_agent_starts_afresh_in_place_of_one_removed_from_another_directory() {
    for namesake in NAMESAKES {
        let w = World::new();
        let removed = w.layout.root().join("zoo/api");
        std::fs::create_dir_all(removed.join(".git")).expect("creates");
        let removed = w.layout.worktree_at(&removed).expect("a worktree");
        was_started(&w, &worktree_at(removed.clone()), "theirs");
        std::fs::remove_dir_all(removed.path()).expect("removes");
        let at = namesake(&w);
        start_at(&w, &at, None).expect("starts");
        let record = api(&w).expect("a record");
        assert_eq!(record.pending(), None);
        assert_eq!(record.home(), Some(at.cwd()));
    }
}

#[test]
fn removing_the_record_of_an_idle_repo_frees_its_name_and_leaves_the_agent_that_wants_it() {
    for namesake in NAMESAKES {
        let w = World::new();
        w.store.list_repo(&w.vcs.root).expect("lists");
        let main = main_of(&w.vcs.root);
        was_started(&w, &main, "theirs");
        w.store.scratch(&session("api")).expect("makes one");
        let waiting = namesake(&w);
        is_refused_for(&w, &waiting, main.cwd());
        assert_eq!(rm_record(&w), Some(main.cwd().to_path_buf()));
        assert_eq!(api(&w), None);
        assert!(waiting.cwd().exists());
        start_at(&w, &waiting, None).expect("starts");
        assert_eq!(rm_record(&w), None, "it is the agent's that is there");
    }
}

#[test]
fn a_forgotten_repo_with_no_session_leaves_its_name_free_and_its_conversation_until_it_is_taken() {
    let w = World::new();
    w.store.list_repo(&w.vcs.root).expect("lists");
    let main = main_of(&w.vcs.root);
    was_started(&w, &main, "theirs");
    let folder = folder_at(w.own_folder("api"));
    is_refused_for(&w, &folder, main.cwd());
    unlist_repo(w.svc(), main.cwd()).expect("forgets");
    assert!(api(&w).is_some());
    start_at(&w, &folder, None).expect("starts");
    assert_eq!(api(&w).expect("a record").home(), Some(folder.cwd()));
}

#[test]
fn a_record_replaced_while_its_worktree_is_made_is_left_alone() {
    let w = World::new();
    let theirs = AgentRecord::new(w.harness().id().clone(), Some(prompt("theirs")));
    let at = w.layout.worktree(&w.vcs.root, agent("fix"));
    let lands = (at.path().to_path_buf(), session("fix"), theirs.clone());
    *w.store.once_there.lock().expect("lock") = Some(lands);
    let refused = create_fix(&w, Some("mine"));
    assert!(
        matches!(&refused, Err(Error::ChangedWhileStarting(_))),
        "{refused:?}"
    );
    assert_eq!(stored(&w), theirs);
}

#[test]
fn the_name_of_a_listed_repo_that_cant_be_reached_is_not_free() {
    for namesake in NAMESAKES {
        let w = World::new();
        let volume = w.vcs.root.path().with_file_name("volume");
        let away = volume.join("api");
        std::fs::create_dir_all(&away).expect("creates");
        let repo = RepoRoot::new(away.clone()).expect("absolute");
        w.store.list_repo(&repo).expect("lists");
        was_started(&w, &main_of(&repo), "theirs");
        std::fs::remove_dir_all(volume).expect("removes");
        w.vcs.not_repos.lock().expect("lock").push(away.clone());
        for at in [main_of(&w.vcs.root), namesake(&w)] {
            is_refused_for(&w, &at, &away);
        }
    }
}

#[test]
fn a_record_an_earlier_build_moved_is_the_repos_it_went_to() {
    let w = World::new();
    let to = w.vcs.root.clone();
    let id = w.harness().id().clone();
    let by = serde_json::json!({
        "to": to, "folder": 1, "since": std::time::SystemTime::now(),
    });
    let record: AgentRecord = serde_json::from_value(serde_json::json!({
        "harness": id, "launches": "never", "moved": { "arrived": by },
    }))
    .expect("reads");
    assert_eq!(record.home(), Some(to.path()));
}

#[test]
fn a_folder_with_a_record_has_the_name_beside_a_session_launched_nobody_knows_where() {
    let w = World::new();
    w.store.list_repo(&w.vcs.root).expect("lists");
    let folder = w.own_folder("api");
    was_started(&w, &folder_at(folder.clone()), "theirs");
    w.add_session("api", SessionStatus::Exited { cwd: None });
    let found = find_session(w.svc(), &session("api")).expect("lists");
    let home = find_home(w.svc(), &agent("api"), found.as_ref()).expect("finds");
    assert_eq!(home, Some(Home::Folder(folder.clone())));
    let (snapshot, _) = snapshot(w.svc()).expect("discovers");
    let (_, shown) = snapshot.entry(&session("api")).expect("listed");
    assert_eq!(shown.startable().expect("startable"), folder_at(folder));
}

#[test]
fn a_main_checkout_is_not_called_what_a_removed_agents_conversation_was() {
    let title = |w: &World| {
        let (snapshot, _) = snapshot(w.svc()).expect("discovers");
        let (_, shown) = snapshot.entry(&session("api")).expect("listed");
        shown.title_beside().cloned()
    };
    for namesake in NAMESAKES {
        let w = World::new();
        w.store.list_repo(&w.vcs.root).expect("lists");
        w.agent("api", Doing::Idle);
        w.host.sessions.lock().expect("lock").clear();
        w.store
            .report(
                &session("api"),
                Reported::main(MainEvent::Prompted(Input::User("go".into())))
                    .at_transcript(Some(TranscriptRef::new("/t/api"))),
            )
            .expect("reports");
        older_record(&w);
        let called = "theirs".parse::<GivenTitle>().expect("a title");
        w.store
            .entitle(&session("api"), &TranscriptRef::new("/t/api"), &called)
            .expect("keeps");
        assert_eq!(title(&w).as_ref(), Some(called.title()));
        let removed = namesake(&w);
        let record = api(&w).expect("a record").at_home(removed.cwd());
        let mut records = w.store.records.lock().expect("lock");
        records.insert(session("api"), record);
        drop(records);
        std::fs::remove_dir_all(removed.cwd()).expect("removes");
        assert_eq!(title(&w), None);
    }
}

/// Of `api`, which runs in a worktree, and all that is kept under its name.
fn a_running_api(w: &World) -> (AgentRecord, Activity) {
    let worktree = w.existing_worktree("api");
    w.records("api");
    let cwd = Some(worktree.path().to_path_buf());
    w.add_session("api", SessionStatus::Live { cwd });
    let event = Reported::main(MainEvent::Started);
    w.store.report(&session("api"), event).expect("reports");
    w.store.scratch(&session("api")).expect("makes one");
    let activity = w.store.activity(&session("api")).expect("reads");
    (api(w).expect("a record"), activity.expect("one"))
}

fn all_of_api_is_kept(w: &World, kept: &(AgentRecord, Activity)) {
    assert_eq!(api(w).as_ref(), Some(&kept.0));
    let activity = w.store.activity(&session("api")).expect("reads");
    assert_eq!(activity.as_ref(), Some(&kept.1));
    let scratch = w.store.existing_scratch(&session("api"));
    assert!(scratch.expect("reads").is_some());
}

#[test]
fn removing_a_name_in_another_case_finds_no_agent_and_leaves_all_of_the_one_that_has_it() {
    for ignores_case in [true, false] {
        let w = World::new();
        w.store.ignores_case.store(ignores_case, Ordering::SeqCst);
        let kept = a_running_api(&w);
        let refused = to_remove(w.svc(), &session("API"));
        assert!(
            matches!(&refused, Err(Error::NotFound(name)) if *name == session("API")),
            "{refused:?}"
        );
        all_of_api_is_kept(&w, &kept);
    }
}

#[test]
fn a_repo_called_the_same_in_another_case_opens_only_on_a_disk_that_keeps_case_apart() {
    for ignores_case in [true, false] {
        let w = World::new();
        w.store.ignores_case.store(ignores_case, Ordering::SeqCst);
        let kept = a_running_api(&w);
        let at = w.vcs.root.path().with_file_name("other").join("API");
        std::fs::create_dir_all(&at).expect("creates");
        let repo = RepoRoot::new(at).expect("absolute");
        let opened = open_repo(w.svc(), &repo, w.harness());
        let record = w.store.record(&session("API")).expect("reads");
        if ignores_case {
            assert_eq!(
                opened.expect_err("refused").to_string(),
                "api has that name, since case is ignored"
            );
            assert_eq!(record, None);
            assert!(w.host.created.lock().expect("lock").is_empty());
            assert_eq!(w.store.repos().expect("reads"), []);
        } else {
            opened.expect("starts");
            assert_eq!(record.expect("a record").home(), Some(repo.path()));
        }
        all_of_api_is_kept(&w, &kept);
    }
}

#[test]
fn removing_an_agent_that_never_started_leaves_what_a_forgotten_repo_of_its_name_kept() {
    for namesake in NAMESAKES {
        let w = World::new();
        let forgotten = w.vcs.root.path().with_file_name("other").join("api");
        std::fs::create_dir_all(&forgotten).expect("creates");
        let main = main_of(&RepoRoot::new(forgotten).expect("absolute"));
        was_started(&w, &main, "theirs");
        w.store.scratch(&session("api")).expect("makes one");
        let record = api(&w);
        let removed = namesake(&w);
        let target = removable(w.svc(), &session("api")).expect("removable");
        let plan = plan_removal(w.svc(), target).expect("plans").elsewhere();
        let approved = plan.expect("not own").approve().expect("loses nothing");
        let done = remove(w.svc(), approved).expect("removes");
        assert!(!removed.cwd().exists());
        assert_eq!(api(&w), record);
        assert!(
            w.store
                .existing_scratch(&session("api"))
                .expect("reads")
                .is_some()
        );
        let (Removed::Agent { session: fate, .. } | Removed::Folder { session: fate, .. }) = done
        else {
            panic!("{done:?}");
        };
        let keeper = Keeper::Namesake(main.cwd().to_path_buf());
        assert_eq!(fate, SessionFate::GoesAlone(keeper));
    }
}

#[test]
fn deleting_a_session_leaves_what_an_agent_elsewhere_kept_under_its_name() {
    let w = World::new();
    was_started(&w, &main_of(&w.vcs.root), "theirs");
    w.store.scratch(&session("api")).expect("makes one");
    let record = api(&w);
    let gone = w.layout.root().join("zoo/api");
    w.add_session("api", SessionStatus::Exited { cwd: Some(gone) });
    rm(&w, "api");
    assert!(w.host.sessions.lock().expect("lock").is_empty());
    assert_eq!(api(&w), record);
    assert!(
        w.store
            .existing_scratch(&session("api"))
            .expect("reads")
            .is_some()
    );
}

#[test]
fn an_agent_with_no_record_is_removed_though_one_of_another_spelling_is_left() {
    let w = World::new();
    w.store.ignores_case.store(true, Ordering::SeqCst);
    w.records("fix");
    let worktree = w.existing_worktree("FIX");
    let cwd = Some(worktree.path().to_path_buf());
    w.add_session("FIX", SessionStatus::Exited { cwd });
    w.store.pin(&session("FIX")).expect("pins");
    rm(&w, "FIX");
    assert!(!worktree.path().exists());
    assert!(w.host.sessions.lock().expect("lock").is_empty());
    assert_eq!(w.store.pinned().expect("reads"), []);
    assert_eq!(w.store.recorded().expect("reads"), [session("fix")]);
}

#[test]
fn a_worktree_whose_record_says_where_it_was_before_the_root_moved_takes_all_that_is_kept() {
    let w = World::new();
    let worktree = w.existing_worktree("fix");
    let old = w.vcs.root.path().with_file_name("old").join("api/fix");
    was_started(&w, &worktree_at(worktree.clone()), "mine");
    let record = stored(&w).at_home(&old);
    let mut records = w.store.records.lock().expect("lock");
    records.insert(session("fix"), record);
    drop(records);
    w.store.scratch(&session("fix")).expect("makes one");
    rm(&w, "fix");
    assert!(!worktree.path().exists());
    assert_eq!(w.store.record(&session("fix")).expect("reads"), None);
    let scratch = w.store.existing_scratch(&session("fix"));
    assert_eq!(scratch.expect("reads"), None);
}

#[test]
fn an_idle_worktree_with_a_damaged_record_is_removed_when_another_has_its_name() {
    let w = World::new();
    w.store.list_repo(&w.vcs.root).expect("lists");
    let worktree = w.existing_worktree("api");
    w.store.record_fails.store(true, Ordering::SeqCst);
    rm(&w, "api");
    assert!(!worktree.path().exists());
}

#[test]
fn a_scratch_directory_left_under_another_spelling_is_named_as_what_is_in_the_way() {
    let w = World::new();
    w.store.ignores_case.store(true, Ordering::SeqCst);
    w.store.scratch(&session("api")).expect("makes one");
    let at = w.vcs.root.path().with_file_name("other").join("API");
    std::fs::create_dir_all(&at).expect("creates");
    let repo = RepoRoot::new(at).expect("absolute");
    let refused = open_repo(w.svc(), &repo, w.harness());
    assert_eq!(
        refused.expect_err("refused").to_string(),
        "/state/scratch/api is in the way, since case is ignored"
    );
}
