use super::*;
use crate::activity::MainEvent;
use crate::model::{EntryState, Unstartable};

fn started(w: &World, folder: &Path) -> String {
    let launch = quick(w.svc(), folder, None, w.harness()).expect("starts");
    launch.session.to_string()
}

fn root(w: &World) -> PathBuf {
    w.vcs.root.path().to_path_buf()
}

/// A new folder next to the repo, which is in none.
fn outside(w: &World, name: &str) -> PathBuf {
    let folder = root(w).parent().expect("a parent").join(name);
    std::fs::create_dir_all(&folder).expect("creates");
    w.vcs.not_repos.lock().expect("lock").push(folder.clone());
    folder
}

fn record(w: &World) -> AgentRecord {
    AgentRecord::new(w.harness().id().clone(), None)
}

fn keep_record(w: &World, name: &str, record: AgentRecord) {
    let mut records = w.store.records.lock().expect("lock");
    records.insert(session(name), record);
}

fn exits(w: &World, name: &str) {
    for found in w.host.sessions.lock().expect("lock").iter_mut() {
        if found.name.as_str() == name {
            let cwd = found.cwd().map(Path::to_path_buf);
            found.status = SessionStatus::Exited { cwd };
        }
    }
}

/// Runs its `agent exec`.
fn launches(w: &World, name: &str, folder: &Path) {
    exec_spec(w.svc(), &session(name), folder).expect("launches");
}

fn conversations(w: &World) -> Vec<Option<String>> {
    let launched = w.harnesses.0.launched_in.lock().expect("lock");
    let into = |own: &OwnConversation| match own {
        OwnConversation::Last { current, .. } => Some(format!("{:?}", current.at)),
        OwnConversation::NotYet | OwnConversation::Unrecorded { .. } => None,
    };
    launched.iter().map(into).collect()
}

fn here_in(w: &World, cwd: &Path) -> Result<String> {
    here(w.svc(), cwd).map(|here| here.name().to_string())
}

#[test]
fn agents_started_in_one_folder_are_numbered_after_its_repo_and_run_in_the_folder_itself() {
    let w = World::new();
    let sub = root(&w).join("docs");
    std::fs::create_dir(&sub).expect("creates");
    assert_eq!([started(&w, &sub), started(&w, &sub)], ["api-2", "api-3"]);
    let created = w.host.created.lock().expect("lock");
    assert!(created.iter().all(|made| made.pane.cwd() == sub));
}

#[test]
fn outside_a_repo_the_folder_names_it_as_far_as_a_session_name_can() {
    let w = World::new();
    assert_eq!(started(&w, &outside(&w, "weather")), "weather-2");
    assert_eq!(started(&w, &outside(&w, ".my notes")), "my-notes-2");
    assert_eq!(started(&w, &outside(&w, "天気")), "quick-2");
    let long = outside(&w, "a-name-over-the-limit");
    assert_eq!(started(&w, &long), "a-name-over-the-li-2");
}

#[test]
fn a_name_is_skipped_when_anything_has_it_in_any_letter_case() {
    let w = World::new();
    w.add_session("API-2", SessionStatus::Exited { cwd: None });
    keep_record(&w, "Api-3", record(&w));
    w.store
        .report(&session("aPi-4"), Reported::main(MainEvent::Ended))
        .expect("reports");
    w.store.scratch(&session("apI-5")).expect("makes");
    w.existing_worktree("API-6");
    let listed = outside(&w, "Api-7");
    w.store
        .list_repo(&crate::paths::RepoRoot::new(listed).expect("absolute"))
        .expect("lists");
    assert_eq!(started(&w, &root(&w)), "api-8");
}

#[test]
fn a_name_whose_start_failed_at_any_step_is_free_again_at_once_with_nothing_left() {
    let w = World::new();
    let fails: [&std::sync::Mutex<bool>; 3] = [
        &w.host.create_fails,
        &w.store.report_fails,
        &w.store.mark_fails,
    ];
    for step in fails {
        *step.lock().expect("lock") = true;
        let task = Some("go".parse().expect("parses"));
        quick(w.svc(), &root(&w), task, w.harness()).expect_err("fails");
        *step.lock().expect("lock") = false;
        assert_eq!(w.store.kept().expect("lists"), []);
    }
    assert_eq!(started(&w, &root(&w)), "api-2");
}

