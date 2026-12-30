use std::num::NonZeroUsize;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

use super::*;
use crate::activity::{
    Activity, Current, Input, InterruptSignal, Standing, State, Talk, TaskId, ToolId, TranscriptRef,
};
use crate::model::{self, Head, ListedSession, Removable, Running};
use crate::names::PullRequest;
use crate::ports::{
    BranchState, CallSeen, Identity, Launches, LocalBranch, Probe, PullRequestHead, RemoteRef,
    SessionStatus, TranscriptStamp,
};
use crate::several::Several;
use crate::testing::{Doing, World};

/// Looks a few times without waiting between them.
const NOW: Patience = Patience {
    polls: 3,
    every: Duration::ZERO,
};

fn agent(s: &str) -> AgentName {
    s.parse().expect("parses")
}

fn session(s: &str) -> SessionName {
    s.parse().expect("parses")
}

fn prompt(s: &str) -> Prompt {
    s.parse().expect("parses")
}

fn branch(s: &str) -> BranchName {
    s.parse().expect("parses")
}

fn on_branch(s: &str) -> Checkout {
    Checkout::Branch(branch(s))
}

fn head_of(w: &World, repo: &RepoRoot, name: AgentName) -> Head {
    let checkout = model::Checkout::Agent(w.layout.worktree(repo, name));
    w.vcs.head(&checkout).expect("succeeds")
}

fn removable(svc: Services<'_>, name: &SessionName) -> Result<Removable> {
    match to_remove(svc, name)? {
        ToRemove::Agent(target) => Ok(target),
        ToRemove::Record(record) => panic!("only a record: {record:?}"),
    }
}

#[test]
fn checkout_fetches_a_branch_it_doesnt_know_and_refuses_one_it_cant_find() {
    let w = World::new();
    let repo = w.vcs.root.clone();
    w.vcs.deleted.lock().expect("lock").push(branch("pushed"));
    w.vcs.deleted.lock().expect("lock").push(branch("nowhere"));
    w.vcs.on_origin.lock().expect("lock").push(branch("pushed"));
    let name = checkout(w.svc(), &repo, &on_branch("pushed"), None, w.harness()).expect("succeeds");
    assert_eq!(name, agent("pushed"));
    assert_eq!(head_of(&w, &repo, name), Head::Branch(branch("pushed")));
    assert!(matches!(
        checkout(w.svc(), &repo, &on_branch("nowhere"), None, w.harness()),
        Err(Error::BranchNotFound(b)) if b == branch("nowhere")
    ));
}

#[test]
fn checkout_of_an_already_fetched_branch_works_offline() {
    let w = World::new();
    let repo = w.vcs.root.clone();
    w.vcs.deleted.lock().expect("lock").push(branch("pushed"));
    w.vcs.fetched.lock().expect("lock").push(branch("pushed"));
    *w.vcs.offline.lock().expect("lock") = true;
    let name = checkout(w.svc(), &repo, &on_branch("pushed"), None, w.harness())
        .expect("origin/pushed is local");
    assert_eq!(name, agent("pushed"));
}

#[test]
fn checkout_cuts_long_branches_to_a_name_and_refuses_a_name_on_another_branch() {
    let w = World::new();
    let repo = w.vcs.root.clone();
    let long = branch("axel-chargebee-webhook-handler-classes");
    assert_eq!(
        checkout(
            w.svc(),
            &repo,
            &Checkout::Branch(long.clone()),
            None,
            w.harness()
        )
        .expect("succeeds"),
        agent("axel-chargebee")
    );
    assert_eq!(
        checkout(
            w.svc(),
            &repo,
            &Checkout::Branch(long.clone()),
            None,
            w.harness()
        )
        .expect("succeeds"),
        agent("axel-chargebee"),
        "a branch already checked out attaches to its worktree"
    );
    let other = branch("axel-chargebee-refund-flow");
    assert!(matches!(
        checkout(w.svc(), &repo, &Checkout::Branch(other), None, w.harness()),
        Err(Error::NameTaken { name, on: Some(on) }) if name == agent("axel-chargebee") && on == long
    ));
}

fn pull_request(link: &str) -> (Checkout, PullRequest) {
    let target: Checkout = link.parse().expect("parses");
    let Checkout::PullRequest(request) = &target else {
        panic!("a pull request");
    };
    (target.clone(), request.clone())
}

#[test]
fn a_pull_request_from_the_repo_is_checked_out_by_its_branch() {
    let w = World::new();
    let repo = w.vcs.root.clone();
    let (target, request) = pull_request("https://github.com/acme/api/pull/482");
    w.vcs
        .deleted
        .lock()
        .expect("lock")
        .push(branch("feature/x"));
    w.vcs
        .on_origin
        .lock()
        .expect("lock")
        .push(branch("feature/x"));
    w.forge.heads.lock().expect("lock").insert(
        request,
        PullRequestHead {
            branch: branch("feature/x"),
            cross_repository: false,
        },
    );
    let launch = checkout_launch(w.svc(), &repo, &target, Some(agent("pr-482")), w.harness())
        .expect("succeeds");
    assert_eq!(launch.session, session("pr-482"), "a given name is kept");
    assert_eq!(
        head_of(&w, &repo, agent("pr-482")),
        Head::Branch(branch("feature/x"))
    );
    let (unknown, _) = pull_request("https://github.com/acme/api/pull/1");
    assert!(checkout_launch(w.svc(), &repo, &unknown, None, w.harness()).is_err());
}

#[test]
fn a_pull_request_with_no_name_given_is_named_by_its_number_and_branch() {
    let w = World::new();
    let repo = w.vcs.root.clone();
    let (target, request) = pull_request("https://github.com/acme/api/pull/69181");
    let head = branch("chore/enum-predicates");
    w.vcs.deleted.lock().expect("lock").push(head.clone());
    w.vcs.on_origin.lock().expect("lock").push(head.clone());
    w.forge.heads.lock().expect("lock").insert(
        request,
        PullRequestHead {
            branch: head.clone(),
            cross_repository: false,
        },
    );
    let name = checkout(w.svc(), &repo, &target, None, w.harness()).expect("succeeds");
    assert_eq!(name, agent("pr-69181-chore-enum"));
    assert_eq!(head_of(&w, &repo, name), Head::Branch(head));
}

#[test]
fn a_fork_pull_request_is_fetched_by_its_pull_ref_whatever_origin_calls_its_branch() {
    let w = World::new();
    let repo = w.vcs.root.clone();
    let (target, request) = pull_request("https://github.com/acme/api/pull/7");
    w.vcs.deleted.lock().expect("lock").push(branch("main"));
    w.vcs.fetched.lock().expect("lock").push(branch("main"));
    w.vcs.pull_requests.lock().expect("lock").push(7);
    w.forge.heads.lock().expect("lock").insert(
        request,
        PullRequestHead {
            branch: branch("main"),
            cross_repository: true,
        },
    );
    let launch = checkout_launch(w.svc(), &repo, &target, None, w.harness()).expect("succeeds");
    assert_eq!(launch.session, session("pr-7-main"));
    assert_eq!(
        head_of(&w, &repo, agent("pr-7-main")),
        Head::Branch(branch("pr/7")),
        "origin's main is the base repo's, not the fork's"
    );
    assert_eq!(
        *w.vcs.fetched.lock().expect("lock"),
        [branch("main"), branch("pr/7")]
    );
}

#[test]
fn a_branch_checked_out_by_another_repos_agent_is_not_this_repos() {
    let w = World::new();
    let other = RepoRoot::new(w.layout.root().join("../src/web")).expect("absolute");
    let wt = w.layout.worktree(&other, agent("develop"));
    w.vcs
        .add_worktree(
            &other,
            &wt,
            &WorktreeStart::Branch(LocalBranch::found(branch("develop"))),
        )
        .expect("succeeds");
    w.vcs
        .other_repos
        .lock()
        .expect("lock")
        .insert(wt.path().to_path_buf(), other);
    let result = checkout(
        w.svc(),
        &w.vcs.root,
        &on_branch("develop"),
        None,
        w.harness(),
    );
    assert!(
        matches!(result, Err(Error::NameTaken { .. })),
        "web's develop is not api's develop: {result:?}"
    );
}

#[test]
fn new_agents_get_a_worktree_a_record_and_a_bootstrap_for_launch() {
    let w = World::new();
    let repo = w.vcs.root.clone();
    let launch = attach(
        w.svc(),
        &agent("fix"),
        Some(&prompt("fix ci")),
        Some(&repo),
        w.harness(),
    )
    .expect("succeeds");
    assert_eq!(launch.delivery, Delivery::AtLaunch);
    assert!(
        w.layout
            .worktree(&repo, agent("fix"))
            .path()
            .join(".git")
            .exists()
    );
    let record = w
        .store
        .record(&session("fix"))
        .expect("succeeds")
        .expect("succeeds");
    assert!(
        record
            .pending()
            .expect("succeeds")
            .prompt
            .as_str()
            .ends_with("fix ci")
    );
    let created = w.host.created.lock().expect("lock");
    assert_eq!(created[0].pane.args(), ["exec", "fix"]);
}

/// The prompt the last session's `agent exec` would read as it starts.
fn launched_with(w: &World) -> Option<String> {
    let created = w.host.created.lock().expect("lock");
    let record = created.last().expect("a session").record.clone();
    pending_text(&record.expect("a record stored before the session is created"))
}

fn stored(w: &World) -> AgentRecord {
    w.store
        .record(&session("fix"))
        .expect("succeeds")
        .expect("recorded")
}

fn pending_text(record: &AgentRecord) -> Option<String> {
    record.pending().map(|p| p.prompt.as_str().to_owned())
}

fn start_fix(w: &World, at: &Startable, task: Option<&str>) -> Result<Launch> {
    start(w.svc(), at, w.harness(), task.map(prompt))
}

/// What `agent exec` would replace itself with.
fn exec_spec(svc: Services<'_>, name: &SessionName, workdir: &Path) -> Result<LaunchSpec> {
    exec(svc, name, workdir, Ok)
}

/// Where the agent `fix` was started, or `/x` when it never was.
fn works_in(w: &World) -> PathBuf {
    let record = w.store.record(&session("fix")).expect("reads");
    let home = record.and_then(|record| record.home().map(Path::to_path_buf));
    home.unwrap_or_else(|| "/x".into())
}

fn create_fails(w: &World, fails: bool) {
    *w.host.create_fails.lock().expect("lock") = fails;
}

#[test]
fn an_agents_record_is_stored_before_the_session_that_reads_it_is_created() {
    let w = World::new();
    let repo = w.vcs.root.clone();
    attach(
        w.svc(),
        &agent("fix"),
        Some(&prompt("go")),
        Some(&repo),
        w.harness(),
    )
    .expect("succeeds");
    assert!(launched_with(&w).expect("a prompt").ends_with("go"));
}

#[test]
fn an_exited_agent_started_again_with_a_prompt_launches_with_that_one() {
    let w = World::new();
    let at = w.exited("fix");
    start_fix(&w, &at, Some("first")).expect("starts");
    kill_fix(&w);
    start_fix(&w, &at, Some("second")).expect("starts");
    assert_eq!(launched_with(&w).as_deref(), Some("second"));
}

#[test]
fn a_failed_start_keeps_the_record_and_its_prompt_is_not_sent_by_a_later_one() {
    let w = World::new();
    let at = w.exited("fix");
    w.store.records.lock().expect("lock").clear();
    create_fails(&w, true);
    assert!(matches!(
        start_fix(&w, &at, Some("go")),
        Err(Error::Host(_))
    ));
    assert_eq!(pending_text(&stored(&w)), None);
    create_fails(&w, false);
    start_fix(&w, &at, None).expect("starts");
    assert_eq!(launched_with(&w), None);
}

fn create_fix(w: &World, task: Option<&str>) -> Result<Launch> {
    let repo = w.vcs.root.clone();
    attach(
        w.svc(),
        &agent("fix"),
        task.map(prompt).as_ref(),
        Some(&repo),
        w.harness(),
    )
}

#[test]
fn a_repo_with_no_commits_is_said_before_anything_is_made() {
    let w = World::new();
    *w.vcs.unborn.lock().expect("lock") = true;
    let refused = create_fix(&w, None);
    assert!(
        matches!(&refused, Err(Error::NoCommits(repo)) if *repo == w.vcs.root),
        "{refused:?}"
    );
    let created = create(w.svc(), &agent("fix"), &w.vcs.root, None, w.harness());
    assert!(matches!(created, Err(Error::NoCommits(_))));
    assert!(w.vcs.heads.lock().expect("lock").is_empty());
    assert!(w.store.records.lock().expect("lock").is_empty());
    assert_eq!(w.store.repos().expect("reads"), []);
}

