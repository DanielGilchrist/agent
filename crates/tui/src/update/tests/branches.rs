use agent_core::pulls::CheckState;

use super::*;
use crate::pull_checks::{self, ChecksLoad};

#[test]
fn a_failed_read_keeps_the_branches_that_were_known() {
    let mut m = stacked_branch_fixture();
    let agent = name("obs-layout-4");
    let root = crate::fixtures::root(&m);
    let made: BranchName = "made-here".parse().expect("valid");
    m.track(&agent).inspection = Some(crate::fixtures::inspection(m.clock.mono()));
    let failed = || Cause::message("git timed out".into());
    for created in [Ok(vec![made.clone()]), Err(failed())] {
        update(
            &mut m,
            Msg::Inspected {
                name: agent.clone(),
                stacking: Stacking::default(),
                read: Ok(Inspected::of(crate::fixtures::unchanged())),
                created,
            },
        );
    }
    assert_eq!(m.track(&agent).created_branches, [made]);

    let known = m.repo_refs(&root).cloned().expect("refs");
    assert!(asks_for_refs_with_a_snapshot(&mut m, &root));
    update(
        &mut m,
        Msg::RepoRefs {
            repo: root.clone(),
            result: Err(failed()),
        },
    );
    assert_eq!(m.repo_refs(&root), Some(&known));
}

/// Whether a tick after another snapshot asks for the refs of `root`.
fn asks_for_refs_with_a_snapshot(m: &mut Model, root: &RepoRoot) -> bool {
    let again = m.snapshot().cloned().expect("snapshot");
    update(m, Msg::Snapshot(Ok((again, Vec::new()))));
    asks_for_refs(m, root)
}

fn asks_for_refs(m: &mut Model, root: &RepoRoot) -> bool {
    let effects = tick_at(m, m.clock);
    let asks = |e: &&Effect| matches!(e, Effect::ReadRepoRefs(repo) if repo == root);
    effects.iter().filter(asks).count() == 1
}

#[test]
fn a_branch_fetched_later_is_found_and_its_diff_can_be_opened() {
    let (mut m, root) = unfetched_parent_fixture();
    assert!(m.hovered_document().is_none());
    update(&mut m, key(KeyCode::Enter));
    assert!(m.place().drill().is_none());

    assert!(asks_for_refs_with_a_snapshot(&mut m, &root));
    let refs = m.repo_refs(&root).expect("refs");
    let fetched = remote_branch("elsewhere", "b2");
    let result = Ok(edited_refs(refs, |b| b.on_origin.push(fetched)));
    let repo = root.clone();
    update(&mut m, Msg::RepoRefs { repo, result });
    assert!(m.hovered_document().is_some());
    let effects = update(&mut m, key(KeyCode::Enter));
    assert!(
        effects.iter().any(|e| matches!(
            e,
            Effect::ReadRangeChanges { range, .. }
                if range.to_string() == "origin/elsewhere..feature-child"
        )),
        "its files are read"
    );
    assert!(m.place().drill().is_some());
}

#[test]
fn a_range_is_read_again_once_the_tip_of_its_head_its_base_or_the_trunk_moves() {
    let mut m = stacked_branch_fixture();
    let root = crate::fixtures::root(&m);
    m.show_tab(ChangesTab::Branches);
    m.enter_changes();
    crate::fixtures::point_at_branch(&mut m, "feature-child");
    let files_asked = |m: &mut Model| {
        let mut effects = tick_at(m, m.clock).into_iter();
        effects.find_map(|e| match e {
            Effect::ReadRangeChanges { range, tips, .. } => Some((range, tips)),
            _ => None,
        })
    };
    let mut refs = m.repo_refs(&root).cloned().expect("refs");
    for moved in 0..3 {
        let log = m.hovered_document().expect("a log").0;
        update(&mut m, key(KeyCode::Enter));
        let diff = m.hovered_document().expect("a diff").0;
        assert_eq!(files_asked(&mut m), None, "{moved}: nothing moved");
        refs = edited_refs(&refs, |b| match moved {
            0 => b.local[0] = local_branch("feature", "b2"),
            1 => b.local[1] = local_branch("feature-child", "b2"),
            _ => b.on_origin[0] = remote_branch("main", "c3"),
        });
        crate::fixtures::set_refs(&mut m, &root, refs.clone());
        let (range, tips) = files_asked(&mut m).expect("asked again");
        assert_ne!(m.hovered_document().expect("a diff").0, diff, "{moved}");
        update(&mut m, key(KeyCode::Esc));
        assert_ne!(m.hovered_document().expect("a log").0, log, "{moved}");
        let files = vec![crate::fixtures::modified("src/child.rs")];
        let answer = Msg::RangeChanges {
            name: name("obs-layout-4"),
            range: range.clone(),
            tips,
            result: Ok(crate::fixtures::range_files(range, files)),
        };
        update(&mut m, answer);
    }
}

#[test]
fn refs_are_asked_for_once_a_snapshot_and_not_while_an_ask_is_unanswered() {
    let mut m = stacked_branch_fixture();
    let root = crate::fixtures::root(&m);
    let known = m.repo_refs(&root).cloned().expect("refs");
    assert!(!asks_for_refs(&mut m, &root), "read since the snapshot");
    assert!(asks_for_refs_with_a_snapshot(&mut m, &root));
    assert!(!asks_for_refs_with_a_snapshot(&mut m, &root), "unanswered");
    assert_eq!(m.repo_refs(&root), Some(&known), "kept meanwhile");
    let load = m.repo_refs.get_mut(&root).expect("asked");
    assert_eq!(load.answered(Ok(known)), None, "nothing changed");
    assert!(asks_for_refs(&mut m, &root), "a snapshot came meanwhile");
}