#[test]
fn a_name_being_started_is_skipped_until_it_is_let_go() {
    let w = World::new();
    let held = w.store.hold(&session("API-2")).expect("looks");
    assert_eq!(started(&w, &root(&w)), "api-3");
    drop(held);
    assert_eq!(started(&w, &root(&w)), "api-2");
}

#[test]
fn what_a_start_that_was_killed_left_does_not_keep_the_name_or_reach_the_next_agent() {
    let w = World::new();
    let theirs = record(&w).relaunched(Some("theirs".parse().expect("parses")));
    keep_record(&w, "api-2", theirs);
    w.store
        .report(&session("api-2"), Reported::main(MainEvent::Ended))
        .expect("reports");
    assert_eq!(started(&w, &root(&w)), "api-2");
    let now = w.store.record(&session("api-2")).expect("reads");
    assert_eq!(now.expect("recorded").pending(), None);
}

#[test]
fn a_name_whose_agent_ran_is_kept_by_its_record() {
    let w = World::new();
    keep_record(&w, "api-2", record(&w).launched_unrecorded());
    w.store.scratch(&session("api-3")).expect("makes");
    keep_record(&w, "api-3", record(&w));
    assert_eq!(started(&w, &root(&w)), "api-4");
}

fn attach_plan(w: &World, name: &str) -> AttachPlan {
    plan(w.svc(), &agent(name), Some(&w.vcs.root)).expect("plans")
}

fn has_no_worktree(w: &World) -> bool {
    w.layout.scan_states().expect("scans").is_empty()
}

#[test]
fn an_attach_that_waited_while_its_name_was_taken_is_refused_and_changes_nothing() {
    let w = World::new();
    let waiting = attach_plan(&w, "api-2");
    started(&w, &root(&w));
    launches(&w, "api-2", &root(&w));
    let before = w.store.record(&session("api-2")).expect("reads");
    let refused = execute(w.svc(), waiting, Some(&prompt("go")), w.harness());
    assert_eq!(
        refused.expect_err("taken").to_string(),
        format!(
            "api-2 is taken. A session has it. It was launched in {}",
            root(&w).display()
        )
    );
    assert_eq!(w.store.record(&session("api-2")).expect("reads"), before);
    assert!(has_no_worktree(&w));
}

#[test]
fn a_new_worktree_is_refused_while_another_agent_is_starting_under_its_name() {
    let w = World::new();
    let _held = w.store.hold(&session("fix")).expect("looks");
    let refused = [
        execute(w.svc(), attach_plan(&w, "Fix"), None, w.harness()),
        check_out(&w, "fix"),
    ];
    for refused in refused {
        let why = refused.expect_err("held").to_string();
        assert!(
            why.ends_with("is taken. Another agent is starting under it"),
            "{why}"
        );
    }
    assert!(has_no_worktree(&w));
    assert_eq!(w.store.kept().expect("lists"), []);
}

#[test]
fn a_new_worktree_is_refused_a_name_a_checkout_or_session_has_in_any_letter_case() {
    let w = World::new();
    w.existing_worktree("fix");
    w.add_session("Other", SessionStatus::Exited { cwd: None });
    for name in ["Fix", "api", "API", "other"] {
        let refused = execute(w.svc(), attach_plan(&w, name), None, w.harness());
        assert!(matches!(refused, Err(Error::Taken { .. })), "{name}");
    }
    assert_eq!(w.layout.scan_states().expect("scans").len(), 1);
    assert_eq!(w.store.kept().expect("lists"), []);
}