#[test]
fn a_new_worktrees_intro_goes_before_every_prompt_until_the_agent_has_seen_it() {
    let w = World::new();
    create_fix(&w, Some("first")).expect("creates");
    kill_fix(&w);
    create_fix(&w, Some("second")).expect("starts");
    let sent = launched_with(&w).expect("a prompt");
    assert!(sent.contains("git checkout -b"), "{sent}");
    assert!(sent.ends_with("second"), "{sent}");
    assert!(!sent.contains("first"), "{sent}");

    w.harnesses.0.active.store(true, Ordering::SeqCst);
    kill_fix(&w);
    create_fix(&w, Some("third")).expect("starts");
    assert_eq!(launched_with(&w).as_deref(), Some("third"));
}

#[test]
fn a_first_start_whose_session_cant_be_created_leaves_only_the_intro_pending() {
    let w = World::new();
    create_fails(&w, true);
    assert!(create_fix(&w, Some("withdrawn")).is_err());
    let left = stored(&w).pending().cloned().expect("the intro");
    assert!(left.prompt.as_str().contains("git checkout -b"));
    assert!(!left.has_a_task(), "{left:?}");
    create_fails(&w, false);
    let launch = create_fix(&w, None).expect("starts");
    assert_eq!(launched_with(&w).as_deref(), Some(left.prompt.as_str()));
    assert_eq!(launch.delivery, Delivery::None);
}

#[test]
fn a_failed_start_puts_back_the_prompt_that_was_pending_before_it() {
    let w = World::new();
    let at = w.exited("fix");
    start_fix(&w, &at, Some("first")).expect("starts");
    let before = stored(&w);
    create_fails(&w, true);
    assert!(start_fix(&w, &at, Some("second")).is_err());
    assert_eq!(stored(&w), before);
    assert_eq!(pending_text(&before).as_deref(), Some("first"));
}

fn overtaken_by(w: &World, prompt_text: &str) -> AgentRecord {
    let theirs = stored(w).relaunched(Some(prompt(prompt_text)));
    *w.store.overtaking.lock().expect("lock") = Some(theirs.clone());
    theirs
}

#[test]
fn a_start_that_read_the_record_before_another_replaced_it_is_refused_and_changes_nothing() {
    let w = World::new();
    let at = w.exited("fix");
    let activity = w.store.activity(&session("fix")).expect("reads");
    let steps = w.journal().steps();
    let winners = overtaken_by(&w, "winner");
    let loser = start_fix(&w, &at, Some("loser"));
    assert!(matches!(
        loser,
        Err(Error::ChangedWhileStarting(name)) if name == session("fix")
    ));
    assert_eq!(stored(&w), winners);
    assert_eq!(w.store.activity(&session("fix")).expect("reads"), activity);
    assert_eq!(w.journal().steps(), steps);
}

#[test]
fn a_start_that_cannot_mark_its_launch_withdraws_its_prompt_and_creates_nothing() {
    let w = World::new();
    let at = w.exited("fix");
    let before = stored(&w);
    *w.store.report_fails.lock().expect("lock") = true;
    assert!(matches!(
        start_fix(&w, &at, Some("go")),
        Err(Error::Store(StoreError::Io { .. }))
    ));
    assert_eq!(stored(&w), before.at_home(at.cwd()));
    assert!(w.host.created.lock().expect("lock").is_empty());
}

#[test]
fn a_launch_leaves_a_record_replaced_before_it_could_acknowledge_the_prompt() {
    let w = World::new();
    w.records("fix");
    let pending = stored(&w).relaunched(Some(prompt("seen")));
    w.store
        .records
        .lock()
        .expect("lock")
        .insert(session("fix"), pending);
    w.harnesses.0.active.store(true, Ordering::SeqCst);
    overtaken_by(&w, "winner");
    let spec = exec_spec(w.svc(), &session("fix"), &works_in(&w)).expect("launches");
    assert!(spec.arguments().is_empty(), "{spec:?}");
    assert_eq!(pending_text(&stored(&w)).as_deref(), Some("winner"));
    assert_eq!(
        *stored(&w).launches(),
        Launches::Into(TranscriptRef::new("/t/fix-1"))
    );
}

fn launched_in(w: &World) -> Vec<OwnConversation> {
    w.harnesses.0.launched_in.lock().expect("lock").clone()
}

fn last_in(at: &str) -> OwnConversation {
    let at = TranscriptRef::new(at);
    let talk = Talk::Unspoken;
    crate::testing::last_in(Current { at, talk }, [])
}

fn exec_fix(w: &World) {
    exec_spec(w.svc(), &session("fix"), &works_in(w)).expect("launches");
}

#[test]
fn an_agent_is_launched_into_a_new_conversation_once_and_then_into_the_one_it_was_given() {
    let w = World::new();
    create_fix(&w, None).expect("starts");
    exec_fix(&w);
    exec_fix(&w);
    assert_eq!(
        launched_in(&w),
        [OwnConversation::NotYet, last_in("/t/fix-1")]
    );
}

#[test]
fn an_agent_whose_activity_is_lost_is_launched_into_the_conversation_it_was_given() {
    let w = World::new();
    create_fix(&w, None).expect("starts");
    exec_fix(&w);
    w.store.activities.lock().expect("lock").clear();
    exec_fix(&w);
    assert_eq!(launched_in(&w)[1], last_in("/t/fix-1"));
}

#[test]
fn an_agent_is_not_started_unless_the_conversation_it_opens_is_stored() {
    let w = World::new();
    create_fix(&w, None).expect("starts");
    w.store.records.lock().expect("lock").clear();
    let refused = exec_spec(w.svc(), &session("fix"), &works_in(&w));
    assert!(matches!(refused, Err(Error::NoRecord(_))), "{refused:?}");
}

/// An agent launched and removed, and then one of its name created.
fn made_again(w: &World, before: impl FnOnce()) {
    create_fix(w, None).expect("starts");
    exec_fix(w);
    remove(w.svc(), approved_removal(w, "fix")).expect("removes");
    before();
    create_fix(w, None).expect("starts");
    exec_fix(w);
}

fn ends_late_in_another_conversation(w: &World) {
    let ended = Reported::main(MainEvent::Ended).at_transcript(Some(transcript()));
    w.store.report(&session("fix"), ended).expect("reports");
}

#[test]
fn a_removed_agent_ending_before_the_next_of_its_name_reports_does_not_move_it() {
    let w = World::new();
    made_again(&w, || {});
    ends_late_in_another_conversation(&w);
    exec_fix(&w);
    assert_eq!(launched_in(&w)[2], last_in("/t/fix-2"));
}

#[test]
fn a_first_launch_drops_what_a_removed_agent_of_its_name_reported_late() {
    let w = World::new();
    made_again(&w, || ends_late_in_another_conversation(&w));
    exec_fix(&w);
    assert_eq!(
        launched_in(&w)[1..],
        [OwnConversation::NotYet, last_in("/t/fix-2")]
    );
}

#[test]
fn a_first_launch_that_cannot_report_its_conversation_fails_and_the_next_starts_new() {
    let w = World::new();
    create_fix(&w, None).expect("starts");
    exec_fix(&w);
    remove(w.svc(), approved_removal(&w, "fix")).expect("removes");
    create_fix(&w, None).expect("starts");
    ends_late_in_another_conversation(&w);
    *w.store.report_fails.lock().expect("lock") = true;
    let unreported = exec_spec(w.svc(), &session("fix"), &works_in(&w));
    *w.store.report_fails.lock().expect("lock") = false;
    exec_fix(&w);
    assert_eq!(launched_in(&w).last(), Some(&OwnConversation::NotYet));
    assert!(
        matches!(unreported, Err(Error::Store(StoreError::Io { .. }))),
        "{unreported:?}"
    );
}

#[test]
fn a_failed_start_takes_its_prompt_back_from_a_record_its_launch_rewrote() {
    let w = World::new();
    let at = w.exited("fix");
    let settled = settle(w.svc(), at.clone()).expect("settles");
    let recorded =
        Recorded::store(w.svc(), &settled, w.harness(), Some(prompt("go"))).expect("stores");
    exec_fix(&w);
    let rewritten = stored(&w);
    create_fails(&w, true);
    assert!(recorded.create().is_err());
    assert_eq!(pending_text(&stored(&w)), None);
    assert_eq!(stored(&w).launches(), rewritten.launches());
    assert!(matches!(rewritten.launches(), Launches::Into(_)));
}

#[test]
fn an_agent_whose_conversation_was_never_recorded_is_told_which_are_the_others() {
    let w = World::new();
    let old = r#"{"harness":"fake","pending":null}"#;
    let old: AgentRecord = serde_json::from_str(old).expect("an older binary's record");
    let stored_as = |name: &str| {
        let mut records = w.store.records.lock().expect("lock");
        records.insert(session(name), old.clone());
    };
    stored_as("fix");
    for at in ["/t/first", "/t/second"] {
        let started =
            Reported::main(MainEvent::Started).at_transcript(Some(TranscriptRef::new(at)));
        w.store.report(&session("other"), started).expect("reports");
    }
    stored_as("silent");
    exec_spec(w.svc(), &session("silent"), Path::new("/x")).expect("launches");
    w.store
        .activities
        .lock()
        .expect("lock")
        .remove(&session("silent"));
    exec_fix(&w);
    let others = ["/t/first", "/t/second", "/t/silent-1"].map(TranscriptRef::new);
    assert_eq!(launched_in(&w)[1], crate::testing::unrecorded(others));
}

#[test]
fn a_failed_start_leaves_a_record_that_changed_after_it_was_stored() {
    let w = World::new();
    let at = w.exited("fix");
    let settled = settle(w.svc(), at.clone()).expect("settles");
    let recorded =
        Recorded::store(w.svc(), &settled, w.harness(), Some(prompt("loser"))).expect("stores");
    start_fix(&w, &at, Some("winner")).expect("starts");
    let winners = stored(&w);
    create_fails(&w, true);
    assert!(recorded.create().is_err());
    assert_eq!(stored(&w), winners);
}

#[test]
fn pending_prompts_are_resent_until_the_agent_shows_activity() {
    let w = World::new();
    let repo = w.vcs.root.clone();
    attach(
        w.svc(),
        &agent("fix"),
        Some(&prompt("go")),
        Some(&repo),
        w.harness(),
    )
    .expect("succeeds");
    let crashed = exec_spec(w.svc(), &session("fix"), &works_in(&w)).expect("succeeds");
    let retried = exec_spec(w.svc(), &session("fix"), &works_in(&w)).expect("succeeds");
    assert_eq!(crashed.arguments().len(), 1);
    assert_eq!(
        retried.arguments().len(),
        1,
        "no activity yet, so the prompt is sent again"
    );

    w.harnesses.0.active.store(true, Ordering::SeqCst);
    let resurrected = exec_spec(w.svc(), &session("fix"), &works_in(&w)).expect("succeeds");
    assert_eq!(resurrected.arguments(), &[] as &[std::ffi::OsString]);
    assert!(
        w.store
            .record(&session("fix"))
            .expect("succeeds")
            .expect("succeeds")
            .pending()
            .is_none()
    );
}

#[test]
fn restarting_without_a_prompt_keeps_the_undelivered_first_prompt() {
    let w = World::new();
    let repo = w.vcs.root.clone();
    attach(
        w.svc(),
        &agent("fix"),
        Some(&prompt("go")),
        Some(&repo),
        w.harness(),
    )
    .expect("succeeds");
    let before = w
        .store
        .record(&session("fix"))
        .expect("succeeds")
        .expect("recorded");
    w.add_session("fix", SessionStatus::Exited { cwd: None });
    attach(w.svc(), &agent("fix"), None, None, w.harness()).expect("succeeds");
    let after = w
        .store
        .record(&session("fix"))
        .expect("succeeds")
        .expect("recorded");
    assert_eq!(after.pending(), before.pending());
    assert!(after.pending().is_some());
    let spec = exec_spec(w.svc(), &session("fix"), &works_in(&w)).expect("succeeds");
    assert_eq!(spec.arguments().len(), 1);
}

