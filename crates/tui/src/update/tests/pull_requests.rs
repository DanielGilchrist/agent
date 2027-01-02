use super::*;
use crate::fixtures::open_pull_request;
use agent_core::pulls::{BranchPullRequest, Heard};

const AUTH_PR: &str = "https://github.com/acme/api/pull/69181";

fn fleet() -> Model {
    crate::fixtures::on_branches()
}

fn listed(m: &mut Model, repo: &str, found: Vec<BranchPullRequest>) {
    crate::fixtures::hear_pulls(m, &root(repo), found);
}

fn unlisted(m: &mut Model, repo: &str, kind: Unlisted, why: &str) {
    let heard = crate::fixtures::unlisted(kind, why);
    let repo = root(repo);
    update(m, Msg::PullRequests { repo, heard });
}

/// Every repo asked for, `api` answering with its open pull requests and
/// `web` with none.
fn indexed() -> Model {
    let mut m = fleet();
    assert_eq!(asked(&tick(&mut m)).len(), 2);
    listed(
        &mut m,
        "/src/api",
        vec![
            open_pull_request(69181, "fix-login", false, "Refresh tokens on 401"),
            open_pull_request(7, "main", true, "Docs from a fork"),
        ],
    );
    listed(&mut m, "/src/web", Vec::new());
    m
}

fn asked(effects: &[Effect]) -> Vec<String> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::ListPullRequests(ask) => Some(ask.repo.path().display().to_string()),
            _ => None,
        })
        .collect()
}

fn asked_branches(effects: &[Effect]) -> Vec<(String, Vec<String>)> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::ListPullRequests(ask) => Some((
                ask.repo.path().display().to_string(),
                ask.with.branches.iter().map(ToString::to_string).collect(),
            )),
            _ => None,
        })
        .collect()
}

fn auth_switched_to(m: &mut Model, branch: &str) {
    update(
        m,
        Msg::Snapshot(Ok((
            crate::fixtures::branches_with_auth_on(branch),
            Vec::new(),
        ))),
    );
}
fn lookups(effects: &[Effect]) -> Vec<(u64, Ticket)> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::LookUpBranch { pr, ticket } => Some((pr.number, *ticket)),
            _ => None,
        })
        .collect()
}

fn tick_after(m: &mut Model, after: Duration) -> Vec<Effect> {
    let at = m.clock.after(after);
    tick_at(m, at)
}

fn names(m: &Model, query: &str) -> Vec<String> {
    switcher_names(m, query)
        .iter()
        .map(ToString::to_string)
        .collect()
}

fn switcher_rows(m: &Model) -> Vec<SwitchRow> {
    match &m.overlay {
        Overlay::Switcher(switcher) => switcher::rows(m, switcher),
        _ => panic!("the switcher is open"),
    }
}

fn status(m: &Model) -> Option<String> {
    m.status.as_ref().map(|s| s.text.clone())
}

fn mins(n: u64) -> Duration {
    Duration::from_secs(n * 60)
}

#[test]
fn agents_are_found_by_their_branch() {
    let m = fleet();
    assert_eq!(names(&m, "invoices"), ["billing"]);
}

#[test]
fn agents_are_found_by_their_pull_requests_number_with_or_without_a_hash() {
    let m = indexed();
    assert_eq!(names(&m, "69181"), ["auth"]);
    assert_eq!(names(&m, "#69181"), ["auth"]);
    assert_eq!(names(&m, "#7"), ["review"], "a fork's is reviewed on pr/7");
}

#[test]
fn agents_are_found_by_their_pull_requests_title() {
    let m = indexed();
    assert_eq!(names(&m, "tokens on"), ["auth"]);
}

#[test]
fn a_name_match_outranks_a_branch_match_listed_before_it() {
    let m = fleet();
    assert_eq!(
        names(&m, "login"),
        ["login", "auth"],
        "auth sorts first by name but only its branch matches"
    );
}

#[test]
fn a_pasted_pull_request_link_selects_the_agent_on_its_branch_from_the_index() {
    let mut m = indexed();
    update(&mut m, key(KeyCode::Char(' ')));
    update(&mut m, Msg::Paste(AUTH_PR.into()));
    assert_eq!(
        lookups(&tick(&mut m)),
        [],
        "the index knows it, so nothing is looked up"
    );
    assert_eq!(
        switcher_rows(&m),
        [SwitchRow::Agent {
            name: name("auth"),
            field: switcher::SearchField::Url,
        }],
        "web's login is on a fix-login of another repo"
    );
    update(&mut m, key(KeyCode::Enter));
    assert!(matches!(m.overlay, Overlay::None));
    assert_eq!(selected(&m).as_deref(), Some("auth"));
}