#[test]
fn a_taken_name_is_found_before_the_user_is_asked_for_a_prompt() {
    let w = World::new();
    let ask_first = |name: &str| check_startable(w.svc(), &attach_plan(&w, name), w.harness());
    ask_first("fix").expect("free");
    ask_first("fix").expect("let go again");
    assert_eq!(
        ask_first("api").expect_err("the repo's own").to_string(),
        format!(
            "api is taken. The checkout in {} has it. Run `{} repo` there to attach to it",
            root(&w).display(),
            crate::command::name()
        )
    );
    let other = w.existing_worktree("other");
    assert_eq!(
        ask_first("Other").expect_err("a worktree's").to_string(),
        format!(
            "Other is taken. The worktree in {} has it",
            other.path().display()
        )
    );
    let _held = w.store.hold(&session("fix")).expect("looks");
    ask_first("fix").expect_err("being started");
    assert_eq!(w.store.kept().expect("lists"), []);
}

#[test]
fn a_checkout_reaches_the_agent_of_a_worktree_whose_repo_was_moved() {
    let w = World::new();
    let at = w.existing_worktree("topic");
    w.vcs.set_head(at.path(), Head::Branch(branch("topic")));
    let admin = root(&w).join(".git/worktrees/topic");
    std::fs::write(admin.join("locked"), "initializing").expect("writes");
    let refused = check_out(&w, "topic");
    assert!(matches!(refused, Err(Error::Creating(_))));

    std::fs::remove_dir_all(admin).expect("removes");
    assert!(matches!(at.state(), WorktreeState::Unlinked(_)));
    check_out(&w, "topic").expect("starts");
    check_out(&w, "topic").expect("attaches");
    let created = w.host.created.lock().expect("lock").len();
    assert_eq!(created, 1);

    std::fs::remove_file(at.path().join(".git")).expect("removes");
    let refused = check_out(&w, "topic");
    assert!(matches!(refused, Err(Error::WorktreeGone { .. })));
}

fn check_out(w: &World, name: &str) -> Result<Launch> {
    checkout_launch(w.svc(), &w.vcs.root, &on_branch(name), None, w.harness())
}

#[test]
fn a_checkout_never_reaches_a_quick_agent_of_its_name_running_or_exited() {
    let w = World::new();
    started(&w, &root(&w));
    launches(&w, "api-2", &root(&w));
    let created = w.host.created.lock().expect("lock").len();
    for exited in [false, true] {
        if exited {
            exits(&w, "api-2");
        }
        let refused = check_out(&w, "api-2");
        assert!(matches!(
            refused,
            Err(Error::Taken {
                by: TakenBy::Session(_),
                ..
            })
        ));
        assert!(has_no_worktree(&w));
    }
    w.existing_worktree("api-2");
    let at = w.layout.worktree(&w.vcs.root, agent("api-2"));
    w.vcs
        .heads
        .lock()
        .expect("lock")
        .insert(at.path().to_path_buf(), Head::Branch(branch("api-2")));
    let refused = check_out(&w, "api-2");
    assert!(matches!(refused, Err(Error::SessionElsewhere { .. })));
    assert_eq!(w.host.created.lock().expect("lock").len(), created);
}

#[test]
fn a_checkout_continues_only_the_conversation_of_its_own_session() {
    let w = World::new();
    keep_record(
        &w,
        "topic",
        record(&w).launched_into(crate::activity::TranscriptRef::new("/t/gone")),
    );
    check_out(&w, "topic").expect("starts");
    let worktree = w.layout.worktree(&w.vcs.root, agent("topic"));
    launches(&w, "topic", worktree.path());
    exits(&w, "topic");
    std::fs::remove_dir_all(worktree.path()).expect("removes");
    w.vcs.heads.lock().expect("lock").remove(worktree.path());
    check_out(&w, "topic").expect("starts again");
    launches(&w, "topic", worktree.path());
    let own = format!("{:?}", crate::activity::TranscriptRef::new("/t/topic-1"));
    assert_eq!(conversations(&w), [None, Some(own)]);
}