#[test]
fn restarting_with_a_prompt_replaces_the_pending_one() {
    let w = World::new();
    let repo = w.vcs.root.clone();
    attach(
        w.svc(),
        &agent("fix"),
        Some(&prompt("first")),
        Some(&repo),
        w.harness(),
    )
    .expect("succeeds");
    kill_fix(&w);
    attach(
        w.svc(),
        &agent("fix"),
        Some(&prompt("second")),
        None,
        w.harness(),
    )
    .expect("succeeds");
    let record = w
        .store
        .record(&session("fix"))
        .expect("succeeds")
        .expect("recorded");
    assert!(
        record
            .pending()
            .expect("pending")
            .prompt
            .as_str()
            .ends_with("second")
    );
}

#[test]
fn restarts_keep_the_agents_recorded_harness() {
    let w = World::new();
    let wt = w.existing_worktree("fix");
    let record = AgentRecord::new("codex".parse().expect("parses"), None);
    w.store
        .records
        .lock()
        .expect("lock")
        .insert(session("fix"), record);
    let result = start(
        w.svc(),
        &HostedWorktree::admit(crate::testing::NAME_LIMIT, wt.clone())
            .expect("admitted")
            .into(),
        w.harness(),
        None,
    );
    assert!(matches!(result, Err(Error::UnknownHarness(id)) if id.to_string() == "codex"));
}

#[test]
fn exited_agents_restart_through_agent_with_the_prompt_passed_at_launch() {
    let w = World::new();
    w.existing_worktree("fix");
    w.add_session("fix", SessionStatus::Exited { cwd: None });
    let launch = attach(
        w.svc(),
        &agent("fix"),
        Some(&prompt("hi")),
        None,
        w.harness(),
    )
    .expect("succeeds");
    assert_eq!(launch.delivery, Delivery::AtLaunch);
    assert_eq!(
        w.host.created.lock().expect("lock").len(),
        1,
        "a fresh session, not the recorded command"
    );
    assert!(w.host.written.lock().expect("lock").is_empty());
}

#[test]
fn prompts_for_live_sessions_are_typed_in_with_the_harness_encoding() {
    let w = World::new();
    w.existing_worktree("fix");
    w.add_session("fix", SessionStatus::Live { cwd: None });
    working_agent(&w, "fix");
    let launch = attach(
        w.svc(),
        &agent("fix"),
        Some(&prompt("hi")),
        None,
        w.harness(),
    )
    .expect("succeeds");
    assert_eq!(launch.delivery, Delivery::Injected);
    assert_eq!(w.host.written.lock().expect("lock")[0].1, b"hi\r");
}

fn live_fix(w: &World) {
    w.existing_worktree("fix");
    w.add_session("fix", SessionStatus::Live { cwd: None });
}

fn ask_in_fix(w: &World) {
    let asking = Activity::next(
        Some(working_agent(w, "fix")),
        Reported::main(MainEvent::Common(crate::activity::Common::Asked {
            question: "Bash: ls".into(),
            about: crate::activity::About::Unknown,
        })),
        SystemTime::UNIX_EPOCH,
    );
    w.store
        .activities
        .lock()
        .expect("lock")
        .insert(session("fix"), asking);
}

fn nothing_typed(w: &World) -> bool {
    w.host.written.lock().expect("lock").is_empty()
}

#[test]
fn a_prompt_for_an_agent_that_is_asking_is_refused_and_nothing_is_typed() {
    let w = World::new();
    live_fix(&w);
    ask_in_fix(&w);
    let result = attach(
        w.svc(),
        &agent("fix"),
        Some(&prompt("hi")),
        None,
        w.harness(),
    );
    let Err(
        error @ Error::Held {
            hold: Hold::Asking, ..
        },
    ) = result
    else {
        panic!("{result:?}");
    };
    assert_eq!(
        error.to_string(),
        "nothing sent: fix is asking · attach to answer"
    );
    assert!(nothing_typed(&w));
}

#[test]
fn a_prompt_to_a_vanished_worktree_is_refused_before_the_worktree_is_made() {
    let w = World::new();
    let gone = w.layout.worktree(&w.vcs.root, agent("fix"));
    w.add_session(
        "fix",
        SessionStatus::Live {
            cwd: Some(gone.path().to_path_buf()),
        },
    );
    ask_in_fix(&w);
    let repo = w.vcs.root.clone();
    let result = attach(
        w.svc(),
        &agent("fix"),
        Some(&prompt("hi")),
        Some(&repo),
        w.harness(),
    );
    assert!(matches!(result, Err(Error::Held { .. })), "{result:?}");
    assert_eq!(
        w.layout.scan().expect("succeeds"),
        [],
        "no worktree was made"
    );
    assert!(nothing_typed(&w));
}

#[test]
fn a_session_with_no_activity_record_is_typed_into() {
    let w = World::new();
    live_fix(&w);
    inject(w.svc(), &session("fix"), Injection::Message(&prompt("hi"))).expect("types");
    assert_eq!(w.host.written.lock().expect("lock")[0].1, b"hi\r");
}

#[test]
fn an_image_paste_types_the_harness_key_not_text() {
    let w = World::new();
    live_fix(&w);
    inject(w.svc(), &session("fix"), Injection::ImagePaste).expect("types");
    assert_eq!(w.host.written.lock().expect("lock")[0].1, b"<image>");
}

#[test]
fn an_image_paste_into_a_harness_without_one_says_so_and_types_nothing() {
    let w = World::new();
    live_fix(&w);
    w.harnesses.0.no_image_paste.store(true, Ordering::SeqCst);
    let result = inject(w.svc(), &session("fix"), Injection::ImagePaste);
    assert!(matches!(result, Err(Error::NoImagePaste(_))), "{result:?}");
    assert!(nothing_typed(&w));
}

#[test]
fn an_image_paste_is_held_like_a_message() {
    let w = World::new();
    live_fix(&w);
    let launched = Activity::next(
        None,
        Reported::main(MainEvent::Launched(Launched::Marked)),
        SystemTime::now(),
    );
    w.store
        .activities
        .lock()
        .expect("lock")
        .insert(session("fix"), launched);
    let result = inject(w.svc(), &session("fix"), Injection::ImagePaste);
    assert!(matches!(result, Err(Error::Held { .. })), "{result:?}");
    assert!(nothing_typed(&w));
}

#[test]
fn a_launched_session_that_has_not_reported_is_booting() {
    let w = World::new();
    live_fix(&w);
    let launched = Activity::next(
        None,
        Reported::main(MainEvent::Launched(Launched::Marked)),
        SystemTime::now(),
    );
    w.store
        .activities
        .lock()
        .expect("lock")
        .insert(session("fix"), launched);
    let result = inject(w.svc(), &session("fix"), Injection::Message(&prompt("hi")));
    assert!(matches!(
        result,
        Err(Error::Held {
            hold: Hold::Booting,
            ..
        })
    ));
    assert!(nothing_typed(&w));
}

#[test]
fn exited_repo_sessions_resurrect_instead_of_creating_worktrees() {
    let w = World::new();
    w.add_session("api", SessionStatus::Exited { cwd: None });
    let repo = w.vcs.root.clone();
    let launch = attach(w.svc(), &agent("api"), None, Some(&repo), w.harness()).expect("succeeds");
    assert_eq!(launch.spec.program(), "attach");
    assert_eq!(w.layout.scan().expect("succeeds"), []);
}

#[test]
fn vanished_worktrees_are_only_recreated_from_their_own_repo() {
    let w = World::new();
    w.add_session(
        "fix",
        SessionStatus::Live {
            cwd: Some(w.layout.root().join("web/fix")),
        },
    );
    let repo = w.vcs.root.clone();
    let result = attach(w.svc(), &agent("fix"), None, Some(&repo), w.harness());
    assert!(matches!(result, Err(Error::WorktreeGone { .. })));
}

#[test]
fn sessions_sitting_in_another_agents_worktree_just_attach() {
    let w = World::new();
    w.existing_worktree("other");
    w.add_session(
        "fix",
        SessionStatus::Live {
            cwd: Some(w.layout.root().join("api/other/src")),
        },
    );
    let launch = attach(w.svc(), &agent("fix"), None, None, w.harness()).expect("succeeds");
    assert_eq!(launch.spec.program(), "attach");
}

#[test]
fn removal_refuses_unmerged_work_unless_forced() {
    let w = World::new();
    let wt = w.existing_worktree("fix");
    w.vcs.set_head(wt.path(), Head::Branch(branch("fix")));
    w.vcs.set_created(wt.path(), &[branch("fix")]);
    w.vcs.set_state(
        &branch("fix"),
        BranchState::Unmerged {
            ahead: NonZeroUsize::new(2).expect("succeeds"),
        },
    );
    let plan = plan_removal(
        w.svc(),
        removable(w.svc(), &session("fix")).expect("succeeds"),
    )
    .expect("succeeds")
    .elsewhere()
    .expect("succeeds");
    let plan = plan.approve().expect_err("fails");
    assert!(wt.path().exists());
    let removed = remove(w.svc(), plan.force()).expect("succeeds");
    assert!(
        matches!(removed, Removed::Agent { ref warnings, ref branches, .. } if warnings.is_empty() && *branches == [branch("fix")])
    );
    assert!(!wt.path().exists());
    assert_eq!(*w.vcs.deleted.lock().expect("lock"), [branch("fix")]);
}

#[test]
fn a_refused_removal_leaves_the_session_running() {
    let w = World::new();
    let wt = w.existing_worktree("fix");
    w.vcs.set_head(wt.path(), Head::Branch(branch("fix")));
    w.vcs.set_created(wt.path(), &[branch("fix")]);
    let cwd = Some(wt.path().to_path_buf());
    w.add_session("fix", SessionStatus::Live { cwd });
    let approved = plan_removal(
        w.svc(),
        removable(w.svc(), &session("fix")).expect("succeeds"),
    )
    .expect("succeeds")
    .elsewhere()
    .expect("succeeds")
    .approve()
    .expect("succeeds");
    w.vcs.set_state(
        &branch("fix"),
        BranchState::Unmerged {
            ahead: NonZeroUsize::new(1).expect("succeeds"),
        },
    );
    assert!(matches!(remove(w.svc(), approved), Err(Error::Hazards(_))));
    assert!(wt.path().exists());
    assert!(w.host.deleted.lock().expect("lock").is_empty());
}

#[test]
fn uncommitted_files_and_detached_commits_block_removal() {
    let w = World::new();
    let wt = w.existing_worktree("fix");
    w.vcs
        .dirty
        .lock()
        .expect("succeeds")
        .insert(wt.path().to_path_buf(), 3);
    w.vcs
        .detached_commits
        .lock()
        .expect("succeeds")
        .insert(wt.path().to_path_buf(), 1);
    let plan = plan_removal(
        w.svc(),
        removable(w.svc(), &session("fix")).expect("succeeds"),
    )
    .expect("succeeds")
    .elsewhere()
    .expect("succeeds");
    assert!(matches!(
        plan.hazards()[..],
        [Hazard::Uncommitted { .. }, Hazard::Detached { .. }]
    ));
    assert!(plan.approve().is_err());
}

#[test]
fn forced_removal_still_refuses_after_a_branch_switch() {
    let w = World::new();
    let wt = w.existing_worktree("fix");
    w.vcs.set_head(wt.path(), Head::Branch(branch("fix")));
    w.vcs.set_created(wt.path(), &[branch("fix")]);
    w.vcs.set_state(
        &branch("fix"),
        BranchState::Unmerged {
            ahead: NonZeroUsize::new(1).expect("succeeds"),
        },
    );
    let forced = plan_removal(
        w.svc(),
        removable(w.svc(), &session("fix")).expect("succeeds"),
    )
    .expect("succeeds")
    .elsewhere()
    .expect("succeeds")
    .approve()
    .expect_err("fails")
    .force();
    w.vcs.set_head(wt.path(), Head::Branch(branch("other")));
    assert!(matches!(remove(w.svc(), forced), Err(Error::Changed(_))));
    assert!(w.vcs.deleted.lock().expect("lock").is_empty());
}

#[test]
fn a_removal_of_the_callers_own_session_cant_be_approved() {
    let mut w = World::new();
    w.own = Some(session("fix"));
    w.agent("fix", Doing::Idle);
    let planned = plan_removal(
        w.svc(),
        removable(w.svc(), &session("fix")).expect("succeeds"),
    )
    .expect("succeeds");
    assert!(matches!(planned, Planned::Own(ref own) if own.name() == session("fix")));
    assert!(matches!(planned.elsewhere(), Err(Error::OwnSession(_))));
}