#[test]
fn a_pull_request_the_index_lacks_is_looked_up_and_its_agent_selected() {
    let mut m = indexed();
    update(&mut m, key(KeyCode::Char(' ')));
    type_text(&mut m, "https://github.com/ACME/api/pull/900");
    let looked = lookups(&tick(&mut m));
    let [(900, ticket)] = looked.as_slice() else {
        panic!("one lookup of #900: {looked:?}");
    };
    assert!(matches!(
        switcher_rows(&m).as_slice(),
        [SwitchRow::Finding(pr)] if pr.number == 900
    ));
    assert_eq!(lookups(&tick(&mut m)), [], "asked once while it waits");
    update(
        &mut m,
        Msg::PullRequestBranch {
            ticket: *ticket,
            result: Ok(own_head("chore/invoices")),
        },
    );
    update(&mut m, key(KeyCode::Enter));
    assert_eq!(selected(&m).as_deref(), Some("billing"));
}

#[test]
fn a_looked_up_branch_prefers_the_agent_in_the_repo_the_index_says_hosts_it() {
    let mut m = indexed();
    update(&mut m, key(KeyCode::Char(' ')));
    type_text(&mut m, "https://github.com/acme/api/pull/901");
    let [(_, ticket)] = lookups(&tick(&mut m))[..] else {
        panic!("one lookup");
    };
    update(
        &mut m,
        Msg::PullRequestBranch {
            ticket,
            result: Ok(own_head("fix-login")),
        },
    );
    assert_eq!(
        switcher_rows(&m),
        [SwitchRow::Agent {
            name: name("auth"),
            field: switcher::SearchField::Url,
        }]
    );
}

#[test]
fn a_pull_request_no_agent_is_on_offers_to_check_it_out_in_the_form() {
    let mut m = indexed();
    update(&mut m, key(KeyCode::Char(' ')));
    type_text(&mut m, "https://github.com/acme/api/pull/902");
    let [(_, ticket)] = lookups(&tick(&mut m))[..] else {
        panic!("one lookup");
    };
    update(
        &mut m,
        Msg::PullRequestBranch {
            ticket,
            result: Ok(own_head("nobody/has-this")),
        },
    );
    assert!(matches!(
        switcher_rows(&m).as_slice(),
        [SwitchRow::Checkout(pr)] if pr.number == 902
    ));
    update(&mut m, key(KeyCode::Enter));
    let Overlay::New(form) = &m.overlay else {
        panic!("the checkout form opens");
    };
    assert_eq!(form.kind, FormKind::Checkout);
    assert_eq!(form.task, "https://github.com/acme/api/pull/902");
}

#[test]
fn a_failed_lookup_still_offers_the_checkout() {
    let mut m = fleet();
    update(&mut m, key(KeyCode::Char(' ')));
    type_text(&mut m, "https://github.com/acme/api/pull/903");
    let [(_, ticket)] = lookups(&tick(&mut m))[..] else {
        panic!("one lookup");
    };
    update(
        &mut m,
        Msg::PullRequestBranch {
            ticket,
            result: Err(Cause::message("offline".into())),
        },
    );
    assert!(matches!(
        switcher_rows(&m).as_slice(),
        [SwitchRow::Checkout(pr)] if pr.number == 903
    ));
}

#[test]
fn a_failed_listing_leaves_search_on_local_fields_and_says_so_once_per_kind() {
    let mut m = fleet();
    assert_eq!(asked(&tick(&mut m)).len(), 2);
    unlisted(
        &mut m,
        "/src/api",
        Unlisted::Unreachable,
        "error connecting",
    );
    assert!(
        status(&m).is_some_and(|s| s.contains("error connecting")),
        "{:?}",
        status(&m)
    );
    m.status = None;
    unlisted(
        &mut m,
        "/src/web",
        Unlisted::Unreachable,
        "error connecting",
    );
    assert_eq!(status(&m), None, "the same kind isn't said again");
    assert_eq!(names(&m, "invoices"), ["billing"]);
    assert_eq!(names(&m, "69181"), Vec::<String>::new());
}

#[test]
fn a_repo_not_on_the_forge_says_nothing() {
    let mut m = fleet();
    tick(&mut m);
    unlisted(
        &mut m,
        "/src/api",
        Unlisted::NotHosted,
        "no git remotes found",
    );
    assert_eq!(status(&m), None);
}