#[test]
fn nothing_is_claimed_for_a_folder_that_is_not_there_or_a_harness_that_is_not_installed() {
    let w = World::new();
    let file = root(&w).join("file");
    std::fs::write(&file, "").expect("writes");
    for folder in [root(&w).join("gone"), file] {
        quick(w.svc(), &folder, None, w.harness()).expect_err("no folder");
    }
    w.harnesses
        .0
        .missing
        .store(true, std::sync::atomic::Ordering::SeqCst);
    quick(w.svc(), &root(&w), None, w.harness()).expect_err("no harness");
    assert_eq!(w.store.recorded().expect("lists"), []);
}

#[test]
fn only_the_users_own_words_are_its_first_prompt() {
    let w = World::new();
    let pending = |name: &str| {
        let record = w.store.record(&session(name)).expect("reads");
        let record = record.expect("recorded");
        record.pending().map(|pending| pending.prompt.to_string())
    };
    started(&w, &root(&w));
    assert_eq!(pending("api-2"), None);
    let task = "is it raining".parse().expect("parses");
    quick(w.svc(), &root(&w), Some(task), w.harness()).expect("starts");
    assert_eq!(pending("api-3").as_deref(), Some("is it raining"));
}

#[test]
fn two_in_one_folder_each_resume_their_own_conversation() {
    let w = World::new();
    let folder = root(&w);
    for name in ["api-2", "api-3"] {
        assert_eq!(started(&w, &folder), name);
        launches(&w, name, &folder);
    }
    exits(&w, "api-2");
    let again = attach(
        w.svc(),
        &"api-2".parse().expect("parses"),
        None,
        None,
        w.harness(),
    );
    assert_eq!(again.expect("starts").session.as_str(), "api-2");
    launches(&w, "api-2", &folder);

    let (snapshot, _) = snapshot(w.svc()).expect("discovers");
    let (_, entry) = snapshot.entry(&session("api-3")).expect("listed");
    let at = entry.startable().expect("one of ours");
    let Planned::Elsewhere(approval) = plan_restart(w.svc(), at, Asked::ByName).expect("plans")
    else {
        panic!("runs elsewhere");
    };
    let restarted = restart(w.svc(), approval.proceed()).expect("restarts");
    assert_eq!(restarted.end, End::Started);
    launches(&w, "api-3", &folder);

    let own = |name: &str| Some(format!("{:?}", crate::activity::TranscriptRef::new(name)));
    assert_eq!(
        conversations(&w),
        [None, None, own("/t/api-2-1"), own("/t/api-3-2")]
    );
    assert_eq!(w.host.detached(), [], "the kept command isn't replayed");
}

#[test]
fn one_whose_folder_is_gone_is_not_started_again_and_says_why() {
    let w = World::new();
    let folder = outside(&w, "weather");
    let name = session(&started(&w, &folder));
    exits(&w, "weather-2");
    let (before, _) = snapshot(w.svc()).expect("discovers");
    let at = before.entry(&name).expect("listed").1.startable();
    let at = at.expect("its folder is there");
    std::fs::remove_dir(&folder).expect("removes");
    let created = w.host.created.lock().expect("lock").len();
    let why = format!(
        "weather-2 can't be started: its folder {} is gone. Put it back, or start another elsewhere",
        folder.display()
    );
    let agent = "weather-2".parse().expect("parses");
    let refused = attach(w.svc(), &agent, None, None, w.harness());
    assert_eq!(refused.expect_err("gone").to_string(), why);
    let refused = crate::ops::start(w.svc(), &at, w.harness(), None);
    assert_eq!(refused.expect_err("gone since").to_string(), why);
    let (now, _) = snapshot(w.svc()).expect("discovers");
    let (_, entry) = now.entry(&name).expect("listed");
    assert!(matches!(entry.state(), EntryState::Exited(Err(_))));
    assert_eq!(w.host.created.lock().expect("lock").len(), created);
}

#[test]
fn a_restart_whose_folder_went_since_it_was_planned_leaves_the_session_running() {
    let w = World::new();
    let folder = outside(&w, "weather");
    let name = session(&started(&w, &folder));
    let (snapshot, _) = snapshot(w.svc()).expect("discovers");
    let at = snapshot.entry(&name).expect("listed").1.startable();
    let plan = plan_restart(w.svc(), at.expect("ours"), Asked::ByName).expect("plans");
    let go = plan.elsewhere().expect("elsewhere").proceed();
    std::fs::remove_dir(&folder).expect("removes");
    assert!(matches!(restart(w.svc(), go), Err(Error::Stuck { .. })));
    assert_eq!(w.host.killed(), []);
}