#[test]
fn a_main_entry_never_removes_a_same_named_worktree() {
    let w = World::new();
    w.existing_worktree("api");
    w.add_session(
        "api",
        SessionStatus::Live {
            cwd: Some(w.vcs.root.path().into()),
        },
    );
    let main = ListedSession {
        name: session("api"),
        cwd: Some(w.vcs.root.path().into()),
        identity: Identity::Unidentified,
    };
    let plan = plan_removal(w.svc(), Removable::Session(main))
        .expect("succeeds")
        .elsewhere()
        .expect("succeeds");
    assert_eq!(
        plan.deletes(),
        Deletes::Session {
            scratch: &crate::tenancy::ScratchFate::Missing
        }
    );
}

#[test]
fn removal_notices_a_branch_switch() {
    let w = World::new();
    let wt = w.existing_worktree("fix");
    let approved = plan_removal(
        w.svc(),
        removable(w.svc(), &session("fix")).expect("succeeds"),
    )
    .expect("succeeds")
    .elsewhere()
    .expect("succeeds")
    .approve()
    .expect("succeeds");
    w.vcs.set_head(wt.path(), Head::Branch(branch("new-work")));
    assert!(matches!(remove(w.svc(), approved), Err(Error::Changed(_))));
}

fn planned_removal(w: &World, name: &str) -> RemovalPlan {
    plan_removal(
        w.svc(),
        removable(w.svc(), &session(name)).expect("succeeds"),
    )
    .expect("succeeds")
    .elsewhere()
    .expect("succeeds")
}

fn doomed(plan: &RemovalPlan) -> Vec<(BranchName, Option<BranchLoss>)> {
    match plan.deletes() {
        Deletes::Agent { branches, .. } => branches
            .into_iter()
            .flat_map(Several::iter)
            .map(|b| (b.name().clone(), b.loss()))
            .collect(),
        Deletes::Session { .. } | Deletes::Folder { .. } => Vec::new(),
    }
}

fn ahead(n: usize) -> NonZeroUsize {
    NonZeroUsize::new(n).expect("not zero")
}

#[test]
fn every_branch_the_agent_created_is_planned_with_its_own_loss_and_forcing_deletes_them_all() {
    let w = World::new();
    let wt = w.existing_worktree("fix");
    w.vcs.set_head(wt.path(), Head::Branch(branch("fix")));
    w.vcs.set_created(
        wt.path(),
        &[branch("first-try"), branch("fix"), branch("spike")],
    );
    w.vcs.set_state(
        &branch("first-try"),
        BranchState::Unmerged { ahead: ahead(2) },
    );
    w.vcs.set_state(
        &branch("spike"),
        BranchState::UpstreamGone { ahead: ahead(1) },
    );
    let plan = planned_removal(&w, "fix");
    assert_eq!(
        doomed(&plan),
        [
            (
                branch("first-try"),
                Some(BranchLoss::Unmerged { ahead: ahead(2) })
            ),
            (branch("fix"), None),
            (
                branch("spike"),
                Some(BranchLoss::UpstreamGone { ahead: ahead(1) })
            ),
        ]
    );
    assert_eq!(
        plan.hazards(),
        [
            Hazard::Unmerged {
                branch: branch("first-try"),
                ahead: ahead(2)
            },
            Hazard::UpstreamGone {
                branch: branch("spike"),
                ahead: ahead(1)
            },
        ]
    );
    let removed =
        remove(w.svc(), plan.approve().expect_err("loses work").force()).expect("succeeds");
    let all = [branch("first-try"), branch("fix"), branch("spike")];
    assert!(matches!(removed, Removed::Agent { ref branches, .. } if *branches == all));
    assert_eq!(*w.vcs.deleted.lock().expect("lock"), all);
}

#[test]
fn the_trunk_and_a_branch_checked_out_in_another_worktree_are_never_planned() {
    let w = World::new();
    let wt = w.existing_worktree("fix");
    let other = w.existing_worktree("other");
    w.vcs.set_head(wt.path(), Head::Branch(branch("fix")));
    w.vcs.set_head(other.path(), Head::Branch(branch("shared")));
    *w.vcs.trunk.lock().expect("lock") = Some("origin/main".parse::<RemoteRef>().expect("parses"));
    w.vcs.set_created(
        wt.path(),
        &[branch("main"), branch("fix"), branch("shared")],
    );
    let plan = planned_removal(&w, "fix");
    assert_eq!(doomed(&plan), [(branch("fix"), None)]);
    remove(w.svc(), plan.approve().expect("clean")).expect("succeeds");
    assert_eq!(*w.vcs.deleted.lock().expect("lock"), [branch("fix")]);
}

#[test]
fn a_branch_the_agent_only_checked_out_is_kept() {
    let w = World::new();
    let wt = w.existing_worktree("fix");
    w.vcs.set_head(wt.path(), Head::Branch(branch("theirs")));
    w.vcs.set_older(wt.path(), &[branch("theirs")]);
    w.vcs
        .set_state(&branch("theirs"), BranchState::Unmerged { ahead: ahead(3) });
    let plan = planned_removal(&w, "fix");
    assert_eq!(doomed(&plan), Vec::new());
    assert_eq!(plan.hazards(), Vec::new());
    let removed = remove(w.svc(), plan.approve().expect("clean")).expect("succeeds");
    assert!(matches!(removed, Removed::Agent { ref branches, .. } if branches.is_empty()));
    assert!(w.vcs.deleted.lock().expect("lock").is_empty());
}

#[test]
fn the_branch_the_agent_is_on_is_deleted_unless_it_is_proved_older_than_the_worktree() {
    let w = World::new();
    let wt = w.existing_worktree("fix");
    w.vcs.set_head(wt.path(), Head::Branch(branch("fix")));
    w.vcs.set_created(wt.path(), &[branch("abandoned")]);
    w.vcs
        .set_state(&branch("fix"), BranchState::Unmerged { ahead: ahead(1) });
    let plan = planned_removal(&w, "fix");
    let dooms = |plan: &RemovalPlan| match plan.deletes() {
        Deletes::Agent { branches, .. } => branches
            .into_iter()
            .flat_map(Several::iter)
            .map(|b| (b.name().clone(), b.doom()))
            .collect(),
        Deletes::Session { .. } | Deletes::Folder { .. } => Vec::new(),
    };
    assert_eq!(
        dooms(&plan),
        [
            (branch("abandoned"), Doom::Created),
            (branch("fix"), Doom::Head)
        ]
    );
    assert_eq!(
        plan.hazards(),
        [Hazard::Unmerged {
            branch: branch("fix"),
            ahead: ahead(1)
        }]
    );

    w.vcs.set_older(wt.path(), &[branch("fix")]);
    assert_eq!(
        dooms(&planned_removal(&w, "fix")),
        [(branch("abandoned"), Doom::Created)]
    );
}

#[test]
fn a_forced_removal_is_refused_when_the_branches_it_would_delete_changed() {
    let w = World::new();
    let wt = w.existing_worktree("fix");
    let other = w.existing_worktree("other");
    w.vcs.set_head(wt.path(), Head::Branch(branch("fix")));
    w.vcs
        .set_created(wt.path(), &[branch("fix"), branch("old")]);
    w.vcs
        .set_state(&branch("old"), BranchState::Unmerged { ahead: ahead(1) });
    let forced = || {
        planned_removal(&w, "fix")
            .approve()
            .expect_err("loses work")
            .force()
    };

    let gained = forced();
    w.vcs
        .set_created(wt.path(), &[branch("fix"), branch("old"), branch("new")]);
    assert!(matches!(remove(w.svc(), gained), Err(Error::Changed(_))));

    w.vcs
        .set_created(wt.path(), &[branch("fix"), branch("old")]);
    let taken = forced();
    w.vcs.set_head(other.path(), Head::Branch(branch("old")));
    assert!(matches!(remove(w.svc(), taken), Err(Error::Changed(_))));

    assert!(wt.path().exists());
    assert!(w.vcs.deleted.lock().expect("lock").is_empty());
}

#[test]
fn launching_gives_the_harness_a_scratch_directory_as_tmpdir_and_removal_deletes_it() {
    let w = World::new();
    let repo = w.vcs.root.clone();
    attach(w.svc(), &agent("fix"), None, Some(&repo), w.harness()).expect("succeeds");
    let spec = exec_spec(w.svc(), &session("fix"), &works_in(&w)).expect("succeeds");
    let scratch = crate::testing::MemStore::scratch_path(&session("fix"));
    assert_eq!(
        spec.environment(),
        [("TMPDIR".into(), scratch.into_os_string())]
    );
    assert_eq!(*w.store.scratches.lock().expect("lock"), [session("fix")]);
    remove(w.svc(), approved_removal(&w, "fix")).expect("succeeds");
    assert!(w.store.scratches.lock().expect("lock").is_empty());
}

#[test]
fn command_output_is_read_in_the_scratch_directory_only_while_it_exists() {
    let w = World::new();
    let repo = w.vcs.root.clone();
    attach(w.svc(), &agent("fix"), None, Some(&repo), w.harness()).expect("succeeds");
    let task: TaskId = "b1".parse().expect("visible");
    let read = || {
        command_output(w.svc(), &session("fix"), Path::new("/x"), &task).expect("succeeds");
    };
    read();
    exec_spec(w.svc(), &session("fix"), &works_in(&w)).expect("succeeds");
    read();
    remove(w.svc(), approved_removal(&w, "fix")).expect("succeeds");
    read();
    let scratch = crate::testing::MemStore::scratch_path(&session("fix"));
    assert_eq!(
        *w.harnesses.0.outputs_read_in.lock().expect("lock"),
        [None, Some(scratch), None]
    );
    assert!(
        w.store.scratches.lock().expect("lock").is_empty(),
        "reading never makes one"
    );
}

fn approved_removal(w: &World, name: &str) -> Approved {
    plan_removal(
        w.svc(),
        removable(w.svc(), &session(name)).expect("succeeds"),
    )
    .expect("succeeds")
    .elsewhere()
    .expect("succeeds")
    .approve()
    .expect("succeeds")
}

fn pin_in(w: &World, name: &str) {
    w.store.pin(&session(name)).expect("succeeds");
}

fn pins(w: &World) -> Vec<SessionName> {
    w.store.pinned().expect("succeeds")
}

#[test]
fn removing_an_agent_unpins_it() {
    let w = World::new();
    w.existing_worktree("fix");
    w.existing_worktree("other");
    pin_in(&w, "fix");
    pin_in(&w, "other");
    remove(w.svc(), approved_removal(&w, "fix")).expect("succeeds");
    assert_eq!(pins(&w), [session("other")]);
}

#[test]
fn removing_a_session_without_a_worktree_unpins_it() {
    let w = World::new();
    w.add_session(
        "scratch",
        SessionStatus::Live {
            cwd: Some(w.vcs.root.path().into()),
        },
    );
    pin_in(&w, "scratch");
    remove(w.svc(), approved_removal(&w, "scratch")).expect("succeeds");
    assert_eq!(pins(&w), Vec::<SessionName>::new());
}

fn tidy(w: &World, catalogue: &discover::Catalogue) -> Refreshed {
    let refreshed = refresh(w.svc(), catalogue).expect("succeeds");
    unpin_vanished(w.svc(), &refreshed.vanished);
    refreshed
}

fn no_catalogue() -> discover::Catalogue {
    discover::Catalogue::default()
}

#[test]
fn a_pin_for_an_agent_deleted_outside_agent_is_dropped_and_pruned_even_with_a_record() {
    let w = World::new();
    w.existing_worktree("fix");
    w.store.records.lock().expect("lock").insert(
        session("by-hand"),
        AgentRecord::new("claude".parse().expect("parses"), None),
    );
    pin_in(&w, "gone");
    pin_in(&w, "by-hand");
    pin_in(&w, "fix");
    let refreshed = tidy(&w, &no_catalogue());
    assert!(refreshed.snapshot.entry(&session("gone")).is_none());
    assert_eq!(
        refreshed
            .snapshot
            .pinned()
            .iter()
            .map(|(_, e)| e.name().clone())
            .collect::<Vec<_>>(),
        [session("fix")]
    );
    assert_eq!(pins(&w), [session("fix")]);
}

#[test]
fn the_plain_snapshot_never_writes_the_store() {
    let w = World::new();
    w.existing_worktree("fix");
    pin_in(&w, "gone");
    snapshot(w.svc()).expect("succeeds");
    assert_eq!(pins(&w), [session("gone")]);
}