#[test]
fn missing_or_unauthenticated_forge_tool_says_nothing() {
    for kind in [Unlisted::NoTool, Unlisted::Unauthenticated] {
        let mut m = fleet();
        tick(&mut m);
        unlisted(&mut m, "/src/api", kind, "gh auth login");
        assert_eq!(status(&m), None);
    }
}

#[test]
fn pull_requests_are_listed_at_a_slow_cadence_and_again_when_the_switcher_opens_on_stale_ones() {
    let mut m = indexed();
    assert_eq!(asked(&tick_after(&mut m, mins(1))), Vec::<String>::new());
    assert_eq!(
        asked(&update(&mut m, key(KeyCode::Char(' ')))),
        Vec::<String>::new(),
        "a minute old is fresh enough to open on"
    );
    update(&mut m, key(KeyCode::Esc));

    tick_after(&mut m, mins(2));
    assert_eq!(
        asked(&update(&mut m, key(KeyCode::Char(' ')))),
        ["/src/api", "/src/web"],
        "three minutes old is stale to open on"
    );
    assert_eq!(
        asked(&update(&mut m, key(KeyCode::Esc))),
        Vec::<String>::new()
    );
    assert_eq!(
        asked(&update(&mut m, key(KeyCode::Char(' ')))),
        Vec::<String>::new(),
        "not asked again while asking"
    );
    assert_eq!(names(&m, "#69181"), ["auth"], "kept while asking");
    listed(&mut m, "/src/api", Vec::new());
    listed(&mut m, "/src/web", Vec::new());
    update(&mut m, key(KeyCode::Esc));

    assert_eq!(asked(&tick_after(&mut m, mins(4))), Vec::<String>::new());
    assert_eq!(
        asked(&tick_after(&mut m, mins(1))),
        ["/src/api", "/src/web"],
        "five minutes after the last answer"
    );
}

#[test]
fn a_late_answer_for_a_repo_not_being_asked_about_is_dropped() {
    let mut m = indexed();
    listed(
        &mut m,
        "/src/web",
        vec![open_pull_request(1, "fix-login", false, "stray")],
    );
    assert_eq!(names(&m, "stray"), Vec::<String>::new());
}

#[test]
fn each_repo_is_asked_about_the_branches_its_agents_are_on_and_no_detached_head() {
    let mut m = fleet();
    assert_eq!(
        asked_branches(&tick(&mut m)),
        [
            (
                "/src/api".to_string(),
                vec![
                    "chore/invoices".to_string(),
                    "fix-login".to_string(),
                    "pr/7".to_string()
                ]
            ),
            ("/src/web".to_string(), vec!["fix-login".to_string()]),
        ]
    );
}

#[test]
fn a_merged_pull_request_is_found_and_its_link_selects_the_agent() {
    let mut m = fleet();
    tick(&mut m);
    listed(
        &mut m,
        "/src/api",
        vec![crate::fixtures::pull_request(
            69181,
            "fix-login",
            false,
            crate::fixtures::MERGED,
            "Refresh tokens on 401",
        )],
    );
    assert_eq!(names(&m, "#69181"), ["auth"]);
    update(&mut m, key(KeyCode::Char(' ')));
    update(&mut m, Msg::Paste(AUTH_PR.into()));
    assert_eq!(lookups(&tick(&mut m)), [], "the index knows it");
    update(&mut m, key(KeyCode::Enter));
    assert_eq!(selected(&m).as_deref(), Some("auth"));
}

#[test]
fn a_repo_is_asked_again_when_its_agents_branches_change_but_not_while_asking() {
    let mut m = fleet();
    tick(&mut m);
    auth_switched_to(&mut m, "fix-logout");
    assert_eq!(
        asked(&tick(&mut m)),
        Vec::<String>::new(),
        "not asked again while asking"
    );
    listed(&mut m, "/src/api", Vec::new());
    listed(&mut m, "/src/web", Vec::new());
    assert_eq!(
        asked_branches(&tick(&mut m)),
        [(
            "/src/api".to_string(),
            vec![
                "chore/invoices".to_string(),
                "fix-logout".to_string(),
                "pr/7".to_string()
            ]
        )],
        "the answer was about fix-login, so only api is asked again"
    );
    listed(
        &mut m,
        "/src/api",
        vec![open_pull_request(69200, "fix-logout", false, "Log out")],
    );
    assert_eq!(names(&m, "#69200"), ["auth"]);
    assert_eq!(asked(&tick(&mut m)), Vec::<String>::new());
}

fn api_ask(effects: &[Effect]) -> Option<Vec<String>> {
    let mut asked = asked_branches(effects).into_iter();
    asked.find_map(|(repo, branches)| (repo == "/src/api").then_some(branches))
}