/// A repo with an agent beside one that has only its main checkout, which
/// has `head` checked out.
fn beside_a_repo_with_no_agent(head: &str, sessions: Vec<SessionInfo>) -> (Model, RepoRoot) {
    let web = crate::fixtures::on_branch("/src/web", head);
    let mut m = crate::fixtures::model("/elsewhere");
    let snapshot = snapshot_with_web(web, sessions, &[]);
    update(&mut m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
    m.set_cursor(Cursor::Entry(name("fix")));
    (m, root("/src/web"))
}

#[test]
fn the_refs_of_a_repo_with_no_agent_are_read_again_only_once_it_is_selected() {
    let (mut m, web) = beside_a_repo_with_no_agent("main", Vec::new());
    let api = RepoRoot::new("/src/api".into()).expect("absolute");
    assert!(asks_for_refs(&mut m, &web), "its trunk isn't known");
    crate::fixtures::read_refs(&mut m);
    assert!(!asks_for_refs_with_a_snapshot(&mut m, &web));
    m.set_cursor(Cursor::Entry(name("web")));
    assert!(asks_for_refs(&mut m, &web), "with no newer snapshot");
    crate::fixtures::read_refs(&mut m);
    assert!(
        asks_for_refs_with_a_snapshot(&mut m, &api),
        "it has an agent"
    );
}

#[test]
fn the_refs_of_a_repo_with_no_agent_are_read_again_while_a_branch_is_checked_out_there() {
    let (mut m, web) = beside_a_repo_with_no_agent("feature", Vec::new());
    crate::fixtures::read_refs(&mut m);
    assert!(asks_for_refs_with_a_snapshot(&mut m, &web));
}

#[test]
fn the_refs_of_a_repo_with_a_session_on_its_trunk_are_read_again() {
    let session = crate::fixtures::live("web", "/src/web");
    let (mut m, web) = beside_a_repo_with_no_agent("main", vec![session]);
    crate::fixtures::read_refs(&mut m);
    assert!(asks_for_refs_with_a_snapshot(&mut m, &web));
}

#[test]
fn checks_with_a_page_that_failed_are_asked_for_again_and_capped_ones_arent() {
    use agent_core::pulls::{Checks, Partial, Rest};

    let why = || "timed out".to_string();
    for (rest, again) in [
        (Rest::None, false),
        (Rest::capped(9), false),
        (
            Rest::Failed {
                unread: 9,
                why: why(),
            },
            true,
        ),
        (
            Rest::Failed {
                unread: 0,
                why: why(),
            },
            true,
        ),
    ] {
        let mut m = stacked_branch_fixture();
        m.show_tab(ChangesTab::Branches);
        m.enter_changes();
        crate::fixtures::point_at_branch(&mut m, "feature-child");
        m.settle();
        let pr = m.selected_branch_pr().expect("a pull request").pr.clone();
        let threads = Partial {
            read: Vec::new(),
            malformed: 0,
            rest: rest.clone(),
        };
        let checks = PullChecks {
            checks: Checks::default(),
            threads,
        };
        crate::fixtures::read_checks(&mut m, &pr, checks);
        let early = m.clock.after(pull_checks::ERROR_TTL / 2);
        m.clock = early;
        assert!(request_pull_checks(&mut m).is_empty(), "{rest:?}");
        m.clock = m.clock.after(pull_checks::ERROR_TTL);
        assert_eq!(!request_pull_checks(&mut m).is_empty(), again, "{rest:?}");
    }
}

/// `feature-child` under the cursor in [3], which has just got there.
fn on_child() -> (Model, RepoRoot, PullRequest) {
    let mut m = stacked_branch_fixture();
    let root = crate::fixtures::root(&m);
    m.show_tab(ChangesTab::Branches);
    m.enter_changes();
    crate::fixtures::point_at_branch(&mut m, "feature-child");
    m.settle();
    let pr = m.selected_branch_pr().expect("a pull request").pr.clone();
    (m, root, pr)
}

fn checks_asked(m: &mut Model, after: Duration) -> Vec<Asked> {
    let at = m.clock.after(after);
    let asked = tick_at(m, at).into_iter().filter_map(|e| match e {
        Effect::ReadPullChecks { pr, listed, .. } => Some((pr, listed)),
        _ => None,
    });
    asked.collect()
}

fn answer_checks(m: &mut Model, (pr, listed): Asked, result: Result<PullChecks, Cause>) {
    update(m, Msg::PullChecks { pr, listed, result });
}

#[test]
fn checks_that_finished_are_asked_for_again_only_while_they_are_on_screen() {
    let (mut m, _, pr) = on_child();
    let zero = Duration::ZERO;
    let asked = checks_asked(&mut m, crate::document::REST).remove(0);
    answer_checks(&mut m, asked, Ok(checks_of(CheckState::Passing)));
    let early = pull_checks::TTL.saturating_sub(Duration::from_millis(1));
    assert_eq!(checks_asked(&mut m, early), []);

    update(&mut m, key(KeyCode::Char('1')));
    assert_eq!(checks_asked(&mut m, pull_checks::TTL), [], "not on screen");
    update(&mut m, key(KeyCode::Char('3')));
    assert_eq!(checks_asked(&mut m, zero), [], "only just there");
    let again = checks_asked(&mut m, crate::document::REST);
    assert!(matches!(&again[..], [(asked, _)] if *asked == pr));
    let last = m.pull_checks.get(&pr).and_then(ChecksLoad::read);
    assert_eq!(last, Some(&checks_of(CheckState::Passing)), "shown still");
    assert_eq!(checks_asked(&mut m, pull_checks::TTL), [], "asked once");
}

#[test]
fn checks_of_a_branch_the_cursor_passed_are_never_asked_for() {
    let (mut m, _, pr) = on_child();
    let passing = crate::document::REST.saturating_sub(Duration::from_millis(1));
    crate::fixtures::point_at_branch(&mut m, "feature");
    assert_eq!(checks_asked(&mut m, Duration::ZERO), []);
    assert_eq!(checks_asked(&mut m, passing), []);
    crate::fixtures::point_at_branch(&mut m, "feature-child");
    assert_eq!(checks_asked(&mut m, passing), []);
    let asked = checks_asked(&mut m, crate::document::REST);
    let asked: Vec<_> = asked.into_iter().map(|(pr, _)| pr).collect();
    assert_eq!(asked, [pr]);
}

/// The whole stack `s1` to `s4` shown, which the cursor just got to, and
/// `alone` beside it.
fn on_stack_of_four() -> Model {
    use agent_core::pulls::{Maturity, PullRequestState};

    let (mut m, root, _) = on_child();
    let names = ["s1", "s2", "s3", "s4", "alone"];
    crate::fixtures::set_refs(&mut m, &root, crate::fixtures::refs(names));
    let agent = name("obs-layout-4");
    m.track(&agent).created_branches = names
        .map(|b| b.parse::<BranchName>().expect("valid"))
        .into();
    let onto = ["main", "s1", "s2", "s3", "main"];
    let open = PullRequestState::Open(Maturity::Ready);
    let pull =
        |((number, branch), base): ((u64, &str), &str)| make_test_pr(number, branch, base, open);
    answer_pulls(
        &mut m,
        &root,
        (1..).zip(names).zip(onto).map(pull).collect(),
    );
    m.settle();
    crate::fixtures::point_at_branch(&mut m, "s4");
    update(&mut m, key(KeyCode::Char('S')));
    assert!(matches!(m.hover(), Some(Hover::WholeStack(_))));
    m
}

fn numbers(asked: &[Asked]) -> Vec<u64> {
    asked.iter().map(|(pr, _)| pr.number).collect()
}

#[test]
fn checks_never_read_are_asked_for_before_those_due_again() {
    let mut m = on_stack_of_four();
    let failed = || Err(Cause::message("gh timed out".into()));
    let mut asked = checks_asked(&mut m, Duration::ZERO);
    asked.extend(checks_asked(&mut m, crate::document::REST));
    for next in [[3, 4], [1, 2], [3, 4]] {
        m.clock = m.clock.after(pull_checks::ERROR_TTL);
        for ask in asked.split_off(0) {
            answer_checks(&mut m, ask, failed());
        }
        asked = checks_asked(&mut m, pull_checks::ERROR_TTL);
        assert_eq!(numbers(&asked), next);
    }
}

#[test]
fn checks_on_screen_are_asked_for_some_at_a_time_and_before_what_the_cursor_left() {
    let mut m = on_stack_of_four();
    let mut waits = checks_asked(&mut m, Duration::ZERO);
    waits.extend(checks_asked(&mut m, crate::document::REST));
    assert_eq!(numbers(&waits), [1, 2]);

    crate::fixtures::point_at_branch(&mut m, "alone");
    waits.extend(checks_asked(&mut m, Duration::ZERO));
    waits.extend(checks_asked(&mut m, crate::document::REST));
    let failed = || Err(Cause::message("gh timed out".into()));
    answer_checks(&mut m, waits.remove(0), failed());
    let next = checks_asked(&mut m, Duration::ZERO);
    assert_eq!(numbers(&next), [5], "what the cursor is on is next");
}

fn checks_of(state: CheckState) -> PullChecks {
    PullChecks {
        checks: agent_core::pulls::Checks::Listed {
            read: vec![crate::fixtures::check("unit-tests", state, None, None)],
            left_out: 0,
        },
        threads: agent_core::pulls::Partial::default(),
    }
}

fn list_again(
    m: &mut Model,
    root: &RepoRoot,
    change: impl Fn(&mut BranchPullRequest),
) -> Vec<Effect> {
    let mut found = m.pulls.all_for_repo(root).to_vec();
    found.iter_mut().for_each(change);
    answer_pulls(m, root, found)
}

fn answer_pulls(m: &mut Model, root: &RepoRoot, pulls: Vec<BranchPullRequest>) -> Vec<Effect> {
    let branches: Vec<_> = pulls.iter().map(|p| p.head.branch.clone()).collect();
    crate::fixtures::answer_pulls(m, root, branches, pulls)
}

#[test]
fn checks_off_screen_count_until_it_is_listed_as_something_else_or_they_were_running() {
    use crate::pulls::{Reason, reasons};
    use agent_core::pulls::ChecksRollup;

    let same: fn(&mut BranchPullRequest) = |_| {};
    for (what, state, change, count) in [
        ("nothing", CheckState::Passing, same, true),
        (
            "the rollup",
            CheckState::Passing,
            |pr| pr.checks = Some(ChecksRollup::Failing),
            false,
        ),
        (
            "the head",
            CheckState::Passing,
            |pr| pr.head_sha = agent_core::testing::sha("b2"),
            false,
        ),
        ("nothing", CheckState::Pending, same, false),
    ] {
        let mut m = stacked_branch_fixture();
        let root = crate::fixtures::root(&m);
        let pr = m.pulls.all_for_repo(&root)[0].pr.clone();
        crate::fixtures::read_checks(&mut m, &pr, checks_of(state));
        list_again(&mut m, &root, change);
        let listed = &m.pulls.all_for_repo(&root)[0];
        let counted = reasons(listed, m.pull_checks.get(&pr));
        let counted = counted
            .iter()
            .any(|reason| matches!(reason, Reason::Passing(Some(_)) | Reason::Running(Some(_))));
        assert_eq!(counted, count, "{what} changed, {state:?}");
    }
}

#[test]
fn checks_of_an_older_head_never_count_while_or_after_they_are_read_again() {
    use crate::pulls::{Reason, reasons};
    use agent_core::pulls::ChecksRollup;

    let (mut m, root, pr) = on_child();
    let before = checks_asked(&mut m, crate::document::REST).remove(0);
    answer_checks(&mut m, before, Ok(checks_of(CheckState::Passing)));
    list_again(&mut m, &root, |pr| {
        pr.head_sha = agent_core::testing::sha("b2");
        pr.checks = Some(ChecksRollup::Failing);
    });
    let says = |m: &Model| {
        let (_, listed) = m.pulls.find(&pr).expect("listed");
        reasons(listed, m.pull_checks.get(&pr))
    };
    let load = |m: &Model| m.pull_checks.get(&pr).cloned();
    let Some(ChecksLoad::Asking { ask, .. }) = load(&m) else {
        panic!("asked again");
    };
    assert_eq!(says(&m), [Reason::Failing(None)], "while asking");
    let failed = Err(Cause::message("gh timed out".into()));
    answer_checks(&mut m, (pr.clone(), ask), failed);
    assert!(matches!(load(&m), Some(ChecksLoad::Failed { .. })));
    assert_eq!(says(&m), [Reason::Failing(None)], "after it failed");

    let again = checks_asked(&mut m, pull_checks::ERROR_TTL).remove(0);
    answer_checks(&mut m, again, Ok(checks_of(CheckState::Failing)));
    let count = NonZeroUsize::new(1);
    assert_eq!(says(&m), [Reason::Failing(count)]);
    assert_eq!(checks_asked(&mut m, pull_checks::TTL).len(), 1);
    assert_eq!(says(&m), [Reason::Failing(count)], "of the same head");
}

#[test]
fn checks_read_of_what_a_pull_request_was_are_read_again() {
    let (mut m, root, pr) = on_child();
    let before = checks_asked(&mut m, crate::document::REST).remove(0);
    list_again(&mut m, &root, |pr| {
        pr.head_sha = agent_core::testing::sha("b2");
    });
    assert_eq!(checks_asked(&mut m, Duration::ZERO), [], "one at a time");
    answer_checks(&mut m, before.clone(), Ok(checks_of(CheckState::Failing)));
    let after = checks_asked(&mut m, Duration::ZERO).remove(0);
    assert_ne!(after, before);
    answer_checks(&mut m, before, Ok(checks_of(CheckState::Failing)));
    answer_checks(&mut m, after, Ok(checks_of(CheckState::Passing)));
    let read = m.pull_checks.get(&pr).and_then(ChecksLoad::read);
    assert_eq!(read, Some(&checks_of(CheckState::Passing)));
    assert_eq!(checks_asked(&mut m, Duration::ZERO), []);

    let asks = list_again(&mut m, &root, |pr| {
        pr.head_sha = agent_core::testing::sha("c3");
    });
    let at_once = |e: &Effect| matches!(e, Effect::ReadPullChecks { .. });
    assert!(asks.iter().any(at_once), "before a frame is drawn");
}

#[test]
fn checks_that_were_read_stay_when_reading_them_again_fails() {
    let (mut m, _, pr) = on_child();
    let failed = || Err(Cause::message("gh timed out".into()));
    for result in [Ok(checks_of(CheckState::Failing)), failed(), failed()] {
        let asked = checks_asked(&mut m, pull_checks::TTL).remove(0);
        answer_checks(&mut m, asked, result);
        let read = m.pull_checks.get(&pr).and_then(ChecksLoad::read);
        assert_eq!(read, Some(&checks_of(CheckState::Failing)));
    }
}

#[test]
fn only_an_open_pull_request_is_asked_for_its_checks() {
    use crate::branches::BranchSpot;
    use agent_core::pulls::{HeadSince, Maturity, PullRequestState};
    for (state, asked) in [
        (PullRequestState::Open(Maturity::Draft), true),
        (PullRequestState::Merged(HeadSince::Unmoved), false),
        (PullRequestState::Closed(HeadSince::Unmoved), false),
    ] {
        let mut m = stacked_branch_fixture();
        m.show_tab(ChangesTab::Branches);
        m.enter_changes();
        let root = crate::fixtures::root(&m);
        list_again(&mut m, &root, |pr| pr.state = state);
        let child: BranchName = "feature-child".parse().expect("valid");
        let agent = m.track(&name("obs-layout-4"));
        agent.created_branches = vec![child.clone()];
        agent.branch_spot = Some(BranchSpot::Branch(child));
        m.settle();
        m.clock = m.clock.after(crate::document::REST);
        assert_eq!(!request_pull_checks(&mut m).is_empty(), asked, "{state:?}");
    }
}

#[test]
fn checks_asked_for_again_stay_shown_and_the_cursor_stays_on_its_check() {
    use agent_core::pulls::ChecksRollup;

    let (mut m, root, pr) = on_child();
    let rested = m.clock.after(crate::document::REST);
    let _ = tick_at(&mut m, rested);
    crate::fixtures::read_log(&mut m, Vec::new());
    crate::fixtures::read_checks(&mut m, &pr, checks_of(CheckState::Pending));
    let on_check = |m: &mut Model| {
        let backend = ratatui::backend::TestBackend::new(120, 40);
        let mut terminal = ratatui::Terminal::new(backend).expect("terminal");
        crate::view::paint(&mut terminal, m, &[]).expect("draws");
        let line = m.docs.lines().get(m.diff_view.cursor);
        line.is_some_and(|l| matches!(l.kind, crate::review::LineKind::Check { .. }))
    };
    resized(&mut m, ratatui::layout::Rect::new(0, 0, 120, 40));
    on_check(&mut m);
    m.focus_document();
    m.diff_view.cursor = 1;
    assert!(on_check(&mut m));

    let asks = |effects: Vec<Effect>| {
        let mut asks = effects.iter();
        asks.any(|e| matches!(e, Effect::ReadPullChecks { .. }))
    };
    let was_asked = checks_asked(&mut m, pull_checks::PENDING_TTL).remove(0);
    assert!(on_check(&mut m), "stale");

    let relisted = |pr: &mut BranchPullRequest| pr.checks = Some(ChecksRollup::Passing);
    assert!(!asks(list_again(&mut m, &root, relisted)), "still asking");
    answer_checks(&mut m, was_asked, Ok(checks_of(CheckState::Pending)));
    let now = m.clock;
    assert!(asks(tick_at(&mut m, now)));
    assert!(on_check(&mut m), "listed as something else");
}

#[test]
fn branches_that_cant_be_read_are_said_once_and_again_after_they_were_read() {
    let mut m = stacked_branch_fixture();
    let root = crate::fixtures::root(&m);
    let known = m.repo_refs(&root).cloned().expect("refs");
    let answered = |m: &mut Model, result: Result<RepoRefs, Cause>| {
        m.status = None;
        let repo = root.clone();
        update(m, Msg::RepoRefs { repo, result });
        m.status.as_ref().map(|s| s.text.clone())
    };
    let ask_again = |m: &mut Model| {
        assert!(asks_for_refs_with_a_snapshot(m, &root), "asked once");
        assert_eq!(m.repo_refs(&root), Some(&known), "kept while asked again");
    };
    let failed = || Err(Cause::message("git timed out".into()));
    let said = format!("reading the branches of {}: git timed out", root.name());

    ask_again(&mut m);
    assert_eq!(answered(&mut m, failed()), Some(said.clone()));
    ask_again(&mut m);
    assert_eq!(answered(&mut m, failed()), None);
    ask_again(&mut m);
    assert_eq!(answered(&mut m, Ok(known.clone())), None);
    ask_again(&mut m);
    assert_eq!(answered(&mut m, failed()), Some(said));
}

/// `auth` has `top` checked out, a stack of `low`, `mid` and `top`.
fn on_a_stack() -> (Model, RepoRoot) {
    let mut m = crate::fixtures::on_branches();
    checks_out(&mut m, "top");
    let root = root("/src/api");
    let refs = crate::fixtures::refs(["low", "mid", "top"]);
    crate::fixtures::set_refs(&mut m, &root, refs);
    pulls_are(&mut m, &root, "mid", false);
    (m, root)
}

fn checks_out(m: &mut Model, branch: &str) {
    let snapshot = crate::fixtures::branches_with_auth_on(branch);
    update(m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
}

/// The pull request of `top` is onto `base`, and whether that of `mid`
/// was `closed` and its branch deleted.
fn pulls_are(m: &mut Model, repo: &RepoRoot, base: &str, closed: bool) {
    use agent_core::pulls::{HeadSince, Maturity, PullRequestState};
    let open = PullRequestState::Open(Maturity::Ready);
    let mid = if closed {
        PullRequestState::Closed(HeadSince::Gone)
    } else {
        open
    };
    let pulls = [
        (1, "low", "main", open),
        (2, "mid", "low", mid),
        (3, "top", base, open),
    ]
    .map(|(number, head, base, state)| make_test_pr(number, head, base, state));
    answer_pulls(m, repo, pulls.into());
}

fn asks_facts_with(m: &mut Model) -> Option<crate::model::Stacking> {
    tick(m).into_iter().find_map(|e| match e {
        Effect::Inspect { name, stacking, .. } if name.as_str() == "auth" => Some(stacking),
        _ => None,
    })
}

fn ranges(stacking: &crate::model::Stacking) -> Vec<String> {
    let bases = stacking.bases.iter();
    bases
        .map(|(head, base)| format!("{base}..{head}"))
        .collect()
}

/// Answers with facts of `branch` against `base`, and says what the
/// facts are against then.
fn facts_read(
    m: &mut Model,
    stacking: &crate::model::Stacking,
    branch: &str,
    base: BranchBase,
) -> String {
    let compared = agent_core::changes::Compared::Branch {
        branch: branch.parse().expect("valid"),
        base,
    };
    let facts = agent_core::changes::WorktreeFacts::unchanged(compared);
    update(
        m,
        Msg::Inspected {
            name: name("auth"),
            stacking: stacking.clone(),
            read: Ok(Inspected::of(facts)),
            created: Ok(Vec::new()),
        },
    );
    let facts = m.facts(&crate::fixtures::name("auth")).expect("read");
    let compared = &facts.compared;
    let base = compared.base().expect("compared");
    format!("{}..{base}", compared.head())
}

#[test]
fn facts_are_first_asked_for_with_what_every_branch_is_stacked_on_and_once() {
    let (mut m, _) = on_a_stack();
    let asked = asks_facts_with(&mut m).expect("asked");
    assert_eq!(ranges(&asked), ["low..mid", "mid..top"]);
    let used = facts_read(&mut m, &asked, "top", crate::fixtures::origin_main());
    assert_eq!(used, "top..origin/main", "mid went before git was read");
    assert_eq!(asks_facts_with(&mut m), None);
}

#[test]
fn facts_are_asked_for_again_when_what_a_branch_is_stacked_on_changes() {
    for (base, closed, expected) in [
        ("low", false, &["low..mid", "low..top"][..]),
        ("main", false, &[]),
        ("mid", true, &["low..mid", "low..top"]),
    ] {
        let (mut m, root) = on_a_stack();
        let before = asks_facts_with(&mut m).expect("asked");
        let mid = || BranchBase::from(&local_branch("mid", "a1"));
        facts_read(&mut m, &before, "top", mid());
        pulls_are(&mut m, &root, base, closed);
        let asked = asks_facts_with(&mut m).expect("asked again at once");
        assert_eq!(ranges(&asked), expected, "{base}");
        let old = facts_read(&mut m, &before, "top", crate::fixtures::origin_main());
        assert_eq!(old, "top..mid", "an answer to the older ask is dropped");
        let low = BranchBase::from(&local_branch("low", "a1"));
        assert_eq!(facts_read(&mut m, &asked, "top", low), "top..low");
        assert_eq!(asks_facts_with(&mut m), None);
    }
}

#[test]
fn an_older_ask_that_failed_leaves_the_facts_that_were_read() {
    let (mut m, root) = on_a_stack();
    let before = asks_facts_with(&mut m).expect("asked");
    let mid = BranchBase::from(&local_branch("mid", "a1"));
    facts_read(&mut m, &before, "top", mid);
    pulls_are(&mut m, &root, "low", false);
    asks_facts_with(&mut m).expect("asked again");
    update(
        &mut m,
        Msg::Inspected {
            name: name("auth"),
            stacking: before,
            read: Err(Cause::message("git timed out".into())),
            created: Ok(Vec::new()),
        },
    );
    assert!(m.facts_trouble(&name("auth")).is_none());
}

#[test]
fn a_page_is_about_the_branch_its_commits_are_of_until_a_snapshot_says_another_is_checked_out() {
    let (mut m, _) = on_a_stack();
    m.set_cursor(Cursor::Entry(name("auth")));
    m.show_tab(ChangesTab::Branches);
    m.enter_changes();
    let asked = asks_facts_with(&mut m).expect("asked");
    let low = BranchBase::from(&local_branch("low", "a1"));
    facts_read(&mut m, &asked, "mid", low);
    m.settle();
    let rested = m.clock.after(crate::document::REST);
    let _ = tick_at(&mut m, rested);
    crate::fixtures::read_log(&mut m, Vec::new());
    let shown = crate::fixtures::painted(&mut m, (140, 40));
    assert!(shown.contains("mid vs low"), "{shown}");
    assert!(shown.contains("/pull/2"), "{shown}");
    assert!(!shown.contains("/pull/3"), "{shown}");
    let asked = hovered_pulls(&m).map(|(_, pulls)| pulls[0].0.number);
    assert_eq!(asked, Some(2));
}

#[test]
fn a_branch_checked_out_while_git_was_read_is_read_against_its_own_base() {
    let (mut m, _) = on_a_stack();
    let asked = asks_facts_with(&mut m).expect("asked");
    let low = || BranchBase::from(&local_branch("low", "a1"));
    assert_eq!(facts_read(&mut m, &asked, "mid", low()), "mid..low");
    assert_eq!(asks_facts_with(&mut m), None, "no snapshot says so yet");
    checks_out(&mut m, "mid");
    let again = asks_facts_with(&mut m).expect("asked at once");
    assert_eq!(facts_read(&mut m, &again, "mid", low()), "mid..low");
    assert_eq!(asks_facts_with(&mut m), None);
}

#[test]
fn why_the_branches_an_agent_made_cant_be_read_is_said_once() {
    let mut m = stacked_branch_fixture();
    let agent = name("obs-layout-4");
    m.track(&agent).inspection = Some(crate::fixtures::inspection(m.clock.mono()));
    let failed = || Cause::message("git timed out".into());
    let answered = |m: &mut Model, read: Result<Inspected, Cause>| {
        m.status = None;
        update(
            m,
            Msg::Inspected {
                name: agent.clone(),
                stacking: Stacking::default(),
                read,
                created: Err(failed()),
            },
        );
        m.status.as_ref().map(|s| s.text.clone())
    };
    let facts = || Ok(Inspected::of(crate::fixtures::unchanged()));
    assert_eq!(answered(&mut m, Err(failed())), None, "[3] says it");
    assert_eq!(
        answered(&mut m, facts()).as_deref(),
        Some("reading the branches made by obs-layout-4: git timed out")
    );
    assert_eq!(answered(&mut m, facts()), None);
}

/// On a branch whose pull request is onto `elsewhere`, which isn't fetched.
fn unfetched_parent_fixture() -> (Model, RepoRoot) {
    let mut m = stacked_branch_fixture();
    let agent = name("obs-layout-4");
    let root = crate::fixtures::root(&m);
    let child: BranchName = "feature-child".parse().expect("valid");
    let open = agent_core::pulls::PullRequestState::Open(agent_core::pulls::Maturity::Ready);
    let pull = make_test_pr(42, child.as_str(), "elsewhere", open);
    answer_pulls(&mut m, &root, vec![pull]);
    m.track(&agent).created_branches = vec![child.clone()];
    m.show_tab(ChangesTab::Branches);
    m.enter_changes();
    crate::fixtures::point_at_branch(&mut m, "feature-child");
    (m, root)
}

#[test]
fn a_branch_whose_parent_isnt_fetched_says_which_and_reads_nothing() {
    let (mut m, _) = unfetched_parent_fixture();
    assert!(m.hovered_document().is_none());
    let shown = crate::fixtures::painted(&mut m, (120, 40));
    assert!(shown.contains("elsewhere isn't fetched"), "{shown}");
    update(&mut m, key(KeyCode::Enter));
    assert_eq!(
        m.status.as_ref().map(|s| s.text.as_str()),
        Some("elsewhere not fetched")
    );
}

#[test]
fn a_comment_on_a_commit_is_sent_with_the_whole_sha() {
    let commit = commit("abc1234", "Fix");
    let whole = commit.sha.to_string();
    let line = crate::fixtures::line_info("a.rs", "+x", 1);
    let mut m = crate::fixtures::fleet(10);
    let agent = name("auth-refresh-2");
    let rev = Some(DiffRange::Commit(commit.sha).into());
    add_comment(&mut m, &agent, &[line], "No.", rev);
    let draft = m.draft(&agent);
    assert_eq!(draft[0].label(), "a.rs@abc1234:1");
    let sent = crate::review::review_message("", draft);
    assert!(sent.contains(&format!("a.rs@{whole}:1")), "{sent}");
}

#[test]
fn refs_that_were_never_read_are_asked_for_again_with_the_next_snapshot() {
    let mut m = stacked_branch_fixture();
    let root = crate::fixtures::root(&m);
    m.repo_refs.clear();
    assert!(asks_for_refs(&mut m, &root));
    on_repo_refs(&mut m, &root, Err(Cause::message("git timed out".into())));
    assert!(!asks_for_refs(&mut m, &root), "not on every tick");
    assert!(asks_for_refs_with_a_snapshot(&mut m, &root));
}

#[test]
fn a_link_that_could_not_be_opened_says_why() {
    let mut m = crate::fixtures::fleet(1);
    let link = crate::fixtures::link("https://github.com/acme/api/pull/41");
    update(
        &mut m,
        Msg::LinkOpened {
            link: link.clone(),
            result: Ok(()),
        },
    );
    assert!(m.status.is_none());
    update(
        &mut m,
        Msg::LinkOpened {
            link,
            result: Err(Cause::message("no browser".into())),
        },
    );
    assert_eq!(
        m.status.as_ref().map(|s| s.text.as_str()),
        Some("opening https://github.com/acme/api/pull/41: no browser")
    );
}

#[test]
fn a_branch_with_nothing_to_compare_with_says_so_and_reads_nothing() {
    let mut m = stacked_branch_fixture();
    let agent = name("obs-layout-4");
    let root = crate::fixtures::root(&m);
    let refs = edited_refs(&crate::fixtures::refs(["loose"]), |b| b.on_origin.clear());
    crate::fixtures::set_refs(&mut m, &root, refs);
    m.track(&agent).facts = None;
    m.track(&agent).created_branches = vec!["loose".parse().expect("valid")];
    m.show_tab(ChangesTab::Branches);
    m.enter_changes();
    crate::fixtures::point_at_branch(&mut m, "loose");
    assert!(matches!(
        m.hover(),
        Some(crate::document::Hover::Unbased(_, branch, Unbased::NoBase)) if branch.as_str() == "loose"
    ));
    assert!(m.hovered_document().is_none());

    let shown = crate::fixtures::painted(&mut m, (120, 40));
    assert!(shown.contains("nothing to compare with"), "{shown}");

    update(&mut m, key(KeyCode::Enter));
    assert!(m.place().drill().is_none());
    assert_eq!(
        m.status.as_ref().map(|s| s.text.as_str()),
        Some("loose has no base to compare with")
    );
}

#[test]
fn only_o_opens_a_pull_request_and_enter_drills_into_the_branch() {
    let mut m = stacked_branch_fixture();

    // On HEAD branch document: Enter on Link must NOT emit OpenUrl; explicit `o` does.
    m.size = ratatui::layout::Rect::new(0, 0, 120, 40);
    m.show_tab(ChangesTab::Branches);
    update(&mut m, key(KeyCode::Char('3')));
    assert!(matches!(m.hover(), Some(crate::document::Hover::Branch(_))));
    let rested = m.clock.after(crate::document::REST);
    let _ = tick_at(&mut m, rested);
    crate::fixtures::read_log(&mut m, vec![commit("abc1234", "Fix")]);
    crate::fixtures::painted(&mut m, (120, 40));
    // `0` focuses [0] Branch Inspector.
    let on_zero = update(&mut m, key(KeyCode::Char('0')));
    assert!(on_zero.iter().all(|e| !matches!(e, Effect::OpenUrl(_))));
    assert!(m.main_focused());
    assert!(matches!(
        m.panel,
        crate::model::Panel::Main(crate::model::Origin::Changes, None)
    ));
    assert_eq!(
        m.docs.lines().first().map(|l| &l.kind),
        Some(&crate::review::LineKind::Link(crate::fixtures::link(
            "https://github.com/acme/api/pull/41"
        )))
    );
    let on_enter = update(&mut m, key(KeyCode::Enter));
    assert!(
        on_enter.iter().all(|e| !matches!(e, Effect::OpenUrl(_))),
        "Enter on PR link must not open browser"
    );
    let on_o = update(&mut m, key(KeyCode::Char('o')));
    assert!(
        on_o.iter().any(
            |e| matches!(e, Effect::OpenUrl(u) if u.as_str() == "https://github.com/acme/api/pull/41")
        ),
        "o opens PR in browser"
    );

    // Esc back to [3] Branches, move to the branch on top of it, and Enter drills into its files.
    update(&mut m, key(KeyCode::Esc));
    assert!(!m.main_focused());
    crate::fixtures::point_at_branch(&mut m, "feature-child");
    assert!(!m.branch_is_head());
    assert!(matches!(
        m.hover(),
        Some(crate::document::Hover::RangeBranch(_))
    ));
    let on_o = update(&mut m, key(KeyCode::Char('o')));
    assert!(
        on_o.iter().any(
            |e| matches!(e, Effect::OpenUrl(u) if u.as_str() == "https://github.com/acme/api/pull/42")
        ),
        "o opens the selected branch's PR from [3]"
    );
    let on_enter = update(&mut m, key(KeyCode::Enter));
    assert!(on_enter.iter().all(|e| !matches!(e, Effect::OpenUrl(_))));
    assert!(matches!(
        m.place().drill(),
        Some(drill @ ChangesDrill::Range { .. }) if m.drill_label(drill) == "feature-child"
    ));
    assert_eq!(crate::fixtures::on_changes_row(&m), Some(0));
    assert!(matches!(
        m.hover(),
        Some(crate::document::Hover::Diff(k))
            if k.change.path == std::path::Path::new("src/child.rs")
    ));
    assert_eq!(
        commit_rev(&m),
        Some(crate::review::Rev::Branch(
            "feature-child".parse().expect("valid")
        ))
    );
    let sit = crate::keymap::Situation::of(&m);
    let hints = crate::keymap::footer(&sit, &crate::keymap::Spelling::default());
    assert!(hints.iter().all(|hint| hint.keys != "e"), "it says why not");
    let on_e = update(&mut m, key(KeyCode::Char('e')));
    assert!(on_e.into_iter().all(|e| !matches!(e, Effect::Edit(_))));
    assert_eq!(
        m.status.as_ref().map(|s| s.text.as_str()),
        Some("check out feature-child to edit its files")
    );

    // Esc pops drill back to Branches on the same row.
    update(&mut m, key(KeyCode::Esc));
    assert!(m.place().drill().is_none());
    assert_eq!(crate::fixtures::on_changes_row(&m), Some(1));
}

#[test]
fn commit_drill_previews_commit_file_diff_and_refuses_missing_file_on_e() {
    use agent_core::changes::{Change, Lines, TrackedState};
    let mut m = stacked_branch_fixture();
    let agent = name("obs-layout-4");
    m.show_tab(ChangesTab::Commits);
    update(&mut m, key(KeyCode::Char('3')));
    let commits = [("b8f2928", "Add OAuth login"), ("1111111", "Initial setup")];
    crate::fixtures::read_commits(&mut m, commits.map(|(sha, of)| commit(sha, of)).into());
    m.settle();
    update(&mut m, key(KeyCode::Char('j')));
    assert_eq!(crate::fixtures::on_changes_row(&m), Some(1));
    crate::fixtures::read_range(
        &mut m,
        &agent,
        DiffRange::Commit(sha("1111111")),
        vec![Change::tracked(
            "src/deleted.rs",
            Lines::Counted {
                added: 3,
                removed: 0,
            },
            TrackedState::Unstaged(agent_core::changes::Edit::Deleted),
        )],
    );
    update(&mut m, key(KeyCode::Enter));
    assert!(matches!(
        m.place().drill(),
        Some(ChangesDrill::Commit { commit: of, .. }) if of.sha == sha("1111111")
    ));
    assert!(matches!(
        m.hover(),
        Some(crate::document::Hover::Diff(k))
            if k.of.range() == Some(&DiffRange::Commit(sha("1111111")))
                && k.change.path == std::path::Path::new("src/deleted.rs")
    ));
    // `e` refuses because src/deleted.rs is marked deleted.
    let on_e = update(&mut m, key(KeyCode::Char('e')));
    assert!(on_e.into_iter().all(|e| !matches!(e, Effect::Edit(_))));
    assert_eq!(
        m.status.as_ref().map(|s| s.text.as_str()),
        Some("src/deleted.rs is not in the working tree")
    );
    // Esc pops back to Commits at row 1.
    update(&mut m, key(KeyCode::Esc));
    assert!(m.place().drill().is_none());
    assert_eq!(crate::fixtures::on_changes_row(&m), Some(1));
}

#[test]
fn the_branches_open_pull_requests_are_onto_are_asked_about_down_to_the_trunk() {
    use agent_core::pulls::{Maturity, PullRequestState};

    let mut m = stacked_branch_fixture();
    let root = crate::fixtures::root(&m);
    crate::fixtures::set_refs(
        &mut m,
        &root,
        crate::fixtures::refs(["errors", "old", "late", "early"]),
    );
    let br = |name: &str| name.parse::<BranchName>().expect("valid");
    let open = PullRequestState::Open(Maturity::Ready);
    let mut asked = |found: Vec<_>| {
        crate::fixtures::hear_pulls(&mut m, &root, found);
        let asks = list_pull_requests(&mut m, Duration::MAX / 4);
        asks.into_iter().find_map(|effect| match effect {
            Effect::ListPullRequests(ask) if ask.repo == root => Some(ask.with.branches),
            _ => None,
        })
    };
    asked(Vec::new());
    let mut found = vec![
        make_test_pr(37, "errors", "types", open),
        make_test_pr(5, "old", "older", crate::fixtures::MERGED),
        make_test_pr(45, "late", "early", open),
        make_test_pr(44, "early", "store", crate::fixtures::MERGED),
    ];
    let first = asked(found.clone()).expect("types is news");
    assert!(first.contains(&br("types")));
    assert!(!first.contains(&br("older")), "nothing open is on it");
    assert!(first.contains(&br("store")), "an open one is on early");
    found.push(make_test_pr(35, "types", "api", crate::fixtures::MERGED));
    let second = asked(found.clone()).expect("so is api");
    assert!(second.contains(&br("api")));
    found.push(make_test_pr(30, "api", "main", crate::fixtures::MERGED));
    assert_eq!(asked(found), None);
}

#[test]
fn branches_listed_in_another_order_are_no_news() {
    let mut m = stacked_branch_fixture();
    let root = crate::fixtures::root(&m);
    let mut names: Vec<String> = (10..80).map(|i| format!("b-{i}")).collect();
    let mut asked = |names: &[String]| {
        let refs = crate::fixtures::refs(names.iter().map(String::as_str));
        crate::fixtures::set_refs(&mut m, &root, refs);
        let asks = list_pull_requests(&mut m, Duration::MAX / 4);
        crate::fixtures::hear_pulls(&mut m, &root, Vec::new());
        asks.iter()
            .any(|e| matches!(e, Effect::ListPullRequests(ask) if ask.repo == root))
    };
    assert!(asked(&names));
    names.reverse();
    assert!(!asked(&names));
}

#[test]
fn forge_disabled_emits_no_pull_or_check_requests() {
    let mut m = stacked_branch_fixture();
    m.pulls.set_enabled(false);
    assert!(list_pull_requests(&mut m, Duration::ZERO).is_empty());
    m.show_tab(ChangesTab::Branches);
    update(&mut m, key(KeyCode::Char('3')));
    assert!(request_pull_checks(&mut m).is_empty());
    assert!(m.selected_branch_pr().is_none());
}

fn make_test_pr(
    number: u64,
    branch: &str,
    base: &str,
    state: agent_core::pulls::PullRequestState,
) -> agent_core::pulls::BranchPullRequest {
    agent_core::pulls::BranchPullRequest {
        state,
        ..crate::fixtures::stacked_pr(number, branch, base)
    }
}

fn branch_inspector_with_checks_and_threads() -> (Model, SessionName) {
    use agent_core::names::BranchName;
    use agent_core::pulls::{CheckState, Checks, Maturity, Partial, PullChecks, PullRequestState};

    let mut m = stacked_branch_fixture();
    let agent = name("obs-layout-4");
    let root = crate::fixtures::root(&m);
    let parent_br: BranchName = "parent-base".parse().expect("valid");
    let feature_br: BranchName = "feature".parse().expect("valid");
    let pr41_obj = make_test_pr(
        41,
        feature_br.as_str(),
        "parent-base",
        PullRequestState::Open(Maturity::Ready),
    );
    let pr41 = pr41_obj.pr.clone();
    crate::fixtures::list_pulls(
        &mut m,
        &root,
        vec![
            make_test_pr(40, parent_br.as_str(), "main", crate::fixtures::MERGED),
            pr41_obj,
        ],
    );
    crate::fixtures::read_checks(
        &mut m,
        &pr41,
        PullChecks {
            checks: Checks::Listed {
                left_out: 0,
                read: vec![crate::fixtures::check(
                    "unit-tests",
                    CheckState::Failing,
                    Some(crate::fixtures::link("https://ci.example/runs/41")),
                    Some("2 failed"),
                )],
            },
            threads: Partial::whole(vec![crate::fixtures::thread(
                "src/auth.rs",
                12,
                "alice",
                "Handle expired tokens",
                Some(crate::fixtures::link(
                    "https://github.com/acme/api/pull/41#discussion_r1",
                )),
            )]),
        },
    );
    m.size = ratatui::layout::Rect::new(0, 0, 120, 40);
    m.show_tab(ChangesTab::Branches);
    update(&mut m, key(KeyCode::Char('3')));
    let rested = m.clock.after(crate::document::REST);
    let _ = tick_at(&mut m, rested);
    crate::fixtures::read_log(&mut m, vec![commit("abc1234", "Fix")]);
    crate::fixtures::painted(&mut m, (120, 40));
    m.focus_document();
    m.refresh_reply();
    (m, agent)
}

#[test]
fn a_branchs_checks_and_threads_are_quoted_opened_and_copied() {
    use crate::model::{Overlay, Recipient};
    use crate::track::Compose;

    let (mut m, agent) = branch_inspector_with_checks_and_threads();
    let find_row = |m: &Model, pred: fn(&crate::review::LineKind) -> bool| {
        m.docs
            .lines()
            .iter()
            .position(|l| pred(&l.kind))
            .expect("expected row")
    };
    let check_idx = find_row(&m, |k| matches!(k, crate::review::LineKind::Check { .. }));
    let thread_idx = find_row(&m, |k| matches!(k, crate::review::LineKind::Thread { .. }));
    let compose_quote = |m: &Model| match m.tracked(&agent).and_then(|t| t.compose.as_ref()) {
        Some(Compose::Editing(content)) => content.quote().map(|q| q.as_str().to_string()),
        _ => None,
    };

    let cases = [
        (
            check_idx,
            "CI `unit-tests` (fail): 2 failed",
            "https://ci.example/runs/41",
            "https://ci.example/runs/41",
        ),
        (
            thread_idx,
            "Review (src/auth.rs:12) @alice: Handle expired tokens",
            "https://github.com/acme/api/pull/41#discussion_r1",
            "https://github.com/acme/api/pull/41#discussion_r1",
        ),
    ];
    for (idx, expected_quote, expected_copy, expected_url) in cases {
        m.diff_view.cursor = idx;
        m.refresh_reply();
        assert_eq!(
            crate::keymap::Situation::of(&m).reply,
            crate::keymap::Quoting::Yes
        );
        let on_enter = update(&mut m, key(KeyCode::Enter));
        assert!(on_enter.iter().all(|e| !matches!(e, Effect::OpenUrl(_))));
        let on_open = update(&mut m, key(KeyCode::Char('o')));
        assert!(
            on_open
                .iter()
                .any(|e| matches!(e, Effect::OpenUrl(u) if u.as_str() == expected_url))
        );
        let on_copy = update(&mut m, key(KeyCode::Char('y')));
        assert!(
            on_copy
                .iter()
                .any(|e| matches!(e, Effect::Copy(t) if t == expected_copy))
        );
        let _ = update(&mut m, key(KeyCode::Char('s')));
        assert!(matches!(
            &m.overlay,
            Overlay::Talk(Recipient::Agent(to)) if *to == agent
        ));
        assert_eq!(compose_quote(&m).as_deref(), Some(expected_quote));
        m.overlay = Overlay::None;
    }
}

#[test]
fn a_main_checkout_lists_the_local_branches_no_worktree_has() {
    let mut m = crate::fixtures::main_checkout_on_a_feature_branch();
    let root = crate::fixtures::root(&m);
    let here = ["main", "chore/enums", "fix-login", "old", "spike"];
    let refs = agent_core::testing::edited_refs(&crate::fixtures::refs(here), |b| {
        b.in_worktrees = ["chore/enums", "fix-login"]
            .map(|b| b.parse().expect("parses"))
            .into();
    });
    crate::fixtures::set_refs(&mut m, &root, refs);
    for (agent, listed) in [
        ("api", &["chore/enums", "old", "spike"][..]),
        ("auth", &["fix-login"]),
    ] {
        let (_, entry) = m
            .snapshot()
            .expect("loaded")
            .entry(&name(agent))
            .expect("there");
        let tree = m.branch_tree(entry).expect("built");
        let names: Vec<_> = tree.branches().iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, listed, "{agent}");
    }
}