#[test]
fn pins_survive_exited_sessions_idle_worktrees_and_repo_sessions_listed_or_not() {
    let w = World::new();
    w.existing_worktree("exited");
    w.existing_worktree("idle");
    w.add_session("exited", SessionStatus::Exited { cwd: None });
    list_repo(w.svc(), w.vcs.root.path()).expect("succeeds");
    for name in ["exited", "idle", "api", "elsewhere"] {
        pin_in(&w, name);
    }
    let catalogue = discover::Catalogue {
        searched: vec![discover::Searched::Repo(
            RepoRoot::new("/src/elsewhere".into()).expect("absolute"),
        )],
        warnings: Vec::new(),
    };
    let all = [
        session("exited"),
        session("idle"),
        session("api"),
        session("elsewhere"),
    ];
    tidy(&w, &catalogue);
    assert_eq!(pins(&w), all);
    unlist_repo(w.svc(), w.vcs.root.path()).expect("succeeds");
    tidy(&w, &catalogue);
    assert_eq!(pins(&w), all);
}

#[test]
fn a_failed_discovery_prunes_no_pins() {
    let w = World::new();
    w.existing_worktree("fix");
    pin_in(&w, "fix");
    pin_in(&w, "gone");
    *w.vcs.listing_fails.lock().expect("lock") = true;
    let refreshed = tidy(&w, &no_catalogue());
    assert!(refreshed.snapshot.is_empty());
    assert!(!refreshed.warnings.is_empty());
    assert_eq!(pins(&w), [session("fix"), session("gone")]);
}

#[test]
fn a_worktree_whose_repo_went_missing_prunes_no_pins() {
    let w = World::new();
    let moved = w.existing_worktree("moved");
    w.existing_worktree("fix");
    pin_in(&w, "gone");
    w.vcs
        .not_repos
        .lock()
        .expect("lock")
        .push(moved.path().to_path_buf());
    tidy(&w, &no_catalogue());
    assert_eq!(pins(&w), [session("gone")]);
}

#[test]
fn a_leftover_worktree_dir_in_a_reachable_repo_doesnt_withhold_pruning() {
    let w = World::new();
    w.existing_worktree("fix");
    let junk = w.existing_worktree("junk");
    std::fs::remove_dir_all(w.vcs.root.path().join(".git/worktrees/junk")).expect("removes");
    w.vcs
        .not_repos
        .lock()
        .expect("lock")
        .push(junk.path().to_path_buf());
    pin_in(&w, "gone");
    let refreshed = tidy(&w, &no_catalogue());
    assert!(refreshed.warnings.is_empty(), "{:?}", refreshed.warnings);
    assert_eq!(pins(&w), Vec::<SessionName>::new());
}

#[test]
fn a_leftover_worktree_dir_whose_repo_is_unreachable_withholds_pruning() {
    let w = World::new();
    w.existing_worktree("fix");
    let moved = w.existing_worktree("moved");
    std::fs::remove_dir_all(w.vcs.root.path().join(".git")).expect("removes");
    w.vcs
        .not_repos
        .lock()
        .expect("lock")
        .push(moved.path().to_path_buf());
    pin_in(&w, "gone");
    let refreshed = tidy(&w, &no_catalogue());
    assert!(
        refreshed
            .warnings
            .iter()
            .any(|warning| matches!(warning, Warning::Orphaned { .. }))
    );
    assert_eq!(pins(&w), [session("gone")]);
}

#[test]
fn a_missing_catalogue_dir_doesnt_withhold_pruning_but_an_unreadable_one_does() {
    let w = World::new();
    w.existing_worktree("fix");
    pin_in(&w, "gone");
    let unreadable = |kind: io::ErrorKind| discover::Catalogue {
        searched: Vec::new(),
        warnings: vec![Warning::Catalogue {
            dir: "/repos".into(),
            error: kind.into(),
        }],
    };
    tidy(&w, &unreadable(io::ErrorKind::PermissionDenied));
    assert_eq!(pins(&w), [session("gone")]);
    tidy(&w, &unreadable(io::ErrorKind::NotFound));
    assert_eq!(pins(&w), Vec::<SessionName>::new());
}

#[test]
fn a_listed_repo_that_isnt_one_any_more_prunes_no_pins() {
    let w = World::new();
    w.existing_worktree("fix");
    let missing = RepoRoot::new("/mnt/drive/repo".into()).expect("absolute");
    w.store.list_repo(&missing).expect("succeeds");
    w.vcs
        .not_repos
        .lock()
        .expect("lock")
        .push(missing.path().to_path_buf());
    pin_in(&w, "gone");
    tidy(&w, &no_catalogue());
    assert_eq!(pins(&w), [session("gone")]);
}

#[test]
fn an_empty_worktrees_root_prunes_no_pins() {
    let w = World::new();
    list_repo(w.svc(), w.vcs.root.path()).expect("succeeds");
    pin_in(&w, "gone");
    tidy(&w, &no_catalogue());
    assert_eq!(pins(&w), [session("gone")]);
}

#[test]
fn pinning_an_unknown_name_is_refused_and_a_known_one_pinned() {
    let w = World::new();
    w.existing_worktree("fix");
    assert!(matches!(
        pin(w.svc(), &session("nope")),
        Err(Error::NotFound(n)) if n == session("nope")
    ));
    assert_eq!(pins(&w), Vec::<SessionName>::new());
    pin(w.svc(), &session("fix")).expect("succeeds");
    assert_eq!(pins(&w), [session("fix")]);
}

#[test]
fn removal_refuses_a_session_started_after_the_plan() {
    let w = World::new();
    let wt = w.existing_worktree("fix");
    let approved = plan_removal(
        w.svc(),
        removable(w.svc(), &session("fix")).expect("succeeds"),
    )
    .expect("succeeds")
    .elsewhere()
    .expect("succeeds")
    .approve()
    .expect("succeeds");
    let cwd = Some(wt.path().to_path_buf());
    w.add_session("fix", SessionStatus::Live { cwd });
    assert!(matches!(remove(w.svc(), approved), Err(Error::Changed(_))));
    assert_eq!(w.journal().steps(), []);
    assert!(wt.path().exists());
}

#[test]
fn sessions_without_worktrees_are_only_deleted() {
    let w = World::new();
    w.add_session(
        "api",
        SessionStatus::Live {
            cwd: Some(w.vcs.root.path().into()),
        },
    );
    let plan = plan_removal(
        w.svc(),
        removable(w.svc(), &session("api")).expect("succeeds"),
    )
    .expect("succeeds")
    .elsewhere()
    .expect("succeeds");
    assert_eq!(
        plan.deletes(),
        Deletes::Session {
            scratch: &crate::tenancy::ScratchFate::Missing
        }
    );
    remove(w.svc(), plan.approve().expect("succeeds")).expect("succeeds");
    assert_eq!(w.host.deleted.lock().expect("lock").len(), 1);
    assert!(w.vcs.deleted.lock().expect("lock").is_empty());
}

#[test]
fn kill_is_resurrectable() {
    let w = World::new();
    w.add_session("fix", SessionStatus::Live { cwd: None });
    kill(w.svc(), &running(&w, "fix").into()).expect("succeeds");
    assert_eq!(
        w.host.sessions.lock().expect("lock")[0].status,
        SessionStatus::Exited { cwd: None }
    );
}

#[test]
fn sweep_never_touches_live_worktrees() {
    let w = World::new();
    let live = w.existing_worktree("live");
    std::fs::write(live.path().join("code.rs"), "fn main() {}").expect("writes");
    let gone = w.layout.worktree(&w.vcs.root, agent("gone"));
    std::fs::create_dir_all(gone.path().join("tmp/cache")).expect("creates");
    std::fs::create_dir_all(w.layout.trash().join("old-1")).expect("creates");

    sweep(&w.layout, &[live.clone(), gone.clone()]).expect("succeeds");
    assert!(live.path().join("code.rs").exists());
    assert!(!gone.path().exists());
    assert!(
        std::fs::read_dir(w.layout.trash())
            .expect("succeeds")
            .next()
            .is_none()
    );
}

#[test]
fn a_listed_repo_shows_with_nothing_running_until_its_forgotten() {
    let world = World::new();
    let svc = world.svc();
    assert!(snapshot(svc).expect("succeeds").0.is_empty());
    let root = world.vcs.root.path().to_path_buf();
    let listed = list_repo(svc, &root.join("src")).expect("succeeds");
    assert_eq!(
        listed,
        Listed {
            repo: world.vcs.root.clone(),
            listing: Listing::Added
        }
    );
    assert_eq!(
        list_repo(svc, &root).expect("succeeds").listing,
        Listing::AlreadyListed
    );
    let (snap, warnings) = snapshot(svc).expect("succeeds");
    assert!(warnings.is_empty(), "{warnings:?}");
    let repo = &snap.repos()[0];
    assert_eq!(
        (
            repo.name().as_deref(),
            repo.entries().len(),
            repo.first().presence()
        ),
        (Some("api"), 1, None)
    );
    assert_eq!(
        unlist_repo(svc, &root).expect("succeeds").unlisting,
        Unlisting::Dropped
    );
    assert_eq!(
        unlist_repo(svc, &root).expect("succeeds").unlisting,
        Unlisting::NotListed
    );
    assert!(snapshot(svc).expect("succeeds").0.is_empty());
}

#[test]
fn a_repo_whose_name_cant_be_a_session_isnt_listed() {
    let world = World::new();
    let svc = world.svc();
    let long = world.vcs.root.path().join("../a-very-long-repository-name");
    std::fs::create_dir_all(&long).expect("creates");
    let long = RepoRoot::new(long).expect("absolute");
    world
        .vcs
        .other_repos
        .lock()
        .expect("succeeds")
        .insert(long.path().to_path_buf(), long.clone());
    assert!(matches!(list_repo(svc, long.path()), Err(Error::Name(_))));
    assert_eq!(world.store.repos().expect("store"), Vec::new());
}

#[test]
fn forgetting_a_listed_path_inside_another_repo_drops_that_path_not_the_repo() {
    let world = World::new();
    let svc = world.svc();
    let inner = RepoRoot::new(world.vcs.root.path().join("vendor/thing")).expect("absolute");
    world.store.list_repo(&world.vcs.root).expect("store");
    world.store.list_repo(&inner).expect("store");
    assert_eq!(
        unlist_repo(svc, inner.path()).expect("succeeds"),
        Unlisted {
            repo: inner,
            unlisting: Unlisting::Dropped
        }
    );
    assert_eq!(
        world.store.repos().expect("store"),
        vec![world.vcs.root.clone()]
    );
    assert_eq!(
        unlist_repo(svc, &world.vcs.root.path().join("src"))
            .expect("succeeds")
            .repo,
        world.vcs.root,
        "an unlisted path falls back to the repo holding it"
    );
}

#[test]
fn a_listed_path_that_stopped_being_a_repo_warns_and_can_be_forgotten() {
    let world = World::new();
    let svc = world.svc();
    let gone = world.vcs.root.path().join("../gone");
    let gone = RepoRoot::new(gone).expect("absolute");
    world.store.list_repo(&gone).expect("store");
    world
        .vcs
        .not_repos
        .lock()
        .expect("succeeds")
        .push(gone.path().to_path_buf());
    let (snap, warnings) = snapshot(svc).expect("succeeds");
    assert!(snap.is_empty());
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].to_string().contains("isn't a git repo"));
    assert!(matches!(
        list_repo(svc, gone.path()),
        Err(Error::NotARepo(_))
    ));
    unlist_repo(svc, gone.path()).expect("succeeds");
    assert_eq!(world.store.repos().expect("store"), Vec::new());
}

#[test]
fn opening_a_repo_or_creating_an_agent_in_it_lists_it() {
    let world = World::new();
    let svc = world.svc();
    open_repo(svc, &world.vcs.root, world.harness()).expect("succeeds");
    assert_eq!(
        world.store.repos().expect("store"),
        vec![world.vcs.root.clone()]
    );
    world.store.unlist_repo(&world.vcs.root).expect("store");
    create(
        svc,
        &"fix".parse().expect("parses"),
        &world.vcs.root,
        None,
        world.harness(),
    )
    .expect("succeeds");
    assert_eq!(
        world.store.repos().expect("store"),
        vec![world.vcs.root.clone()]
    );
}

const LAUNCHED: [fn(Option<PathBuf>) -> SessionStatus; 2] = [
    |cwd| SessionStatus::Live { cwd },
    |cwd| SessionStatus::Exited { cwd },
];