fn fetched(m: &mut Model, on_origin: &[(&str, &str)]) {
    use agent_core::testing::{edited_refs, remote_branch};

    let refs = crate::fixtures::refs(["fix-login", "main", "chore/invoices"]);
    let on_origin = on_origin.iter().map(|(name, tip)| remote_branch(name, tip));
    let refs = edited_refs(&refs, |b| b.on_origin = on_origin.collect());
    let (repo, result) = (root("/src/api"), Ok(refs));
    update(m, Msg::RepoRefs { repo, result });
}

#[test]
fn a_repo_is_asked_again_once_its_branches_on_origin_changed_even_while_asking() {
    let answered = |m: &mut Model| listed(m, "/src/api", Vec::new());
    let mut m = indexed();
    fetched(&mut m, &[("main", "a1"), ("fix-login", "b1")]);
    assert!(
        api_ask(&tick(&mut m)).is_some(),
        "asked before they were read"
    );
    answered(&mut m);
    assert_eq!(api_ask(&tick(&mut m)), None, "nothing moved");

    fetched(&mut m, &[("main", "a2"), ("fix-login", "b1")]);
    assert!(api_ask(&tick(&mut m)).is_some(), "main moved");

    fetched(&mut m, &[("main", "a2")]);
    assert_eq!(api_ask(&tick(&mut m)), None, "not while asking");
    answered(&mut m);
    assert!(api_ask(&tick(&mut m)).is_some(), "fix-login went meanwhile");
    answered(&mut m);
    assert_eq!(api_ask(&tick(&mut m)), None);
}

#[test]
fn a_failed_ask_waits_whatever_is_fetched_and_however_often_the_user_comes_back() {
    let mut m = indexed();
    fetched(&mut m, &[("main", "a1")]);
    assert!(api_ask(&tick(&mut m)).is_some());
    unlisted(&mut m, "/src/api", Unlisted::RateLimited, "slow down");
    fetched(&mut m, &[("main", "a2")]);
    come_back(&mut m);
    let second = Duration::from_secs(1);
    let early = tick_after(&mut m, PULLS_REFRESH.saturating_sub(second));
    assert_eq!(api_ask(&early), None);
    assert!(api_ask(&tick_after(&mut m, second)).is_some());
}

fn come_back(m: &mut Model) {
    update(m, Msg::Focus(TerminalFocus::Unfocused));
    update(m, Msg::Focus(TerminalFocus::Focused));
}

#[test]
fn coming_back_to_the_terminal_asks_again_about_the_selected_repo_alone() {
    let second = Duration::from_secs(1);
    let almost = switcher::PULLS_STALE_ON_RETURN.saturating_sub(second);
    let none = Vec::<String>::new();

    let mut m = indexed();
    update(&mut m, Msg::Focus(TerminalFocus::Focused));
    let later = tick_after(&mut m, switcher::PULLS_STALE_ON_RETURN);
    assert_eq!(asked(&later), none, "it never left");
    come_back(&mut m);
    assert_eq!(asked(&tick(&mut m)), ["/src/api"]);

    come_back(&mut m);
    assert_eq!(asked(&tick(&mut m)), none, "not while asking");
    listed(&mut m, "/src/api", Vec::new());
    assert_eq!(asked(&tick_after(&mut m, almost)), none, "just answered");
    assert_eq!(asked(&tick_after(&mut m, second)), ["/src/api"]);

    listed(&mut m, "/src/api", Vec::new());
    let later = tick_after(&mut m, switcher::PULLS_STALE_ON_RETURN);
    assert_eq!(asked(&later), none, "once for each time back");
}

#[test]
fn coming_back_with_a_repos_own_row_selected_asks_about_it() {
    let mut m = indexed();
    for _ in 0..50 {
        if matches!(m.selected(), Some((_, None))) {
            break;
        }
        update(&mut m, key(KeyCode::Up));
    }
    let (repo, entry) = m.selected().expect("selected");
    assert!(entry.is_none(), "on the row of a repo");
    let repo = repo
        .key()
        .root()
        .expect("root")
        .path()
        .display()
        .to_string();
    tick_after(&mut m, switcher::PULLS_STALE_ON_RETURN);
    come_back(&mut m);
    assert_eq!(asked(&tick(&mut m)), [repo]);
}