#[test]
fn a_session_with_no_record_is_not_taken_for_one_of_ours() {
    let w = World::new();
    let cwd = Some(root(&w));
    w.add_session("theirs", SessionStatus::Exited { cwd });
    let (snapshot, _) = snapshot(w.svc()).expect("discovers");
    let (_, entry) = snapshot.entry(&session("theirs")).expect("listed");
    assert_eq!(entry.startable(), Err(Unstartable::NotOurs));
}

#[test]
fn removing_one_takes_all_of_its_own_and_nothing_of_the_others() {
    let w = World::new();
    let folder = root(&w);
    w.agent("fix", Doing::Idle);
    for name in ["api-2", "api-3"] {
        started(&w, &folder);
        launches(&w, name, &folder);
    }
    let target = removable(w.svc(), &session("api-2")).expect("found");
    let plan = plan_removal(w.svc(), target).expect("plans");
    let approved = plan.elsewhere().expect("elsewhere").approve();
    remove(w.svc(), approved.expect("nothing to lose")).expect("removes");

    let others = [session("api-3"), session("fix")];
    let sorted = |mut names: Vec<SessionName>| {
        names.sort();
        names
    };
    let sessions = w.host.sessions().expect("lists").into_iter();
    assert_eq!(sorted(sessions.map(|s| s.name).collect()), others);
    assert_eq!(sorted(w.store.recorded().expect("lists")), others);
    let activities = w.store.activities().expect("reads");
    assert_eq!(sorted(activities.into_keys().collect()), others);
    let scratches = w.store.scratches.lock().expect("lock").clone();
    assert_eq!(scratches, [session("api-3")]);
    assert!(folder.is_dir());
}

#[test]
fn a_command_with_no_name_means_the_agent_running_it_unless_in_anothers_folder() {
    let mut w = World::new();
    let folder = root(&w);
    started(&w, &folder);
    started(&w, &folder);
    let elsewhere = w.existing_worktree("fix");
    w.own = Some(session("api-3"));
    assert_eq!(here_in(&w, &folder).expect("its own"), "api-3");
    let nobodys = outside(&w, "notes");
    assert_eq!(here_in(&w, &nobodys).expect("nobody's"), "api-3");
    assert_eq!(
        here_in(&w, elsewhere.path())
            .expect_err("another's")
            .to_string(),
        "this runs in api-3, but the folder is fix's (pass a name)"
    );
    w.own = None;
    assert_eq!(here_in(&w, elsewhere.path()).expect("a shell"), "fix");
}

#[test]
fn an_agent_that_left_its_folder_is_refused_where_several_others_are() {
    let mut w = World::new();
    started(&w, &root(&w));
    started(&w, &root(&w));
    w.agent("fix", Doing::Idle);
    w.own = Some(session("fix"));
    assert_eq!(
        here_in(&w, &root(&w)).expect_err("others'").to_string(),
        "this runs in fix, but the folder is api-2, api-3's (pass a name)"
    );
}

#[test]
fn an_agent_in_a_main_checkout_with_no_session_is_in_nobodys_folder() {
    let mut w = World::new();
    w.store.list_repo(&w.vcs.root).expect("lists");
    w.agent("fix", Doing::Idle);
    assert_eq!(here_in(&w, &root(&w)).expect("a shell"), "api");
    w.own = Some(session("fix"));
    assert_eq!(here_in(&w, &root(&w)).expect("its own"), "fix");
}