#[test]
fn opening_a_repo_whose_name_is_another_repos_agent_is_refused_untouched() {
    for status in LAUNCHED {
        let world = World::new();
        let web = RepoRoot::new("/src/web".into()).expect("absolute");
        let holder = world.layout.worktree(&web, agent("api"));
        std::fs::create_dir_all(holder.path()).expect("creates");
        world.add_session("api", status(Some(holder.path().to_path_buf())));
        let sessions = world.host.sessions.lock().expect("lock").clone();
        let refused = open_repo(world.svc(), &world.vcs.root, world.harness());
        assert!(
            matches!(
                &refused,
                Err(Error::Taken { name, path })
                    if name.as_str() == "api" && path == holder.path()
            ),
            "{refused:?}"
        );
        assert_eq!(
            refused.expect_err("refused").to_string(),
            format!("api is taken by {}", holder.path().display())
        );
        assert_eq!(world.journal().steps(), []);
        assert_eq!(*world.host.sessions.lock().expect("lock"), sessions);
        assert!(world.store.records.lock().expect("lock").is_empty());
        assert_eq!(world.store.repos().expect("store"), Vec::new());
    }
}

#[test]
fn opening_a_repo_takes_a_session_launched_there_somewhere_gone_or_nowhere_known() {
    for (status, starts) in LAUNCHED.into_iter().zip([0, 1]) {
        let here = |world: &World| Some(world.vcs.root.path().to_path_buf());
        let gone = |world: &World| Some(world.vcs.root.path().with_file_name("old-api"));
        for cwd in [here, gone, |_: &World| None] {
            let world = World::new();
            world.add_session("api", status(cwd(&world)));
            let launch =
                open_repo(world.svc(), &world.vcs.root, world.harness()).expect("succeeds");
            assert_eq!(launch.session.as_str(), "api");
            assert_eq!(world.host.created.lock().expect("lock").len(), starts);
        }
    }
}

#[test]
fn a_session_launched_through_a_link_to_the_repo_is_the_repos() {
    for (status, starts) in LAUNCHED.into_iter().zip([0, 1]) {
        let world = World::new();
        let old = world.vcs.root.path().with_file_name("old-api");
        std::os::unix::fs::symlink(world.vcs.root.path(), &old).expect("links");
        world.add_session("api", status(Some(old)));
        let (snapshot, warnings) = snapshot(world.svc()).expect("succeeds");
        let (_, entry) = snapshot.entry(&session("api")).expect("listed");
        assert!(entry.is_main());
        assert!(entry.presence().is_some());
        assert!(warnings.is_empty(), "{warnings:?}");
        let launch = open_repo(world.svc(), &world.vcs.root, world.harness()).expect("succeeds");
        assert_eq!(launch.session.as_str(), "api");
        assert_eq!(world.host.created.lock().expect("lock").len(), starts);
    }
}

#[test]
fn a_session_launched_below_a_link_to_a_repo_is_adopted_by_it() {
    let world = World::new();
    std::fs::create_dir(world.vcs.root.path().join("sub")).expect("creates");
    let old = world.vcs.root.path().with_file_name("old-api");
    std::os::unix::fs::symlink(world.vcs.root.path(), &old).expect("links");
    let cwd = Some(old.join("sub"));
    world.add_session("scratch", SessionStatus::Live { cwd });
    let (snapshot, _) = snapshot(world.svc()).expect("succeeds");
    let (_, entry) = snapshot.entry(&session("scratch")).expect("listed");
    assert_eq!(entry.path(), Some(world.vcs.root.path()));
}

#[test]
fn a_session_launched_in_a_deleted_agent_worktree_is_not_a_repos_of_the_same_name() {
    for status in LAUNCHED {
        let world = World::new();
        let web = RepoRoot::new("/src/web".into()).expect("absolute");
        let deleted = world.layout.worktree(&web, agent("api"));
        let cwd = deleted.path().to_path_buf();
        world.vcs.not_repos.lock().expect("lock").push(cwd.clone());
        world.store.list_repo(&world.vcs.root).expect("store");
        world.add_session("api", status(Some(cwd)));
        let refused = open_repo(world.svc(), &world.vcs.root, world.harness());
        assert!(
            matches!(
                &refused,
                Err(Error::Taken { path, .. }) if path == deleted.path()
            ),
            "{refused:?}"
        );
        assert_eq!(world.journal().steps(), []);
        let (snapshot, warnings) = snapshot(world.svc()).expect("succeeds");
        let (_, entry) = snapshot.entry(&session("api")).expect("listed");
        assert!(!entry.is_main());
        assert!(
            matches!(
                warnings.as_slice(),
                [Warning::NameClash { hidden, holder, .. }]
                    if hidden == world.vcs.root.path() && holder == deleted.path()
            ),
            "{warnings:?}"
        );
    }
}

#[test]
fn discovery_shows_a_moved_repos_session_under_it_and_not_one_launched_in_another_directory() {
    for status in LAUNCHED {
        for (dir, is_main) in [("old-api", true), ("web", false)] {
            let world = World::new();
            let cwd = world.vcs.root.path().with_file_name(dir);
            if !is_main {
                std::fs::create_dir(&cwd).expect("creates");
            }
            world.vcs.not_repos.lock().expect("lock").push(cwd.clone());
            world.store.list_repo(&world.vcs.root).expect("store");
            world.add_session("api", status(Some(cwd)));
            let (snapshot, _) = snapshot(world.svc()).expect("succeeds");
            let (_, entry) = snapshot.entry(&session("api")).expect("listed");
            assert_eq!(entry.is_main(), is_main, "{dir}");
            assert!(entry.presence().is_some());
        }
    }
}

#[test]
fn an_agent_name_over_the_hosts_limit_is_refused_before_any_worktree_is_made() {
    let world = World::new();
    let svc = world.svc();
    let long: AgentName = "an-agent-name-over-the-limit".parse().expect("parses");
    assert!(matches!(
        create(svc, &long, &world.vcs.root, None, world.harness()),
        Err(Error::Name(NameError::TooLong { limit: 20, .. }))
    ));
    assert!(matches!(
        checkout(
            svc,
            &world.vcs.root,
            &on_branch("main-2"),
            Some(long.clone()),
            world.harness(),
        ),
        Err(Error::Name(NameError::TooLong { .. }))
    ));
    assert!(!world.layout.worktree(&world.vcs.root, long).path().exists());
}

#[test]
fn attaching_here_starts_the_worktrees_agent_and_never_creates_one() {
    let world = World::new();
    let svc = world.svc();
    let fix = world.existing_worktree("fix");
    let launch = attach_here(svc, &fix, world.harness()).expect("succeeds");
    assert_eq!(launch.session.as_str(), "fix");
    let created = world.host.created.lock().expect("lock");
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].pane.cwd(), fix.path());
    drop(created);

    let gone = world
        .layout
        .worktree(&world.vcs.root, "gone".parse().expect("parses"));
    std::fs::create_dir_all(gone.path()).expect("creates");
    assert!(matches!(
        attach_here(svc, &gone, world.harness()),
        Err(Error::WorktreeGone { .. })
    ));
}

#[test]
fn launching_marks_a_previously_finished_agent_as_booting() {
    let w = World::new();
    let repo = w.vcs.root.clone();
    attach(w.svc(), &agent("fix"), None, Some(&repo), w.harness()).expect("succeeds");
    let long_ago = std::time::SystemTime::UNIX_EPOCH;
    let done = Activity::next(
        None,
        Reported::main(MainEvent::Finished {
            summary: None,
            running: Vec::new(),
            commands: crate::activity::CommandListing::Unknown,
        }),
        long_ago,
    );
    assert!(matches!(done.state, State::Done { .. }));
    w.store
        .activities
        .lock()
        .expect("lock")
        .insert(session("fix"), done);

    exec_spec(w.svc(), &session("fix"), &works_in(&w)).expect("succeeds");
    let activity = w
        .store
        .activities
        .lock()
        .expect("lock")
        .get(&session("fix"))
        .cloned()
        .expect("recorded");
    assert!(matches!(activity.state, State::Idle) && activity.session.is_booting());
    assert!(!activity.state.is_going(), "a launch isn't work");
    assert!(matches!(
        activity.session,
        crate::activity::Session::Launched {
            join: crate::activity::Join::Fresh(_),
            ..
        }
    ));
}

fn finished_long_ago() -> Activity {
    Activity::next(
        None,
        Reported::main(MainEvent::Finished {
            summary: None,
            running: Vec::new(),
            commands: crate::activity::CommandListing::Unknown,
        }),
        SystemTime::UNIX_EPOCH,
    )
}

fn hold_of_fix(w: &World) -> Option<Hold> {
    w.store
        .activities
        .lock()
        .expect("lock")
        .get(&session("fix"))
        .expect("recorded")
        .hold(SystemTime::now())
}

#[test]
fn a_record_from_an_earlier_run_reads_as_booting_as_soon_as_the_session_starts() {
    let w = World::new();
    w.existing_worktree("fix");
    w.store
        .activities
        .lock()
        .expect("lock")
        .insert(session("fix"), finished_long_ago());
    assert_eq!(hold_of_fix(&w), None, "the stale record says it is idle");
    attach(w.svc(), &agent("fix"), None, None, w.harness()).expect("succeeds");
    assert_eq!(hold_of_fix(&w), Some(Hold::Booting));
}

#[test]
fn a_session_agent_did_not_start_is_not_marked_when_it_resurrects() {
    let w = World::new();
    w.existing_worktree("fix");
    w.add_session("fix", SessionStatus::Exited { cwd: None });
    resurrect(w.svc(), &session("fix")).expect("succeeds");
    assert!(w.store.activities.lock().expect("lock").is_empty());
}

#[test]
fn a_session_that_cannot_be_created_ends_instead_of_booting_for_good() {
    let w = World::new();
    w.existing_worktree("fix");
    *w.host.create_fails.lock().expect("lock") = true;
    let result = attach(w.svc(), &agent("fix"), None, None, w.harness());
    assert!(matches!(result, Err(Error::Host(_))), "{result:?}");
    assert_eq!(hold_of_fix(&w), Some(Hold::Ended));
}

#[test]
fn a_launch_mark_that_cannot_be_written_does_not_stop_the_launch() {
    let w = World::new();
    w.records("fix");
    *w.store.mark_fails.lock().expect("lock") = true;
    let spec = exec_spec(w.svc(), &session("fix"), &works_in(&w));
    assert!(spec.is_ok(), "{spec:?}");
}

#[test]
fn a_launch_that_cannot_start_the_harness_ends_instead_of_booting_for_good() {
    let w = World::new();
    let result = exec_spec(w.svc(), &session("fix"), &works_in(&w));
    assert!(matches!(result, Err(Error::NoRecord(_))), "{result:?}");
    assert_eq!(hold_of_fix(&w), Some(Hold::Ended));
}

#[test]
fn resurrecting_an_exited_session_marks_its_record_booting_first() {
    let w = World::new();
    w.existing_worktree("fix");
    w.records("fix");
    w.add_session("fix", SessionStatus::Exited { cwd: None });
    w.store
        .activities
        .lock()
        .expect("lock")
        .insert(session("fix"), finished_long_ago());
    attach(w.svc(), &agent("fix"), None, None, w.harness()).expect("succeeds");
    assert_eq!(hold_of_fix(&w), Some(Hold::Booting));
    kill_fix(&w);
    w.store
        .activities
        .lock()
        .expect("lock")
        .insert(session("fix"), finished_long_ago());
    resurrect(w.svc(), &session("fix")).expect("succeeds");
    assert_eq!(hold_of_fix(&w), Some(Hold::Booting));
}

/// The session `name` as it is running now.
fn running(w: &World, name: &str) -> Running {
    let (snapshot, _) = snapshot(w.svc()).expect("discovers");
    let (_, entry) = snapshot.entry(&session(name)).expect("listed");
    entry.running(None).expect("live")
}

fn kill_fix(w: &World) {
    w.host.kill(&running(w, "fix")).expect("kills");
}

/// A report from a harness that leaves what its user did to its transcript.
fn from_transcripts(event: impl Into<MainEvent>) -> Reported {
    Reported::main(event)
        .interrupted_in_transcript()
        .at_transcript(Some(transcript()))
}

fn working_agent(w: &World, who: &str) -> Activity {
    let working = Activity::next(
        None,
        from_transcripts(MainEvent::Prompted(Input::User("go".into()))),
        SystemTime::UNIX_EPOCH,
    );
    w.store
        .activities
        .lock()
        .expect("lock")
        .insert(session(who), working.clone());
    working
}