#[test]
fn a_forge_that_wasnt_reached_is_asked_again_sooner_and_other_failures_wait() {
    for (kind, wait) in [
        (Unlisted::Unreachable, switcher::PULLS_RETRY),
        (Unlisted::Unreadable, PULLS_REFRESH),
        (Unlisted::NoAccess, PULLS_REFRESH),
        (Unlisted::RateLimited, PULLS_REFRESH),
        (Unlisted::NotHosted, PULLS_REFRESH),
        (Unlisted::NoTool, PULLS_REFRESH),
        (Unlisted::Unauthenticated, PULLS_REFRESH),
    ] {
        let mut m = fleet();
        tick(&mut m);
        let second = Duration::from_secs(1);
        for _ in 0..3 {
            unlisted(&mut m, "/src/api", kind, "failed");
            let early = tick_after(&mut m, wait.saturating_sub(second));
            assert_eq!(api_ask(&early), None, "{kind:?}");
            assert!(api_ask(&tick_after(&mut m, second)).is_some(), "{kind:?}");
        }
    }
}

#[test]
fn what_was_answered_of_a_failed_list_is_kept_and_the_rest_isnt_taken_as_having_none() {
    let [invoices, login, fork]: [BranchName; 3] =
        ["chore/invoices", "fix-login", "pr/7"].map(|b| b.parse().expect("parses"));
    let api = root("/src/api");
    let answer = |m: &mut Model, about: &[&BranchName], found| {
        let heard = Heard {
            about: about.iter().copied().cloned().collect(),
            found,
            ..crate::fixtures::unlisted(Unlisted::Unreachable, "offline")
        };
        let repo = root("/src/api");
        update(m, Msg::PullRequests { repo, heard });
    };
    let mut m = indexed();
    assert!(api_ask(&tick_after(&mut m, PULLS_REFRESH)).is_some());
    let sent = open_pull_request(12, "chore/invoices", false, "Send invoices");
    answer(&mut m, &[&invoices, &fork], vec![sent]);
    let number = |branch| m.pulls.for_branch(&api, branch).map(|p| p.pr.number);
    assert_eq!(number(&invoices), Some(12), "answered now");
    assert_eq!(number(&login), Some(69181), "answered before");
    assert_eq!(number(&fork), None);
    assert!(m.pulls.has_none_for(&api, &fork), "answered with none");

    let mut m = fleet();
    tick(&mut m);
    answer(&mut m, &[&invoices], Vec::new());
    assert!(m.pulls.has_none_for(&api, &invoices));
    assert!(!m.pulls.has_none_for(&api, &login), "never answered");
    let said = status(&m).expect("why the rest weren't");
    assert!(
        said.starts_with("reading the pull requests of api: "),
        "{said}"
    );
    let retry = tick_after(&mut m, switcher::PULLS_RETRY);
    assert!(api_ask(&retry).is_some(), "though some were answered");
}

#[test]
fn a_second_answer_leaves_what_the_first_said() {
    let mut m = indexed();
    listed(&mut m, "/src/api", Vec::new());
    assert_eq!(names(&m, "#69181"), ["auth"]);
}

#[test]
fn every_local_branch_is_asked_about_at_once_only_in_a_repo_with_a_session_or_the_cursor() {
    let repos = ["/src/api", "/src/web"];
    let local: Vec<String> = (1000..1600).map(|i| format!("a-{i}")).collect();
    let with = |sessions| {
        let on_fix = |path: &str| RepoWorktrees {
            main: crate::fixtures::on_branch(path, "fix"),
            linked: vec![crate::fixtures::on_branch(&format!("{path}-idle"), "idle")],
        };
        let observation = Observation {
            sessions: agent_core::testing::standing(sessions),
            repos: repos.map(|path| (root(path), on_fix(path))).into(),
            ..Observation::default()
        };
        let layout = Layout::new("/w".into()).expect("absolute");
        let (snapshot, _) = assemble(&observation, &layout, &[], agent_core::testing::NAME_LIMIT);
        let mut m = crate::fixtures::model("/elsewhere");
        update(&mut m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
        for repo in repos {
            let refs = crate::fixtures::refs(local.iter().map(String::as_str));
            crate::fixtures::set_refs(&mut m, &root(repo), refs);
        }
        m.set_cursor(Cursor::Entry(name("web")));
        m
    };
    let every = |asked: &[String]| local.iter().all(|b| asked.contains(b));
    let live = crate::fixtures::live("api", "/src/api");
    assert!(every(
        &api_ask(&tick(&mut with(vec![live]))).expect("asked")
    ));

    let mut m = with(Vec::new());
    let checked_out = api_ask(&tick(&mut m)).expect("asked");
    assert!(checked_out.contains(&"fix".to_string()) && !every(&checked_out));
    listed(&mut m, "/src/api", Vec::new());
    m.set_cursor(Cursor::Entry(name("api")));
    assert!(every(&api_ask(&tick(&mut m)).expect("asked again")));
}