#[test]
fn a_command_with_no_name_is_refused_in_a_folder_with_several() {
    let mut w = World::new();
    let folder = root(&w);
    w.store.list_repo(&w.vcs.root).expect("lists");
    assert_eq!(here_in(&w, &folder).expect("the repo's own"), "api");
    started(&w, &folder);
    assert_eq!(here_in(&w, &folder.join("src")).expect("one"), "api-2");
    started(&w, &folder);
    assert_eq!(
        here_in(&w, &folder).expect_err("two").to_string(),
        "several agents are here: api-2, api-3 (pass a name)"
    );
    w.agent("fix", Doing::Idle);
    let fix = w.layout.scan().expect("scans").remove(0);
    assert_eq!(here_in(&w, fix.path()).expect("alone"), "fix");
    started(&w, fix.path());
    assert!(matches!(
        here_in(&w, fix.path()),
        Err(Error::SeveralHere(_))
    ));
    w.own = Some(session("fix"));
    assert_eq!(here_in(&w, fix.path()).expect("its own"), "fix");
}

#[test]
fn one_in_a_folder_around_a_repo_is_not_in_the_repo() {
    let w = World::new();
    let around = outside(&w, "");
    started(&w, &around);
    assert!(matches!(here_in(&w, &root(&w)), Err(Error::NobodyHere)));
    assert_eq!(here_in(&w, &outside(&w, "x")).expect("around it"), "src-2");
}

#[test]
fn a_caller_whose_session_is_not_running_goes_by_the_folder() {
    let mut w = World::new();
    w.agent("fix", Doing::Idle);
    w.existing_worktree("idle");
    w.agent("gone", Doing::Idle);
    exits(&w, "gone");
    let found = w.layout.scan().expect("scans");
    let fix = found
        .iter()
        .find(|at| at.name().session() == session("fix"));
    let fix = fix.expect("made").path().to_path_buf();
    let nobodys = outside(&w, "x");
    for own in ["idle", "gone"] {
        w.own = Some(session(own));
        assert_eq!(here_in(&w, &fix).expect("another's"), "fix", "{own}");
        assert!(
            matches!(here_in(&w, &nobodys), Err(Error::NobodyHere)),
            "{own}"
        );
    }
}

#[test]
fn an_agent_in_the_very_folder_a_frontend_started_in_contains_it_even_in_a_repo() {
    let w = World::new();
    let module = outside(&w, "lib");
    started(&w, &module);
    w.vcs.not_repos.lock().expect("lock").clear();
    let gitdir = root(&w).join(".git/modules/lib");
    let own = crate::paths::RepoRoot::new(gitdir).expect("absolute");
    let mut others = w.vcs.other_repos.lock().expect("lock");
    others.insert(module.clone(), own.clone());
    others.insert(module.join("src"), own);
    drop(others);
    assert_eq!(contains(&w, &module).as_deref(), Some("lib-2"));
    assert_eq!(contains(&w, &module.join("src")), None);
}

fn contains(w: &World, path: &Path) -> Option<String> {
    let (snapshot, _) = snapshot(w.svc()).expect("discovers");
    let dir = crate::model::StartDir {
        path: path.to_path_buf(),
        repo: w.vcs.repo_of(path).expect("looks"),
    };
    let (_, entry) = snapshot.containing(&dir)?;
    Some(entry.name().to_string())
}

#[test]
fn a_checkouts_own_entry_contains_a_folder_before_a_quick_agent_in_it() {
    let w = World::new();
    let fix = w.existing_worktree("fix");
    started(&w, &root(&w));
    started(&w, fix.path());
    assert_eq!(contains(&w, &root(&w).join("docs")).as_deref(), Some("api"));
    assert_eq!(contains(&w, fix.path()).as_deref(), Some("fix"));
}

#[test]
fn a_quick_agent_around_a_repo_contains_only_folders_in_no_repo() {
    let w = World::new();
    let around = outside(&w, "");
    started(&w, &around);
    assert_eq!(contains(&w, &root(&w)), None);
    let plain = outside(&w, "x");
    assert_eq!(contains(&w, &plain).as_deref(), Some("src-2"));
}

fn entry_of(w: &World, name: &str) -> crate::model::Entry {
    let (snapshot, _) = snapshot(w.svc()).expect("discovers");
    let (_, entry) = snapshot.entry(&session(name)).expect("listed");
    entry.clone()
}