fn stored_state(w: &World, who: &str) -> State {
    w.store
        .activities
        .lock()
        .expect("lock")
        .get(&session(who))
        .expect("recorded")
        .state
        .clone()
}

fn transcript() -> TranscriptRef {
    TranscriptRef::new("/t/session.jsonl")
}

fn stamp() -> TranscriptStamp {
    TranscriptStamp::new(10, None)
}

fn probing(w: &World, found: Probe) {
    *w.harnesses.0.probe.lock().expect("lock") = found;
}

fn standing_of(activity: &Activity) -> Standing {
    activity.probeable().expect("going or stopped").1
}

#[test]
fn a_transcript_ending_in_an_interrupt_stops_the_working_agent_it_was_read_for() {
    let w = World::new();
    let working = working_agent(&w, "fix");
    let marker = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(50);
    probing(&w, Probe::Interrupted(stamp(), marker));
    let (probe, moved) = probe_transcript(
        w.svc(),
        &session("fix"),
        &transcript(),
        &standing_of(&working),
        None,
    )
    .expect("succeeds");
    assert_eq!(probe, Probe::Interrupted(stamp(), marker));
    assert!(moved.is_some());
    assert_eq!(stored_state(&w, "fix"), State::Interrupted);
    let stored = w.store.activities.lock().expect("lock")[&session("fix")].clone();
    assert_eq!(
        standing_of(&stored).after(),
        marker,
        "it counts as interrupted from the record, so work landing within the lag still reads as going"
    );
}

#[test]
fn a_transcript_still_going_or_older_leaves_the_agent_working() {
    let w = World::new();
    let working = working_agent(&w, "fix");
    for found in [
        Probe::Going(stamp()),
        Probe::Older(stamp()),
        Probe::Unchanged,
        Probe::NoTranscript,
    ] {
        probing(&w, found);
        probe_transcript(
            w.svc(),
            &session("fix"),
            &transcript(),
            &standing_of(&working),
            None,
        )
        .expect("succeeds");
        assert!(stored_state(&w, "fix").is_going());
    }
}

#[test]
fn an_interrupt_found_after_a_newer_prompt_arrived_does_not_idle_the_newer_turn() {
    let w = World::new();
    let working = working_agent(&w, "fix");
    let asked_at = standing_of(&working);
    let newer = Activity::next(
        Some(working),
        from_transcripts(MainEvent::Prompted(Input::User("again".into()))),
        SystemTime::UNIX_EPOCH,
    );
    w.store
        .activities
        .lock()
        .expect("lock")
        .insert(session("fix"), newer);
    probing(&w, Probe::Interrupted(stamp(), SystemTime::UNIX_EPOCH));
    probe_transcript(w.svc(), &session("fix"), &transcript(), &asked_at, None).expect("succeeds");
    assert!(stored_state(&w, "fix").is_going());
}

#[test]
fn an_interrupted_agent_whose_transcript_went_on_is_working_again() {
    let w = World::new();
    let working = working_agent(&w, "fix");
    probing(&w, Probe::Interrupted(stamp(), SystemTime::UNIX_EPOCH));
    probe_transcript(
        w.svc(),
        &session("fix"),
        &transcript(),
        &standing_of(&working),
        None,
    )
    .expect("succeeds");
    let stopped = w.store.activities.lock().expect("lock")[&session("fix")].clone();

    probing(&w, Probe::Interrupted(stamp(), SystemTime::UNIX_EPOCH));
    probe_transcript(
        w.svc(),
        &session("fix"),
        &transcript(),
        &standing_of(&stopped),
        None,
    )
    .expect("succeeds");
    assert_eq!(stored_state(&w, "fix"), State::Interrupted, "still stopped");

    probing(&w, Probe::Going(stamp()));
    probe_transcript(
        w.svc(),
        &session("fix"),
        &transcript(),
        &standing_of(&stopped),
        None,
    )
    .expect("succeeds");
    assert!(stored_state(&w, "fix").is_going());
}

fn asked_at() -> SystemTime {
    SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(20)
}

/// `who`, live, asking since [`asked_at`] to run a command its hooks named a
/// transcript for.
fn asking_to_run(w: &World, who: &str) -> Activity {
    use crate::activity::{About, Common};
    w.add_session(who, SessionStatus::Live { cwd: None });
    let events = [
        Common::ToolStarted {
            id: ToolId::new("t1"),
            tool: "Bash".into(),
            target: None,
        },
        Common::Asked {
            question: "Bash: make".into(),
            about: About::Call {
                tool: "Bash".into(),
                target: None,
            },
        },
    ];
    let asking = events.into_iter().fold(working_agent(w, who), |a, event| {
        Activity::next(Some(a), from_transcripts(event), asked_at())
    });
    w.store
        .activities
        .lock()
        .expect("lock")
        .insert(session(who), asking.clone());
    asking
}

/// The transcripts show `call` got as far as `seen` `secs` after [`asked_at`].
fn showing(w: &World, call: &str, seen: fn(SystemTime) -> CallSeen, secs: u64) {
    let at = asked_at() + std::time::Duration::from_secs(secs);
    let mut calls = w.harnesses.0.calls.lock().expect("lock");
    calls.insert(ToolId::new(call), seen(at));
}

fn starting(w: &World, call: &str, secs: u64) {
    showing(w, call, CallSeen::Started, secs);
}

fn send_hi(w: &World, who: &str) -> Result<()> {
    inject(w.svc(), &session(who), Injection::Message(&prompt("hi")))
}

#[test]
fn a_message_reaches_an_agent_whose_approved_command_no_tui_saw_start() {
    let w = World::new();
    asking_to_run(&w, "fix");
    starting(&w, "t1", 1);
    send_hi(&w, "fix").expect("nothing is open");
    assert_eq!(w.host.written.lock().expect("lock")[0].1, b"hi\r");
    let stored = w.store.activities.lock().expect("lock")[&session("fix")].clone();
    assert_eq!(stored.asks(), [], "and everyone else sees it too");
    assert_eq!(stored.current_tool().map(|t| t.name.as_str()), Some("Bash"));
}

#[test]
fn a_message_reaches_an_agent_that_carried_on_after_a_refusal_no_tui_saw() {
    let w = World::new();
    asking_to_run(&w, "fix");
    showing(&w, "t1", CallSeen::Over, 0);
    send_hi(&w, "fix").expect_err("the result is no later than the question");
    assert!(nothing_typed(&w));
    showing(&w, "t1", CallSeen::Over, 1);
    send_hi(&w, "fix").expect("nothing is open");
    assert_eq!(w.host.written.lock().expect("lock")[0].1, b"hi\r");
    let stored = w.store.activities.lock().expect("lock")[&session("fix")].clone();
    assert_eq!((stored.asks(), stored.current_tool()), (&[][..], None));
}

#[test]
fn a_message_is_refused_while_nothing_shows_the_command_was_let_run() {
    for (found, started) in [
        (Probe::Going(stamp()), Some(("t1", 0))),
        (Probe::Going(stamp()), Some(("t2", 1))),
        (Probe::Going(stamp()), None),
        (Probe::Older(stamp()), None),
        (Probe::Unchanged, None),
        (Probe::NoTranscript, None),
    ] {
        let w = World::new();
        let asking = asking_to_run(&w, "fix");
        probing(&w, found.clone());
        if let Some((call, secs)) = started {
            starting(&w, call, secs);
        }
        let result = send_hi(&w, "fix");
        assert!(
            matches!(
                result,
                Err(Error::Held {
                    hold: Hold::Asking,
                    ..
                })
            ),
            "{found:?}, {started:?}: {result:?}"
        );
        assert!(nothing_typed(&w));
        assert_eq!(
            w.store.activities.lock().expect("lock")[&session("fix")],
            asking
        );
    }
}

#[test]
fn a_message_reaches_an_agent_whose_question_was_escaped_with_no_tui_to_see_it() {
    let w = World::new();
    asking_to_run(&w, "fix");
    let unmatched = crate::activity::Common::Asked {
        question: "Pick one".into(),
        about: crate::activity::About::Unknown,
    };
    let guessed = Activity::next(
        Some(working_agent(&w, "fix")),
        from_transcripts(unmatched),
        asked_at(),
    );
    assert!(matches!(standing_of(&guessed), Standing::Going(_)));
    w.store
        .activities
        .lock()
        .expect("lock")
        .insert(session("fix"), guessed);
    let escaped = asked_at() + std::time::Duration::from_secs(1);
    probing(&w, Probe::Interrupted(stamp(), escaped));
    send_hi(&w, "fix").expect("the question is gone");
    assert_eq!(w.host.written.lock().expect("lock")[0].1, b"hi\r");
}

#[test]
fn a_message_waits_for_every_command_asked_about_to_have_started() {
    use crate::activity::{About, Common};
    let w = World::new();
    let events = [
        Common::ToolStarted {
            id: ToolId::new("t2"),
            tool: "Edit".into(),
            target: None,
        },
        Common::Asked {
            question: "Edit".into(),
            about: About::Tool(ToolId::new("t2")),
        },
    ];
    let both = events
        .into_iter()
        .fold(asking_to_run(&w, "fix"), |a, event| {
            Activity::next(Some(a), from_transcripts(event), asked_at())
        });
    let mut activities = w.store.activities.lock().expect("lock");
    activities.insert(session("fix"), both);
    drop(activities);

    starting(&w, "t2", 1);
    assert!(matches!(
        send_hi(&w, "fix"),
        Err(Error::Held {
            hold: Hold::Asking,
            ..
        })
    ));
    assert!(nothing_typed(&w));
    let stored = w.store.activities.lock().expect("lock")[&session("fix")].clone();
    assert_eq!(stored.asks().len(), 1, "the one that started is answered");

    starting(&w, "t1", 1);
    send_hi(&w, "fix").expect("nothing is open");
}

#[test]
fn no_transcript_is_read_before_messaging_an_agent_whose_harness_reports_for_itself() {
    let w = World::new();
    let mut asking = asking_to_run(&w, "fix");
    asking.interrupts = InterruptSignal::Reported;
    w.store
        .activities
        .lock()
        .expect("lock")
        .insert(session("fix"), asking);
    starting(&w, "t1", 1);
    assert!(matches!(
        send_hi(&w, "fix"),
        Err(Error::Held {
            hold: Hold::Asking,
            ..
        })
    ));
}

#[test]
fn a_start_found_after_the_command_asked_again_leaves_the_newer_question_open() {
    use crate::activity::Common;
    let w = World::new();
    let asking = asking_to_run(&w, "fix");
    let proof = standing_of(&asking);
    let newer = Activity::next(
        Some(asking),
        from_transcripts(Common::Asked {
            question: "Bash: make again".into(),
            about: crate::activity::About::Unknown,
        }),
        asked_at(),
    );
    w.store
        .activities
        .lock()
        .expect("lock")
        .insert(session("fix"), newer.clone());
    starting(&w, "t1", 1);
    probe_transcript(w.svc(), &session("fix"), &transcript(), &proof, None).expect("succeeds");
    assert_eq!(
        w.store.activities.lock().expect("lock")[&session("fix")],
        newer
    );
}

mod continuing;
mod folder;
mod launch;
mod moving;
mod no_repo;
mod own_record;
mod removal;
mod restart;
mod start_no_repo;
mod taken;

fn branches(names: &[&str]) -> BTreeSet<BranchName> {
    names.iter().map(|n| branch(n)).collect()
}

#[test]
fn pull_requests_are_not_asked_for_origins_default_branch() {
    let w = World::new();
    let repo = w.vcs.root.clone();
    *w.vcs.trunk.lock().expect("lock") = Some("origin/trunk".parse().expect("parses"));
    w.forge
        .by_branch
        .lock()
        .expect("lock")
        .insert(repo.clone(), Vec::new());
    branch_pull_requests(w.svc(), &repo, &branches(&["trunk", "main", "fix"])).expect("asks");
    assert_eq!(
        *w.forge.asked.lock().expect("lock"),
        [vec![branch("fix"), branch("main")]]
    );
}

#[test]
fn with_no_default_branch_known_main_and_master_are_left_out() {
    let w = World::new();
    let repo = w.vcs.root.clone();
    w.forge
        .by_branch
        .lock()
        .expect("lock")
        .insert(repo.clone(), Vec::new());
    branch_pull_requests(w.svc(), &repo, &branches(&["main", "master", "fix"])).expect("asks");
    assert_eq!(*w.forge.asked.lock().expect("lock"), [vec![branch("fix")]]);
}

#[test]
fn only_the_default_branch_asks_the_forge_nothing() {
    let w = World::new();
    let repo = w.vcs.root.clone();
    assert_eq!(
        branch_pull_requests(w.svc(), &repo, &branches(&["main"])).expect("nothing to ask"),
        []
    );
    assert!(w.forge.asked.lock().expect("lock").is_empty());
}

fn not_installed<T>(result: &Result<T>) -> bool {
    matches!(result, Err(Error::NotInstalled { label: "fake", .. }))
}

#[test]
fn an_agent_whose_harness_is_missing_leaves_no_worktree_and_no_session() {
    let w = World::new();
    w.harnesses.0.missing.store(true, Ordering::SeqCst);
    let repo = w.vcs.root.clone();
    let (svc, harness) = (w.svc(), w.harness());

    assert!(not_installed(&create(
        svc,
        &agent("fix"),
        &repo,
        None,
        harness
    )));
    assert!(not_installed(&attach(
        svc,
        &agent("fix"),
        None,
        Some(&repo),
        harness
    )));
    assert!(not_installed(&checkout(
        svc,
        &repo,
        &on_branch("develop"),
        None,
        harness
    )));
    assert!(not_installed(&open_repo(svc, &repo, harness)));

    assert!(!w.layout.worktree(&repo, agent("fix")).path().exists());
    assert!(!w.layout.worktree(&repo, agent("develop")).path().exists());
    assert_eq!(w.journal().steps(), Vec::new());
}

#[test]
fn a_running_agent_can_be_attached_while_its_harness_is_missing_and_an_exited_one_cannot() {
    let w = World::new();
    w.agent("live", Doing::Idle);
    w.agent("ended", Doing::Idle);
    for listed in w.host.sessions.lock().expect("lock").iter_mut() {
        if listed.name == session("ended") {
            listed.status = SessionStatus::Exited { cwd: None };
        }
    }
    w.harnesses.0.missing.store(true, Ordering::SeqCst);

    attach(w.svc(), &agent("live"), None, None, w.harness()).expect("attaches");
    assert!(not_installed(&attach(
        w.svc(),
        &agent("ended"),
        None,
        None,
        w.harness()
    )));
    assert!(not_installed(&resurrect(w.svc(), &session("ended"))));
    assert_eq!(w.journal().steps(), Vec::new());
}

#[test]
fn a_launch_that_finds_its_harness_missing_ends_the_record() {
    let w = World::new();
    w.agent("fix", Doing::Idle);
    w.harnesses.0.missing.store(true, Ordering::SeqCst);
    assert!(not_installed(&exec_spec(
        w.svc(),
        &session("fix"),
        Path::new("/x")
    )));
    let activities = w.store.activities().expect("reads");
    assert_eq!(activities[&session("fix")].state, State::Exited);
}

#[test]
fn a_missing_harness_is_named_with_where_it_was_looked_for() {
    let missing = |program: &str| {
        Error::NotInstalled {
            label: "claude",
            program: program.into(),
        }
        .to_string()
    };
    assert_eq!(
        missing("claude"),
        "claude isn't installed: there is no `claude` on your PATH"
    );
    assert_eq!(
        missing("/opt/claude"),
        "claude isn't installed: /opt/claude isn't a program that can be run"
    );
}

#[test]
fn switching_a_repo_session_harness_stops_live_replaces_record_and_checks_target_first() {
    let w = World::new();
    let other_id: HarnessId = "other".parse().expect("id");
    let other = crate::testing::FakeHarness::default().with_id(other_id.clone());

    let name = session("api");
    let cwd = w.vcs.root.path().to_path_buf();
    w.add_session(
        "api",
        SessionStatus::Live {
            cwd: Some(cwd.clone()),
        },
    );
    let old_record = AgentRecord::new(w.harness().id().clone(), None)
        .at_home(&cwd)
        .launched_into(TranscriptRef::new("/t/old.jsonl"));
    assert_eq!(
        w.store
            .replace_record(&name, None, &old_record)
            .expect("stores old"),
        crate::ports::Replaced::Done
    );

    open_repo_with(w.svc(), &w.vcs.root, w.harness(), RepoSwitch::Switch).expect("joins");
    assert_eq!(w.host.killed(), Vec::<SessionName>::new());

    other.missing.store(true, Ordering::SeqCst);
    assert!(not_installed(&open_repo_with(
        w.svc(),
        &w.vcs.root,
        &other,
        RepoSwitch::Switch
    )));
    assert_eq!(w.host.killed(), Vec::<SessionName>::new());
    assert_eq!(
        w.store
            .record(&name)
            .expect("reads")
            .expect("some")
            .harness(),
        w.harness().id()
    );

    other.missing.store(false, Ordering::SeqCst);
    let mut own_svc = w.svc();
    own_svc.own = Some(&name);
    assert!(matches!(
        open_repo_with(own_svc, &w.vcs.root, &other, RepoSwitch::Switch),
        Err(Error::OwnSession(n)) if n == name
    ));

    open_repo_with(w.svc(), &w.vcs.root, &other, RepoSwitch::Switch).expect("switches");
    assert_eq!(w.host.killed(), vec![name.clone()]);
    let updated = w.store.record(&name).expect("reads").expect("some");
    assert_eq!(updated.harness(), &other_id);
    assert_eq!(updated.launches(), &Launches::ResumeLatest);
    // Even with the old harness's activity still in the store, OwnConversation::of
    // ignores it and asks the new harness for its newest unclaimed conversation.
    w.store
        .report(
            &name,
            Reported::main(MainEvent::Started)
                .at_transcript(Some(TranscriptRef::new("/t/old.jsonl"))),
        )
        .expect("reports");
    assert!(matches!(
        crate::conversation::OwnConversation::of(&w.store, &name).expect("own"),
        crate::conversation::OwnConversation::Unrecorded { .. }
    ));
}

#[test]
fn switching_an_idle_repo_with_an_existing_record_replaces_its_harness() {
    let w = World::new();
    let other_id: HarnessId = "other".parse().expect("id");
    let other = crate::testing::FakeHarness::default().with_id(other_id.clone());

    let name = session("api");
    let cwd = w.vcs.root.path().to_path_buf();
    let old_record = AgentRecord::new(w.harness().id().clone(), None).at_home(&cwd);
    assert_eq!(
        w.store
            .replace_record(&name, None, &old_record)
            .expect("stores old"),
        crate::ports::Replaced::Done
    );

    open_repo_with(w.svc(), &w.vcs.root, &other, RepoSwitch::Switch).expect("switches idle");
    let updated = w.store.record(&name).expect("reads").expect("some");
    assert_eq!(updated.harness(), &other_id);
}

#[test]
fn switching_harnesses_with_conversation_history_hands_off_context_and_starts_fresh() {
    let w = World::new();
    let other_id: HarnessId = "other".parse().expect("id");
    let other = crate::testing::FakeHarness::default().with_id(other_id.clone());
    let history = crate::ports::ConversationHistory::new(
        vec![
            crate::ports::TranscriptTurn {
                speaker: crate::ports::TranscriptSpeaker::User,
                text: "refactor auth middleware".into(),
            },
            crate::ports::TranscriptTurn {
                speaker: crate::ports::TranscriptSpeaker::Assistant,
                text: "I moved token parsing into auth.rs".into(),
            },
        ],
        false,
    )
    .expect("history");
    *w.harnesses.0.conversation.lock().expect("lock") = Some(history);

    let name = session("api");
    let cwd = w.vcs.root.path().to_path_buf();
    let old_record = AgentRecord::new(w.harness().id().clone(), None)
        .at_home(&cwd)
        .launched_into(TranscriptRef::new("/t/old.jsonl"));
    assert_eq!(
        w.store
            .replace_record(&name, None, &old_record)
            .expect("stores old"),
        crate::ports::Replaced::Done
    );

    open_repo_with(w.svc(), &w.vcs.root, &other, RepoSwitch::Switch).expect("switches");
    let updated = w.store.record(&name).expect("reads").expect("some");
    assert_eq!(updated.harness(), &other_id);
    assert_eq!(updated.launches(), &Launches::Never);
    let pending = updated.pending().expect("handoff prompt");
    let text = pending.prompt.as_str();
    assert!(text.contains("refactor auth middleware"));
    assert!(text.contains("git status"));
    assert!(matches!(
        crate::conversation::OwnConversation::of(&w.store, &name).expect("own"),
        crate::conversation::OwnConversation::NotYet
    ));
}

#[test]
fn switching_a_no_repo_agent_preserves_its_task_and_supports_fresh_mode() {
    let w = World::new();
    let other_id: HarnessId = "other".parse().expect("id");
    let other = crate::testing::FakeHarness::default().with_id(other_id.clone());
    let task: Prompt = "investigate logs".parse().expect("task");
    let history = crate::ports::ConversationHistory::new(
        vec![crate::ports::TranscriptTurn {
            speaker: crate::ports::TranscriptSpeaker::User,
            text: "investigate logs".into(),
        }],
        false,
    )
    .expect("history");
    *w.harnesses.0.conversation.lock().expect("lock") = Some(history);

    let folder = w
        .layout
        .own_folder("notes".parse().expect("valid agent name"));
    std::fs::create_dir_all(folder.path()).expect("creates folder");
    let name = folder.name().session();
    let old_record =
        AgentRecord::with_no_repo(w.harness().id().clone(), task.clone()).at_home(folder.path());
    assert_eq!(
        w.store
            .replace_record(&name, None, &old_record)
            .expect("stores"),
        crate::ports::Replaced::Done
    );
    let hosted =
        crate::model::HostedFolder::admit(w.host.name_limit(), folder).expect("hosted folder");
    let at = Startable::from(hosted);

    let preview = handoff_preview(w.svc(), &at).expect("preview");
    assert_eq!(preview.turns, 1);

    let chosen_model: crate::names::ModelName = "sonnet-4".parse().expect("model");
    switch_harness(
        w.svc(),
        &at,
        &other,
        Some(&chosen_model),
        crate::handoff::SwitchMode::Fresh,
    )
    .expect("switches");
    let updated = w.store.record(&name).expect("reads").expect("some");
    assert_eq!(updated.harness(), &other_id);
    assert_eq!(updated.model(), Some(&chosen_model));
    assert_eq!(updated.task(), Some(&task));
    assert_eq!(updated.launches(), &Launches::ResumeLatest);
    assert!(updated.pending().is_none());
}

#[test]
fn switching_harnesses_when_conversation_read_fails_still_switches() {
    let w = World::new();
    let other_id: HarnessId = "other".parse().expect("id");
    let other = crate::testing::FakeHarness::default().with_id(other_id.clone());
    w.harnesses
        .0
        .conversation_fails
        .store(true, Ordering::SeqCst);

    let name = session("api");
    let cwd = w.vcs.root.path().to_path_buf();
    let old_record = AgentRecord::new(w.harness().id().clone(), None)
        .at_home(&cwd)
        .launched_into(TranscriptRef::new("/t/old.jsonl"));
    assert_eq!(
        w.store
            .replace_record(&name, None, &old_record)
            .expect("stores old"),
        crate::ports::Replaced::Done
    );

    open_repo_with(w.svc(), &w.vcs.root, &other, RepoSwitch::Switch).expect("switches");
    let updated = w.store.record(&name).expect("reads").expect("some");
    assert_eq!(updated.harness(), &other_id);
    assert_eq!(updated.launches(), &Launches::ResumeLatest);
    assert!(updated.pending().is_none());
}

#[test]
fn silent_launching_marks_the_session_live_immediately_and_keeps_its_join() {
    let w = World::new();
    let name = session("api");
    let record = AgentRecord::new(w.harness().id().clone(), None);
    assert_eq!(
        w.store
            .replace_record(&name, None, &record)
            .expect("stores"),
        crate::ports::Replaced::Done
    );
    let opens = Current {
        at: TranscriptRef::new("/t/agy.jsonl"),
        talk: Talk::Spoken,
    };
    let launching = crate::ports::Launching::new(LaunchSpec::new("agy"), opens).silent();
    let expected_join = launching.spec().join();
    launching
        .recorded(&w.store, &name, Run::Again, record.clone(), record)
        .expect("records")
        .expect("spec");

    let activity = w.store.activity(&name).expect("reads").expect("activity");
    assert_eq!(
        activity.session,
        crate::activity::Session::Live {
            join: expected_join
        }
    );
    assert!(!activity.session.is_booting());
    assert_eq!(activity.boot(SystemTime::now()), None);
    assert_eq!(activity.state, State::Idle);
}