#[test]
fn a_worktrees_own_session_is_never_quick_even_when_git_cant_list_its_repo() {
    let mut w = World::new();
    w.agent("fix", Doing::Idle);
    let fix = w.layout.scan().expect("scans").remove(0);
    *w.vcs.listing_fails.lock().expect("lock") = true;
    let whole = Removable::Worktree(fix.clone());
    let at = entry_of(&w, "fix").startable().expect("ours");
    assert_eq!(at, Startable::worktree(hosted(&fix)));
    for own in [None, Some(session("fix"))] {
        w.own = own;
        let here = here(w.svc(), fix.path()).expect("one is here");
        assert_eq!(here.removable().expect("found"), whole);
    }
}

fn hosted(at: &crate::paths::AgentWorktree) -> crate::model::HostedWorktree {
    let limit = crate::testing::NAME_LIMIT;
    crate::model::HostedWorktree::admit(limit, at.clone()).expect("fits")
}

#[test]
fn the_session_of_a_removed_worktree_is_not_started_again_and_goes_alone() {
    let w = World::new();
    w.agent("fix", Doing::Idle);
    exits(&w, "fix");
    let fix = w.layout.scan().expect("scans").remove(0);
    w.vcs.heads.lock().expect("lock").remove(fix.path());
    for emptied in [true, false] {
        std::fs::remove_dir_all(fix.path()).expect("removes");
        if emptied {
            std::fs::create_dir(fix.path()).expect("leaves the directory");
        }
        let entry = entry_of(&w, "fix");
        assert!(matches!(entry.state(), EntryState::Exited(Err(_))));
        assert!(matches!(entry.removable(), Some(Removable::Session(_))));
    }
}

/// A submodule of the repo at `lib`, whose root git gives as the directory
/// its own git files are in.
fn submodule(w: &World) -> PathBuf {
    nested(w, "lib", root(w).join(".git/modules/lib"))
}

fn nested(w: &World, at: &str, repo: PathBuf) -> PathBuf {
    let folder = root(w).join(at);
    std::fs::create_dir_all(&folder).expect("creates");
    let repo = crate::paths::RepoRoot::new(repo).expect("absolute");
    let mut others = w.vcs.other_repos.lock().expect("lock");
    others.insert(folder.clone(), repo);
    folder
}

#[test]
fn an_agent_in_a_submodule_is_found_from_inside_it() {
    let mut w = World::new();
    let lib = submodule(&w);
    quick(w.svc(), &lib, None, w.harness()).expect("starts");
    let name = w.host.sessions().expect("lists").remove(0).name;
    assert_eq!(here_in(&w, &lib).expect("by its folder"), name.as_str());
    started(&w, &root(&w));
    w.own = Some(name.clone());
    assert_eq!(here_in(&w, &lib).expect("its own"), name.as_str());
}

#[test]
fn a_submodule_or_nested_clone_with_no_agent_is_passed_over_for_the_checkout_around_it() {
    let w = World::new();
    let lib = submodule(&w);
    let clone = nested(&w, "vendor/web", root(&w).join("vendor/web"));
    assert!(matches!(here_in(&w, &lib), Err(Error::NobodyHere)));
    started(&w, &root(&w));
    assert_eq!(here_in(&w, &lib).expect("around it"), "api-2");
    assert_eq!(here_in(&w, &clone).expect("around it"), "api-2");
    assert_eq!(started(&w, &clone), "web-2");
    assert_eq!(here_in(&w, &clone).expect("the innermost"), "web-2");
    assert_eq!(here_in(&w, &lib).expect("around it"), "api-2");
}

#[test]
fn the_callers_own_agent_comes_before_a_nested_checkouts() {
    let mut w = World::new();
    started(&w, &root(&w));
    let clone = nested(&w, "vendor/web", root(&w).join("vendor/web"));
    started(&w, &clone);
    w.own = Some(session("api-2"));
    assert_eq!(here_in(&w, &clone).expect("its own"), "api-2");
}
