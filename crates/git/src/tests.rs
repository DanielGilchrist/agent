use super::*;
use agent_core::ops::{
    BranchChoices, ListedBranches, Selected, Services, delete_selected, list_branches,
};
use agent_core::testing::{World, local_branch, remote_branch, sha};

fn at(dir: &Path) -> model::Checkout {
    model::Checkout::Main(RepoRoot::new(dir.to_path_buf()).expect("absolute"))
}

fn branch(name: &str) -> BranchName {
    name.parse().expect("parses")
}

fn node(number: u64, branch: &str, state: &str, cross: bool) -> String {
    format!(
        r#"{{"number":{number},"title":"T {number}","url":"https://github.com/acme/api/pull/{number}","state":"{state}","isCrossRepository":{cross},"headRefName":"{branch}","headRefOid":"{number:0>40}","headRef":null}}"#
    )
}

fn output(code: i32, stdout: String, stderr: &str) -> Output {
    use std::os::unix::process::ExitStatusExt;

    Output {
        status: std::process::ExitStatus::from_raw(code << 8),
        stdout: stdout.into_bytes(),
        stderr: stderr.into(),
    }
}

#[test]
fn a_query_asks_for_each_head_branch_by_variable_and_each_pr_branch_by_number() {
    let query = BranchQuery::of(
        &[branch("fix-login"), branch("pr/7"), branch("123")],
        Stacks::Unknown,
    );
    assert_eq!(
        query.variables,
        [
            ("b0".to_string(), "fix-login".to_string()),
            ("b2".to_string(), "123".to_string())
        ]
    );
    assert!(
        query
            .text
            .starts_with("query($owner: String!, $name: String!, $b0: String!, $b2: String!) { repository(owner: $owner, name: $name) { "),
        "{}",
        query.text
    );
    assert!(
        query.text.contains(&format!(
            "b0: pullRequests(headRefName: $b0, first: 10, orderBy: {{field: CREATED_AT, direction: DESC}}, states: [OPEN, MERGED, CLOSED]) {{ nodes {{ {PULL_FIELDS} }} }}"
        )),
        "{}",
        query.text
    );
    assert!(
        query
            .text
            .contains(&format!("b1: pullRequest(number: 7) {{ {PULL_FIELDS} }}")),
        "{}",
        query.text
    );
}

#[test]
fn a_pr_branch_past_what_github_numbers_is_not_asked_about() {
    let query = BranchQuery::of(&[branch("pr/99999999999")], Stacks::Unknown);
    assert!(!query.text.contains("b0"), "{}", query.text);
}

#[test]
fn branches_are_asked_about_in_chunks() {
    let branches: Vec<BranchName> = (0..=BRANCHES_PER_QUERY)
        .map(|i| branch(&format!("b-{i}")))
        .collect();
    let chunks: Vec<BranchQuery> = branches
        .chunks(BRANCHES_PER_QUERY)
        .map(|chunk| BranchQuery::of(chunk, Stacks::Unknown))
        .collect();
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].variables.len(), BRANCHES_PER_QUERY);
    assert_eq!(
        chunks[1].variables,
        [("b0".to_string(), format!("b-{BRANCHES_PER_QUERY}"))]
    );
}

#[test]
fn each_branch_gets_its_open_pull_request_over_a_newer_merged_one() {
    let text = format!(
        r#"{{"data":{{"repository":{{"b0":{{"nodes":[{},{}]}},"b1":{{"nodes":[]}},"b2":{{"nodes":[{},{}]}}}}}}}}"#,
        node(20, "fix", "MERGED", false),
        node(10, "fix", "OPEN", false),
        node(31, "old", "CLOSED", false),
        node(30, "old", "MERGED", false),
    );
    let found = parse_branch_pull_requests(&text, &[branch("fix"), branch("none"), branch("old")])
        .expect("parses");
    let got: Vec<(u64, PullRequestState)> = found.iter().map(|p| (p.pr.number, p.state)).collect();
    assert_eq!(
        got,
        [
            (10, PullRequestState::Open(Maturity::Ready)),
            (31, PullRequestState::Closed(HeadSince::Gone)),
        ],
        "with none open, the newest"
    );
    assert_eq!(found[0].title, "T 10");
    assert_eq!(found[0].pr.slug(), "acme/api");
}

#[test]
fn a_pull_request_in_a_stack_links_its_page() {
    let stacked = |stack: &str| node(41, "fix", "OPEN", false).replacen('{', stack, 1);
    for (node, link) in [
        (
            stacked(r#"{"stack":{"number":7},"#),
            Some("https://github.com/acme/api/stack/7"),
        ),
        (stacked(r#"{"stack":null,"#), None),
        (stacked("{"), None),
    ] {
        let text = format!(r#"{{"data":{{"repository":{{"b0":{{"nodes":[{node}]}}}}}}}}"#);
        let found = parse_branch_pull_requests(&text, &[branch("fix")]).expect("parses");
        assert_eq!(found[0].stack.as_ref().map(WebLink::as_str), link);
    }
}

#[test]
fn a_server_that_doesnt_know_stacks_is_asked_without_them_from_then_on() {
    use std::cell::RefCell;

    let asked = RefCell::new(Vec::new());
    let ask = |query: &BranchQuery| {
        let stacks = query.text.contains(STACK_FIELD);
        asked.borrow_mut().push(stacks);
        Ok(if stacks {
            let refusal = r#"{"errors":[{"path":["query","repository","b0","nodes","stack"],"extensions":{"code":"undefinedField","typeName":"PullRequest","fieldName":"stack"},"message":"Field 'stack' doesn't exist on type 'PullRequest'"}]}"#;
            output(1, refusal.into(), "")
        } else {
            let fix = node(41, "fix", "OPEN", false);
            output(
                0,
                format!(r#"{{"data":{{"repository":{{"b0":{{"nodes":[{fix}]}}}}}}}}"#),
                "",
            )
        })
    };
    let github = GitHub::default();
    let api = RepoRoot::new("/src/api".into()).expect("absolute");
    for _ in 0..2 {
        let found = github.pulls_of(&api, &[branch("fix")], ask);
        assert_eq!(found.expect("lists").len(), 1);
    }
    assert_eq!(asked.take(), [true, false, false]);
    let web = RepoRoot::new("/src/web".into()).expect("absolute");
    github.pulls_of(&web, &[branch("fix")], ask).expect("lists");
    assert_eq!(asked.take(), [true, false], "another repo can be elsewhere");
}

#[test]
fn parses_draft_closed_base_review_and_checks_rollup() {
    let text = r#"{"data":{"repository":{
            "b0":{"nodes":[{
                "number":41,"title":"OAuth","url":"https://github.com/acme/api/pull/41",
                "state":"OPEN","isDraft":true,"isCrossRepository":false,
                "headRefName":"feat/oauth","headRefOid":"a100000000000000000000000000000000000000","baseRefName":"feat/base",
                "reviewDecision":"CHANGES_REQUESTED",
                "additions":120,"deletions":45,
                "commits":{"nodes":[{"commit":{"statusCheckRollup":{"state":"FAILURE"}}}]}
            }]},
            "b1":{"nodes":[{
                "number":42,"title":"Old draft","url":"https://github.com/acme/api/pull/42",
                "state":"CLOSED","isDraft":true,"isCrossRepository":false,
                "headRefName":"feat/old","headRef":null,"headRefOid":"b200000000000000000000000000000000000000","baseRefName":"main",
                "reviewDecision":null,
                "commits":{"nodes":[{"commit":{"statusCheckRollup":null}}]}
            }]}
        }}}"#;
    let found = parse_branch_pull_requests(text, &[branch("feat/oauth"), branch("feat/old")])
        .expect("parses");
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].state, PullRequestState::Open(Maturity::Draft));
    assert_eq!(found[0].base, Some(branch("feat/base")));
    assert_eq!(found[0].head_sha, sha("a1"));
    assert_eq!(found[0].review, Some(ReviewDecision::ChangesRequested));
    assert_eq!(found[0].checks, Some(ChecksRollup::Failing));
    assert_eq!(
        found[1].state,
        PullRequestState::Closed(HeadSince::Gone),
        "closed draft stays Closed"
    );
    assert_eq!(found[1].checks, None);
}

fn left_out(checks: &Checks) -> usize {
    match checks {
        Checks::Listed { left_out, .. } => *left_out,
        Checks::Forbidden => panic!("they can be read"),
    }
}

#[test]
fn parses_individual_check_runs_and_status_contexts() {
    let text = r#"{"data":{"repository":{"pullRequest":{"commits":{"nodes":[{"commit":{"statusCheckRollup":{"contexts":{
            "totalCount":52,
            "nodes":[
                {"__typename":"CheckRun","name":"test-unit","status":"COMPLETED","conclusion":"FAILURE","detailsUrl":"https://ci/1","title":"2 failed"},
                {"__typename":"CheckRun","name":"clippy","status":"IN_PROGRESS","conclusion":null,"detailsUrl":"","title":""},
                {"__typename":"CheckRun","name":"docs","status":"COMPLETED","conclusion":"SKIPPED","detailsUrl":"file:///Applications/Calculator.app","title":null},
                {"__typename":"CheckRun","name":"e2e","status":"COMPLETED","conclusion":"CANCELLED","detailsUrl":"","title":null},
                {"__typename":"CheckRun","name":"old","status":"COMPLETED","conclusion":"STALE","detailsUrl":"","title":null},
                {"__typename":"StatusContext","context":"deploy","state":"SUCCESS","targetUrl":"https://ci/2","description":"ok"},
                {"__typename":"StatusContext","context":"empty-url","state":"PENDING","targetUrl":"","description":""}
            ]
        }}}}]}}}}}"#;
    let checks = parse_pull_request(text).expect("parses").checks;
    assert_eq!((checks.read().len(), left_out(&checks)), (7, 45));
    let read: Vec<_> = checks
        .read()
        .iter()
        .map(|c| (c.state, c.url.as_ref().map(WebLink::as_str)))
        .collect();
    assert_eq!(
        read,
        [
            (CheckState::Failing, Some("https://ci/1")),
            (CheckState::Pending, None),
            (CheckState::Neutral, None),
            (CheckState::Failing, None),
            (CheckState::Pending, None),
            (CheckState::Passing, Some("https://ci/2")),
            (CheckState::Pending, None),
        ],
        "a link that is empty or no web link is none"
    );
    assert_eq!(checks.read()[0].summary.as_deref(), Some("2 failed"));
}

/// What a token that isn't allowed the checks gets, one error a place.
fn forbidden(data: &str, paths: &[&str]) -> String {
    let errors: Vec<String> = paths
        .iter()
        .map(|path| {
            format!(
                r#"{{"type":"FORBIDDEN","path":{path},"extensions":{{"saml_failure":false}},"locations":[{{"line":1,"column":300}}],"message":"Resource not accessible by personal access token"}}"#
            )
        })
        .collect();
    format!(r#"{{"data":{data},"errors":[{}]}}"#, errors.join(","))
}

#[test]
fn a_list_whose_checks_cant_be_read_keeps_its_pull_requests() {
    let pull = |number, branch, checks: &str| {
        let commits = format!(
            r#"{{"commits":{{"nodes":[{{"commit":{{"statusCheckRollup":{checks}}}}}]}},"reviewDecision":"APPROVED","#
        );
        node(number, branch, "OPEN", branch == "main").replacen('{', &commits, 1)
    };
    let data = format!(
        r#"{{"repository":{{"b0":{{"nodes":[{},{}]}},"b1":{},"b2":{{"nodes":[{}]}}}}}}"#,
        pull(9, "other", "null"),
        pull(1, "fix", "null"),
        pull(7, "main", "null"),
        pull(3, "tidy", "null"),
    );
    let first = r#"["repository","b0","nodes",1,"commits","nodes",0,"commit","statusCheckRollup"]"#;
    let second = r#"["repository","b1","commits","nodes",0,"commit","statusCheckRollup"]"#;
    let branches = ["fix", "pr/7", "tidy"].map(branch);
    let text = forbidden(&data, &[first, second]);
    let out = output(
        1,
        text,
        "gh: Resource not accessible by personal access token",
    );
    let found = read_branch_pull_requests(&out, &branches).expect("lists");
    let read: Vec<_> = found.iter().map(|p| (p.pr.number, p.checks)).collect();
    let hidden = Some(ChecksRollup::Forbidden);
    assert_eq!(read, [(1, hidden), (7, hidden), (3, None)]);
    assert_eq!(found[0].title, "T 1");
    assert_eq!(found[0].review, Some(ReviewDecision::Approved));

    for elsewhere in [
        r#"["repository","b0","nodes",1,"reviewDecision"]"#,
        r#"["repository"]"#,
        "null",
    ] {
        let text = forbidden(&data, &[first, elsewhere]);
        let read = parse_branch_pull_requests(&text, &branches);
        assert!(read.is_err(), "{elsewhere}");
    }
}

#[test]
fn threads_are_read_when_the_checks_cant_be() {
    let pull = |rollup: &str| {
        format!(
            r#"{{"repository":{{"pullRequest":{{"commits":{{"nodes":[{{"commit":{{"statusCheckRollup":{rollup}}}}}]}},"reviewThreads":{{"totalCount":1,"pageInfo":{{"hasNextPage":false,"endCursor":"c"}},"nodes":[{{"isResolved":false,"path":"a.rs","line":3,"comments":{{"nodes":[{{"author":{{"login":"alice"}},"body":"Why?","url":"https://github.com/acme/api/pull/1#discussion_r1"}}]}}}}]}}}}}}}}"#
        )
    };
    let at = |rest: &str| {
        format!(
            r#"["repository","pullRequest","commits","nodes",0,"commit","statusCheckRollup"{rest}]"#
        )
    };
    let each = r#"{"contexts":{"totalCount":2,"nodes":[null,{"__typename":"StatusContext","context":"ci","state":"SUCCESS"}]}}"#;
    for (rollup, rest) in [("null", ""), (each, r#","contexts","nodes",0"#)] {
        let text = forbidden(&pull(rollup), &[&at(rest)]);
        let out = output(
            1,
            text,
            "gh: Resource not accessible by personal access token",
        );
        let pr = read_answer(&out, parse_pull_request).expect("reads");
        assert_eq!(pr.checks, Checks::Forbidden, "{rest}");
        let threads = ThreadPage::of(&pr.fields).expect("parses").threads;
        assert_eq!(threads.len(), 1, "{rest}");
    }
    let threads = r#"["repository","pullRequest","reviewThreads"]"#;
    let refused = parse_pull_request(&forbidden(&pull("null"), &[&at(""), threads]));
    assert!(refused.is_err());
}

#[test]
fn what_was_answered_is_kept_when_asking_about_more_branches_fails() {
    let branches: Vec<BranchName> = (0..150).map(|i| branch(&format!("b-{i}"))).collect();
    let api = RepoRoot::new("/src/api".into()).expect("absolute");
    let offline = "error connecting to api.github.com";
    let failed_alone = r#"{"data":null,"errors":[{"message":"Something went wrong"}]}"#;
    let hidden = r#"{"data":{"repository":null},"errors":[{"type":"NOT_FOUND","path":["repository"],"message":"Could not resolve to a Repository"}]}"#;
    let limited = r#"{"errors":[{"type":"RATE_LIMITED","message":"slow down"}]}"#;
    for (says, stderr, kind, answered) in [
        ("", offline, Unlisted::Unreachable, 50),
        (
            failed_alone,
            "gh: Something went wrong",
            Unlisted::Unreadable,
            100,
        ),
        (hidden, "gh: Could not resolve", Unlisted::NoAccess, 50),
        (limited, "gh: slow down", Unlisted::RateLimited, 50),
    ] {
        let ask = |query: &BranchQuery| {
            let first = query.variables[0].1.as_str();
            Ok(if first == "b-50" {
                output(1, says.into(), stderr)
            } else {
                let pull = node(41, first, "OPEN", false);
                let data = format!(r#"{{"repository":{{"b0":{{"nodes":[{pull}]}}}}}}"#);
                output(0, format!(r#"{{"data":{data}}}"#), "")
            })
        };
        let heard = GitHub::default().every_pull_of(&api, &branches, ask);
        assert_eq!(heard.failed.map(|why| why.kind), Some(kind));
        assert_eq!(heard.about.len(), answered, "{kind:?}");
        assert_eq!(heard.found.len(), answered / BRANCHES_PER_QUERY);
        assert!(!heard.about.contains(&branches[50]));
    }

    let asked = std::cell::Cell::new(0);
    let heard = GitHub::default().every_pull_of(&api, &branches, |_| {
        asked.set(asked.get() + 1);
        Ok(match asked.get() {
            1 => output(1, failed_alone.into(), "gh: Something went wrong"),
            _ => output(1, String::new(), offline),
        })
    });
    assert_eq!(asked.get(), 2, "going offline after one failed stops it");
    assert!(heard.about.is_empty());
    let ended_by = heard.failed.map(|why| why.kind);
    assert_eq!(ended_by, Some(Unlisted::Unreachable));
}

#[test]
fn a_pull_request_answer_with_graphql_errors_or_no_pull_request_is_refused() {
    let with_errors = r#"{"errors":[{"type":"FORBIDDEN","message":"rate limited"}],"data":{"repository":{"pullRequest":null}}}"#;
    let err = parse_pull_request(with_errors).expect_err("GraphQL error must fail");
    assert!(err.contains("rate limited"));

    let missing_pr = r#"{"data":{"repository":{"pullRequest":null}}}"#;
    let err = parse_pull_request(missing_pr).expect_err("missing pullRequest must fail");
    assert!(err.contains("no pullRequest"));
}

#[test]
fn parses_review_threads_including_resolved_null_author_and_missing_checks() {
    let text = r#"{"data":{"repository":{"pullRequest":{
            "commits":{"nodes":[{"commit":{"statusCheckRollup":null}}]},
            "reviewThreads":{
                "totalCount":2,
                "nodes":[
                    {
                        "isResolved":false,
                        "path":"src/lib.rs",
                        "line":42,
                        "comments":{"nodes":[{"author":{"login":"alice"},"body":"  Fix this race  ","url":"https://github.com/acme/api/pull/1#discussion_r1"}]}
                    },
                    {
                        "isResolved":true,
                        "path":"src/main.rs",
                        "line":null,
                        "comments":{"nodes":[{"author":null,"body":"Already handled","url":"https://github.com/acme/api/pull/1#discussion_r2"}]}
                    }
                ]
            }
        }}}}"#;
    let pr = parse_pull_request(text).expect("parses");
    assert_eq!(pr.checks, Checks::default());
    assert_eq!(
        ThreadPage::of(&pr.fields).expect("parses").threads,
        vec![
            ReviewThread {
                path: Some(PathBuf::from("src/lib.rs")),
                line: Some(42),
                author: "alice".into(),
                body: "Fix this race".into(),
                url: Some(link("https://github.com/acme/api/pull/1#discussion_r1")),
                resolved: false,
            },
            ReviewThread {
                path: Some(PathBuf::from("src/main.rs")),
                line: None,
                author: "ghost".into(),
                body: "Already handled".into(),
                url: Some(link("https://github.com/acme/api/pull/1#discussion_r2")),
                resolved: true,
            },
        ]
    );
}

fn link(url: &str) -> WebLink {
    url.parse().expect("parses")
}

fn thread_page(from: usize, count: usize, total: usize, next: Option<&str>) -> ThreadPage {
    let nodes: Vec<String> = (from..from + count)
        .map(|i| {
            format!(
                r#"{{"isResolved":true,"path":"a.rs","line":{i},"comments":{{"nodes":[{{"body":"b"}}]}}}}"#
            )
        })
        .collect();
    let text = format!(
        r#"{{"reviewThreads":{{"totalCount":{total},"pageInfo":{{"hasNextPage":{},"endCursor":"{}"}},"nodes":[{}]}}}}"#,
        next.is_some(),
        next.unwrap_or("end"),
        nodes.join(",")
    );
    ThreadPage::of(&serde_json::from_str(&text).expect("JSON")).expect("parses")
}

#[test]
fn every_page_of_review_threads_is_read_and_those_past_the_last_are_counted() {
    let mut asked = Vec::new();
    let threads = every_thread(thread_page(1, 100, 130, Some("c1")), |after| {
        asked.push(after.to_string());
        Ok(thread_page(101, 30, 130, None))
    });
    assert_eq!(asked, ["c1"]);
    assert_eq!((threads.read.len(), threads.rest), (130, Rest::None));

    let mut pages = 1;
    let threads = every_thread(thread_page(1, 1, 5000, Some("c")), |_| {
        pages += 1;
        Ok(thread_page(1, 1, 5000, Some("c")))
    });
    assert_eq!(pages, THREAD_PAGES);
    assert_eq!(threads.rest, Rest::capped(5000 - THREAD_PAGES));
}

#[test]
fn a_page_of_threads_that_cant_be_read_leaves_those_before_it_and_says_why() {
    let mut asked = 0;
    let threads = every_thread(thread_page(1, 100, 300, Some("c1")), |_| {
        asked += 1;
        if asked == 1 {
            Ok(thread_page(101, 100, 300, Some("c2")))
        } else {
            Err(graphql_unreadable("timed out".into()))
        }
    });
    assert_eq!(asked, 2);
    assert_eq!(threads.read.len(), 200);
    let Rest::Failed { unread, why } = threads.rest else {
        panic!("{:?}", threads.rest);
    };
    assert_eq!(unread, 100);
    assert!(why.contains("timed out"), "{why}");
}

#[test]
fn a_page_that_cant_be_read_is_a_failure_though_as_many_came_as_there_are() {
    let threads = every_thread(thread_page(1, 100, 100, Some("c1")), |_| {
        Err(graphql_unreadable("timed out".into()))
    });
    assert_eq!((threads.read.len(), threads.total()), (100, 100));
    assert!(threads.failure().is_some());
}

#[test]
fn a_list_that_doesnt_say_how_long_it_is_is_unreadable() {
    let pr = serde_json::json!({
        "commits": {"nodes": [{"commit": {"statusCheckRollup": {"contexts": {"nodes": []}}}}]},
        "reviewThreads": {"nodes": []},
    });
    assert!(parse_check_contexts(&pr).is_err());
    assert!(ThreadPage::of(&pr).is_err());
}

#[test]
fn a_node_that_makes_nothing_is_counted_in_the_total() {
    let pr = serde_json::json!({
        "commits": {"nodes": [{"commit": {"statusCheckRollup": {"contexts": {
            "totalCount": 3,
            "nodes": [{"__typename": "CheckRun"}, {"__typename": "StatusContext", "context": "ci"}],
        }}}}]},
        "reviewThreads": {"totalCount": 4, "nodes": [{"comments": {"nodes": []}}]},
    });
    let checks = parse_check_contexts(&pr).expect("parses");
    assert_eq!((checks.read().len(), left_out(&checks)), (1, 2));
    let threads = every_thread(ThreadPage::of(&pr).expect("parses"), |_| panic!("one page"));
    assert_eq!(
        (threads.read.len(), threads.total(), threads.rest),
        (0, 4, Rest::capped(3))
    );
}

#[test]
fn a_pull_request_that_ended_says_where_its_head_branch_is_now() {
    let state = |state: &str, head: &str| {
        let node = node(7, "fix", state, false);
        let text = node.replace(r#""headRef":null"#, head);
        let node: Value = serde_json::from_str(&text).expect("JSON");
        parse_pull_request_node(&node).map(|pull| pull.state)
    };
    let at = |oid: &str| format!(r#""headRef":{{"target":{{"oid":"{oid:0>40}"}}}}"#);
    for (head, since) in [
        (r#""headRef":null"#.to_string(), HeadSince::Gone),
        (at("7"), HeadSince::Unmoved),
        (at("8"), HeadSince::Moved),
    ] {
        let merged = Ok(PullRequestState::Merged(since));
        assert_eq!(state("MERGED", &head), merged, "{head}");
        let closed = Ok(PullRequestState::Closed(since));
        assert_eq!(state("CLOSED", &head), closed, "{head}");
    }
    assert!(state("CLOSED", r#""other":null"#).is_err());
    assert!(state("MERGED", r#""headRef":{"target":{}}"#).is_err());
}

#[test]
fn a_forks_pull_request_from_a_branch_of_the_same_name_is_not_the_branchs() {
    let text = format!(
        r#"{{"data":{{"repository":{{"b0":{{"nodes":[{}]}}}}}}}}"#,
        node(40, "fix", "OPEN", true),
    );
    assert_eq!(
        parse_branch_pull_requests(&text, &[branch("fix")]),
        Ok(Vec::new())
    );
}

#[test]
fn a_pr_branch_is_its_forks_pull_request_and_one_github_cant_find_is_none() {
    let text = format!(
        r#"{{"data":{{"repository":{{"b0":{},"b1":null}}}},"errors":[{{"type":"NOT_FOUND","path":["repository","b1"],"message":"Could not resolve to a PullRequest with the number of 8."}}]}}"#,
        node(7, "main", "OPEN", true),
    );
    let found =
        parse_branch_pull_requests(&text, &[branch("pr/7"), branch("pr/8")]).expect("parses");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].local_branch(), branch("pr/7"));
}

#[test]
fn an_answer_with_other_errors_or_no_repository_is_unreadable() {
    for text in [
        r#"{"data":null,"errors":[{"type":"RATE_LIMITED","message":"slow down"}]}"#,
        r#"{"data":{"repository":null}}"#,
        r#"{"data":{"repository":{"b0":{"nodes":[{"number":1}]}}}}"#,
        "not json",
    ] {
        assert!(
            parse_branch_pull_requests(text, &[branch("fix")]).is_err(),
            "{text}"
        );
    }
}

#[test]
fn a_node_whose_link_disagrees_with_its_number_is_unreadable() {
    let text = r#"{"data":{"repository":{"b0":{"nodes":[{"number":8,"title":"t","url":"https://github.com/acme/api/pull/7","state":"OPEN","isCrossRepository":false,"headRefName":"fix","headRefOid":"a100000000000000000000000000000000000000"}]}}}}"#;
    assert!(parse_branch_pull_requests(text, &[branch("fix")]).is_err());
}

#[test]
fn why_nothing_was_listed_is_read_from_what_gh_said() {
    let saml = r#"{"data":{"repository":null},"errors":[{"type":"FORBIDDEN","path":["repository"],"extensions":{"saml_failure":true},"message":"Resource protected by organization SAML enforcement."}]}"#;
    for (stdout, stderr, kind) in [
        ("", "no git remotes found\n", Unlisted::NotHosted),
        (
            "",
            "none of the git remotes configured for this repository point to a known GitHub host. To tell gh about a new GitHub host, please use `gh auth login`",
            Unlisted::NotHosted,
        ),
        (
            "",
            "To get started with GitHub CLI, please run:  gh auth login\n",
            Unlisted::Unauthenticated,
        ),
        (
            r#"{"message":"Bad credentials"}"#,
            "gh: Bad credentials (HTTP 401)",
            Unlisted::Unauthenticated,
        ),
        (
            "",
            "error connecting to api.github.com",
            Unlisted::Unreachable,
        ),
        (saml, "gh: Resource protected", Unlisted::NoAccess),
        ("<html>", "gh: HTTP 502", Unlisted::Unreadable),
        ("{}", "gh: Forbidden (HTTP 403)", Unlisted::Unreadable),
        (
            r#"{"message":"You have exceeded a secondary rate limit."}"#,
            "gh: You have exceeded a secondary rate limit. (HTTP 403)",
            Unlisted::RateLimited,
        ),
        ("", "gh: HTTP 429", Unlisted::RateLimited),
    ] {
        let said = output(1, stdout.into(), stderr);
        assert_eq!(unlisted_by(&said), kind, "{stderr}");
    }
}

#[test]
fn fetching_a_ref_origin_lacks_is_nothing_fetched_not_a_failure() {
    let (_tmp, origin, work) = clone_with(&[]);
    let work = work.canonicalize().expect("exists");
    let repo = repo_of(&work).expect("a repo");
    let branch = |name: &str| name.parse::<BranchName>().expect("parses");
    Git.fetch(&repo, &Fetch::Branch(branch("nosuch")))
        .expect("a branch origin lacks is nothing fetched");
    assert_eq!(
        Git.remote_branch(&repo, &branch("nosuch"))
            .expect("succeeds"),
        None
    );
    Git.fetch(&repo, &Fetch::PullRequest(99))
        .expect("a pull request origin lacks is nothing fetched");
    run_git(&origin, &["branch", "later"]);
    Git.fetch(&repo, &Fetch::Branch(branch("later")))
        .expect("succeeds");
    assert!(
        Git.remote_branch(&repo, &branch("later"))
            .expect("succeeds")
            .is_some()
    );
}

#[test]
fn porcelain_parses_branches_detached_and_skips_prunable() {
    let porcelain = "worktree /src/api\nHEAD abc\nbranch refs/heads/main\n\n\
                         worktree /w/api/fix\nHEAD def\ndetached\n\n\
                         worktree /w/api/gone\nHEAD 123\nprunable gitdir file points to non-existent location\n\n\
                         worktree /w/api/new\nHEAD 456\ndetached\nlocked initializing\n\n\
                         worktree /w/api/held\nHEAD 789\ndetached\nlocked by hand\n\n\
                         worktree /w/api/bare-lock\nHEAD 790\ndetached\nlocked\n\n";
    let worktrees = parse_repo_worktrees(porcelain).expect("succeeds");
    assert_eq!(
        worktrees.main.head,
        Head::Branch("main".parse().expect("parses"))
    );
    assert_eq!(
        worktrees.linked.len(),
        3,
        "one still being created is skipped, locks with other or no reasons stay"
    );
    assert_eq!(worktrees.linked[0].head, Head::Detached);
    assert_eq!(worktrees.linked[1].path, Path::new("/w/api/held"));
    assert_eq!(worktrees.linked[2].path, Path::new("/w/api/bare-lock"));
}

#[test]
fn git_repo_round_trip() {
    let tmp = tempfile::tempdir().expect("a temp dir");
    let dir = tmp.path().to_path_buf();
    let run = |args: &[&str]| {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .output()
                .expect("succeeds")
                .status
                .success()
        );
    };
    run(&["init", "-q", "-b", "main"]);
    run(&[
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@t",
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "init",
    ]);

    let dir = dir.canonicalize().expect("exists");
    let repo = repo_of(&dir).expect("a repo");
    assert_eq!(repo.path(), dir);
    assert_eq!(
        Git.head(&at(&dir)).expect("succeeds"),
        Head::Branch("main".parse().expect("parses"))
    );
    let main: BranchName = "main".parse().expect("parses");
    assert_eq!(
        Git.local_branch(&repo, &main).expect("succeeds"),
        Some(local_branch("main", &run_git(&dir, &["rev-parse", "HEAD"])))
    );
    assert_eq!(
        Git.local_branch(&repo, &"nope".parse().expect("parses"))
            .expect("succeeds"),
        None
    );
    assert!(repo_of(Path::new("/")).is_none());
    assert_eq!(
        Git.branch_state(&repo, &main).expect("succeeds"),
        BranchState::Unknown,
        "no origin means no base"
    );
}

#[test]
fn facts_classify_the_checkout_against_the_default_branch() {
    let (_tmp, _origin, work) = clone_with(&[]);
    let run = run_git;
    let compared = || {
        Git.facts(&at(&work), &BTreeMap::new())
            .expect("succeeds")
            .compared
    };
    let branch = |name: &str| -> BranchName { name.parse().expect("parses") };
    let base = || BranchBase::from(&remote_branch("main", "a1"));
    assert_eq!(
        compared(),
        Compared::Trunk {
            branch: branch("main"),
            base: base()
        }
    );
    run(&work, &["checkout", "-q", "-b", "fix-thing"]);
    assert_eq!(
        compared(),
        Compared::Branch {
            branch: branch("fix-thing"),
            base: base()
        }
    );
    run(&work, &["checkout", "-q", "--detach"]);
    let sha = run(&work, &["rev-parse", "--short", "HEAD"]);
    assert_eq!(compared(), Compared::Detached { sha, base: base() });
    run(&work, &["checkout", "-q", "main"]);
    run(&work, &["remote", "remove", "origin"]);
    assert_eq!(
        compared(),
        Compared::NoBase {
            checkout: Checkout::Branch(branch("main"))
        }
    );
}

#[test]
fn facts_count_commits_both_ways_and_changes_since_the_fork() {
    let (_tmp, origin, work) = clone_with(&[]);
    let git = run_git;
    std::fs::write(work.join("a.txt"), "one\ntwo\n").expect("writes");
    git(&work, &["add", "a.txt"]);
    std::fs::write(work.join("b.txt"), "b\n").expect("writes");
    git(&work, &["add", "b.txt"]);
    git(&work, &["commit", "-q", "-m", "a"]);
    std::fs::write(work.join("a.txt"), "one\n").expect("writes");
    git(
        &origin,
        &["commit", "-q", "--allow-empty", "-m", "upstream"],
    );
    git(&work, &["fetch", "-q"]);
    let facts = Git.facts(&at(&work), &BTreeMap::new()).expect("succeeds");
    assert_eq!((facts.ahead, facts.behind, facts.dirty()), (1, 1, 1));
    assert_eq!(
        facts.compared,
        Compared::Trunk {
            branch: "main".parse().expect("parses"),
            base: BranchBase::from(&remote_branch("main", "a1"))
        }
    );
    std::fs::write(work.join("new.txt"), "x\n").expect("writes");
    let new_txt = || Change::untracked("new.txt", Added::Counted(1));
    let facts = Git.facts(&at(&work), &BTreeMap::new()).expect("succeeds");
    assert_eq!(
        facts.changed,
        [
            Change::tracked(
                "a.txt",
                Lines::Counted {
                    added: 1,
                    removed: 0
                },
                TrackedState::Unstaged(Edit::Modified)
            ),
            Change::tracked(
                "b.txt",
                Lines::Counted {
                    added: 1,
                    removed: 0
                },
                TrackedState::Committed
            ),
            new_txt(),
        ],
        "uncommitted and untracked work counts too"
    );
    assert_eq!(
        facts.pending,
        [
            Change::tracked(
                "a.txt",
                Lines::Counted {
                    added: 0,
                    removed: 1
                },
                TrackedState::Unstaged(Edit::Modified)
            ),
            new_txt(),
        ],
        "uncommitted files count against the last commit, committed ones are left out"
    );
}

pub fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .output()
        .expect("succeeds");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn repo_of(dir: &Path) -> Option<RepoRoot> {
    let layout = agent_core::paths::Layout::new("/w".into()).expect("absolute");
    let dir = layout.searchable(dir).expect("no own folder");
    Git.repo_of(dir).expect("succeeds")
}

/// An origin on `main` committed with `files`, and a clone of it.
fn clone_with(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().expect("a temp dir");
    let origin = tmp.path().join("origin");
    std::fs::create_dir_all(&origin).expect("creates");
    run_git(&origin, &["init", "-q", "-b", "main"]);
    for (name, text) in files {
        std::fs::write(origin.join(name), text).expect("writes");
        run_git(&origin, &["add", name]);
    }
    run_git(&origin, &["commit", "-q", "--allow-empty", "-m", "init"]);
    run_git(
        tmp.path(),
        &["clone", "-q", origin.to_str().expect("succeeds"), "work"],
    );
    let work = tmp.path().join("work");
    (tmp, origin, work)
}

#[test]
fn branches_lists_local_and_origin_names_without_origin_head() {
    let (_tmp, origin, work) = clone_with(&[("a.txt", "one\n")]);
    run_git(&origin, &["branch", "feature/x"]);
    run_git(&work, &["fetch", "-q"]);
    run_git(&work, &["branch", "mine"]);
    let repo = RepoRoot::new(work.clone()).expect("absolute");
    let refs = Git.refs(&repo).expect("lists");
    let branches = refs.branches();
    let tip = run_git(&work, &["rev-parse", "HEAD"]);
    assert_eq!(
        branches.local,
        [local_branch("main", &tip), local_branch("mine", &tip)]
    );
    assert_eq!(
        branches.on_origin,
        [
            remote_branch("feature/x", &tip),
            remote_branch("main", &tip)
        ]
    );
}

fn stat(added: usize, removed: usize, files: usize) -> agent_core::changes::DiffStat {
    agent_core::changes::DiffStat {
        files,
        added,
        removed,
    }
}

#[test]
fn untracked_files_add_their_lines_in_both_tabs() {
    let (_tmp, _origin, work) = clone_with(&[("a.txt", "one\n")]);
    std::fs::create_dir_all(work.join("sub")).expect("creates");
    std::fs::write(work.join("sub/three.txt"), "a\nb\nc").expect("writes");
    std::fs::write(work.join("two.txt"), "a\nb\n").expect("writes");
    std::fs::write(work.join("empty.txt"), "").expect("writes");
    std::fs::write(work.join("logo.bin"), b"\x89PNG\0\0").expect("writes");
    run_git(&work, &["checkout", "-q", "-b", "topic"]);
    let facts = Git.facts(&at(&work), &BTreeMap::new()).expect("succeeds");
    let added = |changes: &[Change], path: &str| {
        let change = changes
            .iter()
            .find(|c| c.path == Path::new(path))
            .unwrap_or_else(|| panic!("{path} is listed"));
        let ChangeKind::Untracked { added } = change.kind else {
            panic!("{path} is untracked");
        };
        added
    };
    for tab in [&facts.pending, &facts.changed] {
        assert_eq!(
            added(tab, "sub/three.txt"),
            Added::Counted(3),
            "a last line with no newline still counts"
        );
        assert_eq!(added(tab, "two.txt"), Added::Counted(2));
        assert_eq!(added(tab, "empty.txt"), Added::Counted(0));
        assert_eq!(added(tab, "logo.bin"), Added::Binary);
    }
    assert_eq!(facts.pending_diff(), stat(5, 0, 4));
    assert_eq!(facts.diff(), stat(5, 0, 4));
}

#[test]
fn what_is_not_a_plain_file_is_unread() {
    let tmp = tempfile::tempdir().expect("a temp dir");
    let file = tmp.path().join("f.txt");
    std::fs::write(&file, "x\n").expect("writes");
    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(&file, &link).expect("links");
    let mut budget = Budget(UNTRACKED_BUDGET);
    assert_eq!(read_added(&file, &mut budget), Added::Counted(1));
    assert_eq!(read_added(&link, &mut budget), Added::Unread);
    assert_eq!(read_added(tmp.path(), &mut budget), Added::Unread);
    assert_eq!(
        read_added(&tmp.path().join("missing"), &mut budget),
        Added::Unread
    );
}

#[test]
fn a_file_that_changed_size_while_it_was_read_is_unread() {
    assert_eq!(added_of(b"a\nb\n", 4), Added::Counted(2));
    assert_eq!(added_of(b"a\nb\n", 3), Added::Unread);
}

#[test]
fn a_nested_repo_is_listed_unread() {
    let (_tmp, _origin, work) = clone_with(&[("a.txt", "one\n")]);
    let inner = work.join("inner");
    std::fs::create_dir_all(&inner).expect("creates");
    run_git(&inner, &["init", "-q", "-b", "main"]);
    std::fs::write(inner.join("f.txt"), "x\n").expect("writes");
    let facts = Git.facts(&at(&work), &BTreeMap::new()).expect("succeeds");
    assert_eq!(facts.pending.len(), 1, "the nested repo is one entry");
    for change in &facts.pending {
        assert_eq!(
            change.kind,
            ChangeKind::Untracked {
                added: Added::Unread
            },
            "{}",
            change.path.display()
        );
    }
}

#[test]
fn untracked_files_past_the_byte_budget_are_listed_unread() {
    let (_tmp, _origin, work) = clone_with(&[("a.txt", "one\n")]);
    let mib = 1024 * 1024;
    let lines = vec![b'\n'; 5 * mib];
    assert!(2 * lines.len() as u64 > UNTRACKED_BUDGET);
    std::fs::write(work.join("a_first.log"), &lines).expect("writes");
    std::fs::write(work.join("b_second.log"), &lines).expect("writes");
    std::fs::write(work.join("c_small.txt"), "x\n").expect("writes");
    let facts = Git.facts(&at(&work), &BTreeMap::new()).expect("succeeds");
    let kinds: Vec<_> = facts.pending.iter().map(|c| c.kind).collect();
    assert_eq!(
        kinds,
        [
            ChangeKind::Untracked {
                added: Added::Counted(5 * mib)
            },
            ChangeKind::Untracked {
                added: Added::Unread
            },
            ChangeKind::Untracked {
                added: Added::Counted(1)
            },
        ],
        "a file that doesn't fit what is left is unread, a smaller one after it still counts"
    );
}

#[test]
fn deleted_files_add_their_removed_lines_staged_unstaged_or_committed() {
    let (_tmp, _origin, work) = clone_with(&[
        ("unstaged.txt", "1\n2\n3\n"),
        ("staged.txt", "1\n2\n"),
        ("committed.txt", "1\n2\n3\n4\n"),
    ]);
    run_git(&work, &["checkout", "-q", "-b", "topic"]);
    run_git(&work, &["rm", "-q", "committed.txt"]);
    run_git(&work, &["commit", "-q", "-m", "drop"]);
    run_git(&work, &["rm", "-q", "staged.txt"]);
    std::fs::remove_file(work.join("unstaged.txt")).expect("removes");
    let facts = Git.facts(&at(&work), &BTreeMap::new()).expect("succeeds");
    assert_eq!(
        facts.pending_diff(),
        stat(0, 5, 2),
        "uncommitted deletions count against the last commit"
    );
    assert_eq!(
        facts.diff(),
        stat(0, 9, 3),
        "the branch's own deletion counts since the fork point"
    );
}

fn repo_with(files: &[(&str, &str)]) -> (tempfile::TempDir, impl Fn(&[&str]) -> bool) {
    let dir = tempfile::tempdir().expect("a temp dir");
    let path = dir.path().to_path_buf();
    let git = move |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(&path)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .output()
            .expect("succeeds");
        out.status.success()
    };
    assert!(git(&["init", "-q", "-b", "main"]));
    for (name, text) in files {
        std::fs::write(dir.path().join(name), text).expect("writes");
        assert!(git(&["add", name]));
    }
    assert!(git(&["commit", "-q", "-m", "init"]));
    (dir, git)
}

fn pending_states(dir: &Path) -> Vec<(String, FileState)> {
    let facts = Git.facts(&at(dir), &BTreeMap::new()).expect("succeeds");
    assert_eq!(facts.dirty(), facts.pending.len());
    let mut states: Vec<_> = facts
        .pending
        .iter()
        .map(|c| (c.path.display().to_string(), c.state()))
        .collect();
    states.sort_by(|a, b| a.0.cmp(&b.0));
    states
}

#[test]
fn uncommitted_files_without_a_diff_against_head_still_count() {
    let (dir, git) = repo_with(&[("a.txt", "one\n"), ("gone.txt", "x\n")]);
    std::fs::write(dir.path().join("a.txt"), "two\n").expect("writes");
    assert!(git(&["add", "a.txt"]));
    std::fs::write(dir.path().join("a.txt"), "one\n").expect("writes");
    std::fs::write(dir.path().join("new.txt"), "n\n").expect("writes");
    assert!(git(&["add", "new.txt"]));
    std::fs::remove_file(dir.path().join("new.txt")).expect("removes");
    assert_eq!(
        pending_states(dir.path()),
        [
            (
                "a.txt".to_string(),
                FileState::Both {
                    staged: Edit::Modified,
                    unstaged: Edit::Modified
                }
            ),
            (
                "new.txt".to_string(),
                FileState::Both {
                    staged: Edit::Added,
                    unstaged: Edit::Deleted
                }
            ),
        ],
        "a staged edit reverted in the tree, and a staged add deleted from it"
    );
}

#[test]
fn a_conflicted_merge_lists_each_unmerged_file_as_conflicted() {
    let (dir, git) = repo_with(&[("f.txt", "x\n"), ("g.txt", "x\n")]);
    assert!(git(&["checkout", "-q", "-b", "side"]));
    std::fs::write(dir.path().join("f.txt"), "side\n").expect("writes");
    assert!(git(&["commit", "-q", "-am", "side f"]));
    assert!(git(&["rm", "-q", "g.txt"]));
    assert!(git(&["commit", "-q", "-m", "side g"]));
    assert!(git(&["checkout", "-q", "main"]));
    std::fs::write(dir.path().join("f.txt"), "main\n").expect("writes");
    std::fs::write(dir.path().join("g.txt"), "main\n").expect("writes");
    assert!(git(&["commit", "-q", "-am", "main"]));
    assert!(!git(&["merge", "-q", "side"]), "the merge conflicts");
    assert_eq!(
        pending_states(dir.path()),
        [
            ("f.txt".to_string(), FileState::Conflicted),
            ("g.txt".to_string(), FileState::Conflicted),
        ],
        "UU and UD"
    );
    let facts = Git
        .facts(&at(dir.path()), &BTreeMap::new())
        .expect("succeeds");
    assert_eq!(facts.dirty(), 2);
}

#[test]
fn diffs_keep_the_hunks_cap_their_length_and_spot_binaries() {
    let out =
        "diff --git a/x b/x\nindex 1..2 100644\n--- a/x\n+++ b/x\n@@ -1 +1,2 @@\n a\n+b\n+c\n";
    assert_eq!(
        parse_diff(out, 10, false),
        Some(FileDiff::Text {
            lines: vec![
                "@@ -1 +1,2 @@".into(),
                " a".into(),
                "+b".into(),
                "+c".into()
            ],
            more: 0
        })
    );
    assert_eq!(
        parse_diff(out, 2, false),
        Some(FileDiff::Text {
            lines: vec!["@@ -1 +1,2 @@".into(), " a".into()],
            more: 2
        })
    );
    let big = format!("@@ -1 +1 @@\n+{}\n+tail", "x".repeat(DIFF_LINE_CHARS + 50));
    let Some(FileDiff::Text { lines, more }) = parse_diff(&big, 10, false) else {
        panic!("text");
    };
    assert_eq!(
        lines[1].chars().count(),
        DIFF_LINE_CHARS + 1,
        "a long line is cut"
    );
    assert!(lines[1].ends_with('…'));
    assert_eq!((lines.len(), more), (3, 0));
    assert_eq!(
        parse_diff("@@ -1 +1 @@\n+a\n+par", 10, true),
        Some(FileDiff::Text {
            lines: vec![
                "@@ -1 +1 @@".into(),
                "+a".into(),
                "@@ … the rest of the diff is too big to show".into()
            ],
            more: 0
        }),
        "the partial last line goes and the cut is said"
    );
    assert_eq!(
        parse_diff("Binary files a/x and b/x differ\n", 10, false),
        None
    );
    assert_eq!(
        parse_diff("", 10, false),
        Some(FileDiff::Text {
            lines: Vec::new(),
            more: 0
        }),
        "a mode change alone has no hunks"
    );
}

#[test]
fn a_worktree_on_a_branch_with_no_commit_yet_created_the_branches_before_it() {
    let (tmp, _origin, work) = clone_with(&[("a.txt", "one\n")]);
    let root = RepoRoot::new(work.clone()).expect("absolute");
    let layout = agent_core::paths::Layout::new(tmp.path().join("w")).expect("absolute");
    let worktree = layout.worktree(&root, "fix".parse().expect("parses"));
    let base = Git.base(&root).expect("asks").expect("one");
    Git.add_worktree(&root, &worktree, &WorktreeStart::DefaultBase(base))
        .expect("adds");
    run_git(worktree.path(), &["checkout", "-q", "-b", "mine"]);
    for unborn in ["z", "mine/z"] {
        run_git(worktree.path(), &["checkout", "-q", "--orphan", unborn]);
        let created = Git.created_branches(&worktree).expect("reads");
        assert_eq!(
            created,
            [Git.local_branch(&root, &branch("mine"))
                .expect("asks")
                .expect("one")]
        );
        let age = Git.branch_age(&worktree, &branch(unborn)).expect("reads");
        assert_eq!(age, BranchAge::Unproven);
    }
}

/// A repo with no commit, a file staged and one untracked, and a remote
/// whose default branch has one when it is `fetched`.
fn unborn(fetched: bool) -> (tempfile::TempDir, PathBuf) {
    let (tmp, origin, _) = clone_with(&[("theirs.txt", "one\n")]);
    let new = tmp.path().join("new");
    std::fs::create_dir(&new).expect("creates");
    run_git(&new, &["init", "-q", "-b", "main"]);
    std::fs::write(new.join("staged.txt"), "a\nb\n").expect("writes");
    run_git(&new, &["add", "staged.txt"]);
    std::fs::write(new.join("new.txt"), "c\n").expect("writes");
    if fetched {
        let origin = origin.to_str().expect("UTF-8");
        run_git(&new, &["remote", "add", "origin", origin]);
        run_git(&new, &["fetch", "-q", "origin"]);
    }
    (tmp, new)
}

#[test]
fn a_checkout_with_no_commit_yet_shows_its_files_as_new() {
    for fetched in [false, true] {
        let (_tmp, new) = unborn(fetched);
        let facts = Git.facts(&at(&new), &BTreeMap::new()).expect("reads");
        let checkout = Checkout::Branch(branch("main"));
        assert_eq!(facts.compared, Compared::NoBase { checkout });
        assert_eq!((facts.ahead, facts.behind), (0, 0));
        assert_eq!(facts.changed, facts.pending);
        let paths: Vec<_> = facts.pending.iter().map(|c| c.path.clone()).collect();
        assert_eq!(paths, [Path::new("staged.txt"), Path::new("new.txt")]);
        assert_eq!(
            facts.pending[0].kind,
            ChangeKind::Tracked {
                lines: Lines::Counted {
                    added: 2,
                    removed: 0
                },
                state: TrackedState::Staged(Edit::Added),
            }
        );
        for change in &facts.pending {
            let diff = Git.file_diff(&at(&new), change, &DiffBase::from(&facts.compared));
            assert!(
                matches!(diff.expect("reads"), FileDiff::Text { lines, .. } if lines.len() > 1)
            );
        }
        let log = Git.branch_log(&at(&new), &facts.compared).expect("reads");
        assert_eq!(log.commits, []);
        assert_eq!(log.uncommitted.len(), 2);
    }
}

#[test]
fn an_agent_starts_from_a_remotes_default_branch_with_no_local_commit_and_from_nothing_without_one()
{
    let (_tmp, new) = unborn(false);
    let root = |new: &Path| RepoRoot::new(new.to_path_buf()).expect("absolute");
    assert_eq!(Git.base(&root(&new)).expect("asks"), None);
    run_git(&new, &["commit", "-qm", "one"]);
    let head = Some(Base::Head);
    assert_eq!(Git.base(&root(&new)).expect("asks"), head);
    let gone = [
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/x",
    ];
    run_git(&new, &gone);
    assert_eq!(Git.base(&root(&new)).expect("asks"), head);

    let (tmp, new) = unborn(true);
    run_git(&new, &gone);
    let base = Git.base(&root(&new)).expect("asks").expect("one");
    let main = Git.remote_branch(&root(&new), &branch("main"));
    let main = main.expect("asks").expect("fetched");
    assert_eq!(base, Base::DefaultBranch(main.clone()));
    assert_eq!(Git.trunk(&root(&new)).expect("asks"), Trunk::OnOrigin(main));
    let layout = agent_core::paths::Layout::new(tmp.path().join("w")).expect("absolute");
    let worktree = layout.worktree(&root(&new), "fix".parse().expect("parses"));
    Git.add_worktree(&root(&new), &worktree, &WorktreeStart::DefaultBase(base))
        .expect("adds");
    assert!(worktree.path().join("theirs.txt").exists());
}

#[test]
fn a_files_diff_runs_from_the_fork_and_shows_a_new_file_whole() {
    let (_tmp, _origin, work) = clone_with(&[("a.txt", "one\n")]);
    let git = run_git;
    std::fs::write(work.join("a.txt"), "one\ntwo\n").expect("writes");
    git(&work, &["commit", "-q", "-am", "two"]);
    std::fs::write(work.join("a.txt"), "one\ntwo\nthree\n").expect("writes");
    std::fs::write(work.join("new.txt"), "x\ny\n").expect("writes");
    let facts = Git.facts(&at(&work), &BTreeMap::new()).expect("succeeds");
    let fork = DiffBase::from(&facts.compared);
    let tracked =
        |path: &str, lines| Change::tracked(path, lines, TrackedState::Unstaged(Edit::Modified));
    let counted = tracked(
        "a.txt",
        Lines::Counted {
            added: 2,
            removed: 0,
        },
    );
    let FileDiff::Text { lines, more } = Git
        .file_diff(&at(&work), &counted, &fork)
        .expect("succeeds")
    else {
        panic!("a text diff");
    };
    assert_eq!(more, 0);
    assert_eq!(
        lines[1..],
        [" one", "+two", "+three"],
        "committed and uncommitted together"
    );
    let FileDiff::Text { lines, .. } = Git
        .file_diff(&at(&work), &counted, &DiffBase::Head)
        .expect("succeeds")
    else {
        panic!("a text diff");
    };
    assert_eq!(
        lines[1..],
        [" one", " two", "+three"],
        "only what's uncommitted"
    );
    let FileDiff::Text { lines, .. } = Git
        .file_diff(
            &at(&work),
            &Change::untracked("new.txt", Added::Unread),
            &fork,
        )
        .expect("succeeds")
    else {
        panic!("a text diff");
    };
    assert_eq!(lines[1..], ["+x", "+y"]);
    let log = Git
        .branch_log(&at(&work), &facts.compared)
        .expect("succeeds");
    assert_eq!(log.commits.len(), 1);
    assert_eq!(log.commits[0].subject, "two");
    let files: Vec<&Path> = log.uncommitted.iter().map(|f| f.path.as_path()).collect();
    assert_eq!(files, [Path::new("a.txt"), Path::new("new.txt")]);
    assert_eq!(
        Git.file_diff(&at(&work), &tracked("new.txt", Lines::Binary), &fork)
            .expect("succeeds"),
        FileDiff::Binary { bytes: Some(4) }
    );
}

#[test]
fn numstat_reads_binary_files_and_odd_paths() {
    assert_eq!(
        parse_numstat("3\t1\tsrc/a b.rs\0-\t-\tlogo.png\0"),
        [
            Change::tracked(
                "src/a b.rs",
                Lines::Counted {
                    added: 3,
                    removed: 1
                },
                TrackedState::Committed
            ),
            Change::tracked("logo.png", Lines::Binary, TrackedState::Committed),
        ]
    );
}

#[test]
fn status_codes_parse_into_states() {
    use Edit::*;
    let cases = [
        ("??", FileState::Untracked),
        (" M", FileState::Unstaged(Modified)),
        ("M ", FileState::Staged(Modified)),
        ("A ", FileState::Staged(Added)),
        ("D ", FileState::Staged(Deleted)),
        (" D", FileState::Unstaged(Deleted)),
        (
            "MM",
            FileState::Both {
                staged: Modified,
                unstaged: Modified,
            },
        ),
        (
            "AM",
            FileState::Both {
                staged: Added,
                unstaged: Modified,
            },
        ),
        ("  ", FileState::Committed),
        ("UU", FileState::Conflicted),
        ("AA", FileState::Conflicted),
        ("DD", FileState::Conflicted),
        ("UD", FileState::Conflicted),
        ("DU", FileState::Conflicted),
        ("AU", FileState::Conflicted),
        ("UA", FileState::Conflicted),
    ];
    for (code, state) in cases {
        let mut chars = code.chars();
        let (index, tree) = (chars.next().expect("two"), chars.next().expect("two"));
        assert_eq!(parse_state(index, tree), state, "{code:?}");
    }
}

#[test]
fn status_lists_each_file_with_its_parsed_state() {
    assert_eq!(
        parse_status(" M src/a.rs\0A  new.rs\0?? notes/b.md\0"),
        [
            Uncommitted {
                path: "src/a.rs".into(),
                state: FileState::Unstaged(Edit::Modified)
            },
            Uncommitted {
                path: "new.rs".into(),
                state: FileState::Staged(Edit::Added)
            },
            Uncommitted {
                path: "notes/b.md".into(),
                state: FileState::Untracked
            },
        ]
    );
}

#[test]
fn only_branches_deleted_from_their_own_remote_count_as_merged() {
    let tmp = tempfile::tempdir().expect("a temp dir");
    let sh = |dir: &Path, script: &str| {
        let out = Command::new("sh")
            .arg("-c")
            .arg(script)
            .current_dir(dir)
            .output()
            .expect("succeeds");
        assert!(
            out.status.success(),
            "{script}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    let commit = "git -c user.name=t -c user.email=t@t commit -q --allow-empty -m";
    sh(
        tmp.path(),
        "git init -q --bare -b main origin.git && git init -q -b main work",
    );
    let work = tmp.path().join("work").canonicalize().expect("exists");
    sh(
        &work,
        &format!(
            "{commit} init && git remote add origin ../origin.git && git push -q -u origin main && git remote set-head origin main"
        ),
    );
    let repo = repo_of(&work).expect("a repo");

    sh(
        &work,
        &format!("git checkout -q -b tracks-main origin/main && {commit} wip"),
    );
    let tracks_main: BranchName = "tracks-main".parse().expect("parses");
    assert!(matches!(
        Git.branch_state(&repo, &tracks_main).expect("succeeds"),
        BranchState::Unmerged { .. }
    ));

    sh(
        &work,
        &format!(
            "git checkout -q -b merged main && {commit} done && git push -q -u origin merged && git -C ../origin.git branch -q -D merged"
        ),
    );
    let merged: BranchName = "merged".parse().expect("parses");
    assert_eq!(
        Git.branch_state(&repo, &merged).expect("succeeds"),
        BranchState::Safe,
        "tracking ref still local, nothing after it"
    );

    sh(&work, &format!("{commit} after-merge"));
    assert!(
        matches!(
            Git.branch_state(&repo, &merged).expect("succeeds"),
            BranchState::UpstreamGone { .. }
        ),
        "commits after the push"
    );

    sh(&work, "git fetch -q --prune origin");
    assert!(
        matches!(
            Git.branch_state(&repo, &merged).expect("succeeds"),
            BranchState::UpstreamGone { .. }
        ),
        "can't tell once the tracking ref is pruned"
    );

    sh(&work, "git checkout -q main");
    let main: BranchName = "main".parse().expect("parses");
    assert_eq!(
        Git.branch_state(&repo, &main).expect("succeeds"),
        BranchState::Safe
    );
}

/// A folder `folder` with repos in it, beside a repo `origin` with a commit
/// on `main` and a tagged one on no branch.
struct Nest {
    _tmp: tempfile::TempDir,
    base: PathBuf,
}

impl Nest {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("a temp dir");
        let base = tmp.path().canonicalize().expect("exists");
        let nest = Self { _tmp: tmp, base };
        std::fs::create_dir(nest.base.join("folder")).expect("creates");
        nest.sh(".", "git init -q -b main origin && cd origin && commit one");
        nest.sh(
            "origin",
            "git checkout -q --detach && commit release && git tag v1 && git checkout -q main",
        );
        nest
    }

    fn sh(&self, dir: &str, script: &str) {
        let setup = "export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@t \
                         GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@t; \
                         commit() { git commit -q --allow-empty -m \"$1\"; }";
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(format!("set -e; {setup}; {script}"));
        let done = cmd.current_dir(self.base.join(dir)).status();
        assert!(done.expect("runs").success(), "{script}");
    }

    /// A clone whose `origin` is another machine's, as far as git knows.
    fn clone(&self, name: &str) {
        self.sh("folder", &format!("git clone -q ../origin {name}"));
        let elsewhere = "git remote set-url origin https://example.invalid/origin";
        self.sh(&format!("folder/{name}"), elsewhere);
    }

    fn unsaved_within(repo: &str, within: PathBuf) -> Result<Option<Unsaved>, CommandError> {
        Git.unsaved(&NestedRepo::for_testing(within.join(repo), within, None))
    }

    /// The uncommitted files, unpushed commits and stashes are `lost`.
    #[track_caller]
    fn assert_loses(&self, repo: &str, lost: [usize; 3]) {
        let [uncommitted_files, unpushed_commits, stashes] = lost;
        let work = Work {
            uncommitted_files,
            unpushed_commits,
            stashes,
        };
        let found = Self::unsaved_within(repo, self.base.join("folder"));
        assert_eq!(found.expect("reads"), Unsaved::of(work), "{repo}");
    }
}

#[test]
fn work_in_a_nested_repo_is_what_no_remote_has_and_what_goes_with_its_folder() {
    let nest = Nest::new();
    nest.clone("site");
    nest.assert_loses("site", [0, 0, 0]);
    nest.sh("folder/site", "echo x > new && mkdir d && echo y > d/new");
    nest.assert_loses("site", [2, 0, 0]);
    nest.sh(
        "folder/site",
        "git checkout -q -b other && commit two && git checkout -q main",
    );
    nest.assert_loses("site", [2, 1, 0]);
    nest.sh("folder/site", "git checkout -q --detach && commit detached");
    nest.assert_loses("site", [2, 2, 0]);

    nest.sh("folder", "git init -q fresh");
    nest.assert_loses("fresh", [0, 0, 0]);
    nest.sh("folder/fresh", "commit one && commit two");
    nest.assert_loses("fresh", [0, 2, 0]);

    nest.sh("folder", "git init -q . && mkdir -p broken/.git");
    let broken = Nest::unsaved_within("broken", nest.base.join("folder"));
    assert!(broken.is_err(), "not the repo above it");
}

#[test]
fn a_remote_on_this_machine_saves_nothing_and_with_no_other_tags_count() {
    let nest = Nest::new();
    nest.sh("folder", "git clone -q ../origin site");
    nest.assert_loses("site", [0, 2, 0]);
    let to = |url: &str| {
        nest.sh("folder/site", &format!("git remote set-url origin {url}"));
    };
    for here in ["file:///srv/origin", "./a:b", "helper::x"] {
        to(here);
        nest.assert_loses("site", [0, 2, 0]);
    }
    for elsewhere in ["https://example.invalid/o", "git@example.invalid:o"] {
        to(elsewhere);
        nest.assert_loses("site", [0, 0, 0]);
    }
    nest.sh(
        "folder/site",
        "commit two && git remote add backup ../../origin && git push -q backup HEAD:refs/heads/b",
    );
    nest.assert_loses("site", [0, 1, 0]);
    nest.sh(
        "folder/site",
        "git remote set-url --add --push origin /srv/backup",
    );
    nest.assert_loses("site", [0, 3, 0]);

    nest.sh(
        "folder",
        "git init -q tagged && cd tagged && commit one && git checkout -q --detach && \
             commit two && git tag kept && git checkout -q -",
    );
    nest.assert_loses("tagged", [0, 2, 0]);
}

#[test]
fn a_git_directory_in_the_scratch_directory_is_lost_exactly_when_that_goes() {
    let nest = Nest::new();
    nest.sh(
        ".",
        "mkdir scratch && git clone -q --bare origin scratch/bare.git && \
             git -C scratch/bare.git worktree add -q -b wt ../../folder/linked",
    );
    nest.sh("folder/linked", "commit mine && echo x > f && git add f");
    nest.sh("folder/linked", "git stash push -q");
    nest.sh(
        "folder",
        "git init -q --separate-git-dir ../scratch/apart.git apart && cd apart && commit one",
    );
    let folder = nest.base.join("folder");
    let lost = |repo: &str, scratch: Option<PathBuf>| {
        let repo = NestedRepo::for_testing(folder.join(repo), folder.clone(), scratch);
        Git.unsaved(&repo).expect("reads")
    };
    let work = |unpushed_commits, stashes| {
        Unsaved::of(Work {
            uncommitted_files: 0,
            unpushed_commits,
            stashes,
        })
    };
    let goes = Some(nest.base.join("scratch"));
    assert_eq!(lost("apart", goes.clone()), work(1, 0));
    assert_eq!(lost("apart", None), None);
    assert_eq!(lost("linked", goes), work(3, 1));
    assert_eq!(lost("linked", None), None);
}

#[test]
fn git_is_told_nothing_about_another_repo_by_what_it_inherits() {
    let cmd = git(Path::new("/w"));
    let removed: HashSet<_> = cmd
        .get_envs()
        .filter_map(|(name, value)| value.is_none().then_some(name))
        .collect();
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_NAMESPACE",
    ] {
        assert!(removed.contains(std::ffi::OsStr::new(name)), "{name}");
    }
}

#[test]
fn each_stash_is_counted_once_and_as_a_stash() {
    let nest = Nest::new();
    nest.clone("site");
    nest.sh(
        "folder/site",
        "for n in 1 2 3; do echo $n > f && git add f && git stash push -q; done",
    );
    nest.assert_loses("site", [0, 0, 3]);
}

#[test]
fn a_nested_repo_told_to_ignore_edits_to_a_file_cant_be_checked() {
    for flag in ["--skip-worktree", "--assume-unchanged"] {
        let nest = Nest::new();
        nest.clone("site");
        nest.sh(
            "folder/site",
            &format!(
                "echo x > f && git add f && commit f && git update-index {flag} f && echo y > f"
            ),
        );
        let found = Nest::unsaved_within("site", nest.base.join("folder"));
        assert!(found.is_err(), "{flag}: {found:?}");
    }
}

#[test]
fn a_nested_sparse_checkout_can_be_checked() {
    let nest = Nest::new();
    nest.clone("site");
    nest.sh(
        "folder/site",
        "mkdir in out && echo x > in/f && echo x > out/f && git add . && commit files && \
             git sparse-checkout set in && test ! -e out/f",
    );
    nest.assert_loses("site", [0, 1, 0]);
}

#[test]
fn a_stash_whose_reflog_has_gone_still_counts() {
    let nest = Nest::new();
    nest.clone("site");
    nest.sh(
        "folder/site",
        "echo x > f && git add f && git stash push -q && \
             git reflog expire --expire=now --all && git gc -q --prune=now",
    );
    nest.assert_loses("site", [0, 0, 1]);
}

#[test]
fn a_stray_file_among_a_nested_repos_worktrees_doesnt_stop_the_check() {
    let nest = Nest::new();
    nest.clone("site");
    nest.sh(
        "folder/site",
        "echo y > new && mkdir .git/worktrees && touch .git/worktrees/.DS_Store",
    );
    nest.assert_loses("site", [1, 0, 0]);
}

#[test]
fn a_graft_doesnt_make_a_commit_look_pushed() {
    let nest = Nest::new();
    nest.clone("site");
    nest.sh(
        "folder/site",
        "git checkout -q -b mine && commit mine && git checkout -q main && \
             echo \"$(git rev-parse origin/main) $(git rev-parse mine)\" > .git/info/grafts",
    );
    nest.assert_loses("site", [0, 1, 0]);
}

#[test]
fn what_a_paused_rebase_or_merge_stashed_counts_as_a_stash() {
    let assert_held = |script: &str, lost: [usize; 3]| {
        let nest = Nest::new();
        nest.clone("site");
        nest.sh(
            "folder/site",
            &format!("echo a > f && git add f && commit f && echo b > f && {script}"),
        );
        nest.assert_loses("site", lost);
    };
    assert_held(
        "! git rebase -q --autostash -x false HEAD~1 2>/dev/null",
        [0, 1, 1],
    );
    let diverge = "git stash push -q && git checkout -q -b other && echo o > g && git add g && \
                       commit o && git checkout -q main && echo m > g && git add g && commit m && \
                       git stash pop -q";
    assert_held(
        &format!(
            "{diverge} && ! git rebase -q --apply --no-update-refs --autostash other >/dev/null 2>&1"
        ),
        [1, 3, 1],
    );
    assert_held(
        &format!(
            "{diverge} && ! git merge -q --autostash other >/dev/null 2>&1 && \
                 git checkout -q HEAD -- g"
        ),
        [0, 3, 1],
    );

    let nest = Nest::new();
    nest.sh(
        "origin",
        "git worktree add -q -b linked ../folder/linked && cd ../folder/linked && \
             echo a > f && git add f && commit f && echo b > f && \
             ! git rebase -q --autostash -x false HEAD~1 2>/dev/null",
    );
    nest.assert_loses("linked", [0, 0, 1]);

    nest.sh(
        "folder",
        "git init -q home && cd home && commit one && echo a > f && git add f && commit f && \
             git worktree add -q -b side ../../side && cd ../../side && echo b > f && \
             ! git rebase -q --autostash -x false HEAD~1 2>/dev/null",
    );
    nest.assert_loses("home", [0, 2, 1]);
}

#[test]
fn what_a_git_directory_outside_the_folder_keeps_isnt_lost_however_it_is_reached() {
    let nest = Nest::new();
    nest.sh(
        "origin",
        "git worktree add -q -b linked ../folder/linked && git checkout -q -b mine && commit mine",
    );
    nest.sh("folder/linked", "commit kept && echo x > f && git add f");
    nest.sh("folder/linked", "git stash push -q");
    nest.assert_loses("linked", [0, 0, 0]);
    nest.sh("folder/linked", "git checkout -q --detach && commit lost");
    nest.assert_loses("linked", [0, 1, 0]);
    nest.sh("folder/linked", "git checkout -q --orphan unborn");
    nest.assert_loses("linked", [0, 0, 0]);

    nest.sh("folder", "mkdir far && ln -s ../../origin/.git far/.git");
    nest.assert_loses("far", [0, 0, 0]);

    nest.sh(
        "folder",
        "git init -q home && cd home && commit one && git worktree add -q -b side ../side",
    );
    nest.sh(".", "ln -s folder reached");
    let reached = Nest::unsaved_within("side", nest.base.join("reached"));
    let work = Work {
        unpushed_commits: 1,
        ..Work::default()
    };
    assert_eq!(reached.expect("reads"), Unsaved::of(work));
}

impl Nest {
    /// A clone with a file `f` that git has to read again, and a program
    /// `run`, which leaves a file `ran` beside the folder.
    fn trap(&self, name: &str) {
        self.clone(name);
        let ran = self.base.join("ran");
        let script = format!("#!/bin/sh\ntouch '{}'\ncat\n", ran.display());
        std::fs::write(self.base.join("run"), script).expect("writes");
        self.sh(
            &format!("folder/{name}"),
            "chmod +x ../../run && echo '* filter=x' > .gitattributes && echo x > f && \
                 git add . && commit files && touch -t 200001010000 f",
        );
    }

    fn ran(&self) -> bool {
        self.base.join("ran").exists()
    }

    #[track_caller]
    fn assert_uncheckable(&self, repo: &str) {
        let found = Self::unsaved_within(repo, self.base.join("folder"));
        assert!(!self.ran(), "{repo} ran a program: {found:?}");
        assert!(found.is_err(), "{repo}: {found:?}");
    }
}

#[test]
fn a_nested_repos_file_system_monitor_isnt_run() {
    let nest = Nest::new();
    nest.trap("site");
    nest.sh(
        "folder/site",
        "echo y > new && git config core.fsmonitor ../../run",
    );
    nest.assert_loses("site", [1, 1, 0]);
    assert!(!nest.ran());
}

#[test]
fn a_nested_repo_with_filters_of_its_own_cant_be_checked_and_they_arent_run() {
    let included = "printf '[filter \"x\"]\\nclean = ../../run\\n' > .git/more";
    for (name, set) in [
        ("clean", "git config filter.x.clean ../../run"),
        ("process", "git config filter.x.process ../../run"),
        (
            "included",
            &format!("{included} && git config include.path more"),
        ),
        (
            "included-if",
            &format!("{included} && git config includeIf.gitdir:**/.git.path more"),
        ),
        (
            "worktree",
            "git config extensions.worktreeConfig true && \
                 git config --worktree filter.x.clean ../../run",
        ),
    ] {
        let nest = Nest::new();
        nest.trap(name);
        nest.sh(&format!("folder/{name}"), set);
        nest.assert_uncheckable(name);
    }
}

#[test]
fn a_submodules_filters_arent_run_for_the_repo_it_is_in() {
    let nest = Nest::new();
    nest.trap("lib");
    nest.clone("site");
    nest.sh(
        "folder/site",
        "git -c protocol.file.allow=always submodule --quiet add \"$PWD/../lib\" sub && commit sub && \
             cd sub && git config filter.x.clean ../../../run && touch -t 200001010000 f",
    );
    nest.assert_loses("site", [0, 1, 0]);
    assert!(!nest.ran());
    nest.assert_uncheckable("site/sub");
    nest.sh("folder/site/sub", "commit more");
    nest.assert_loses("site", [1, 1, 0]);
}

#[test]
fn a_nested_partial_clone_isnt_fetched_into() {
    let nest = Nest::new();
    nest.trap("site");
    nest.sh(
        "folder/site",
        "tree=$(git rev-parse 'HEAD^{tree}') && \
             rm -f .git/objects/$(echo $tree | cut -c1-2)/$(echo $tree | cut -c3-) && \
             git config core.repositoryFormatVersion 1 && \
             git config extensions.partialClone origin && \
             git config remote.origin.promisor true && \
             git config remote.origin.url ../../origin && \
             git config remote.origin.uploadpack ../../run",
    );
    nest.assert_uncheckable("site");
}

#[test]
fn a_nested_repo_with_its_work_tree_elsewhere_cant_be_checked() {
    let nest = Nest::new();
    nest.clone("site");
    nest.sh("folder", "mkdir empty && echo x > site/new");
    for elsewhere in ["../../empty", "../.."] {
        nest.sh(
            "folder/site",
            &format!("git config core.worktree {elsewhere}"),
        );
        nest.assert_uncheckable("site");
    }
}

#[test]
fn no_other_program_a_nested_repos_config_names_is_run() {
    let nest = Nest::new();
    nest.trap("site");
    nest.sh(
        "folder/site",
        "echo '* diff=x merge=x' > .git/info/attributes && \
             for key in alias.status alias.config alias.remote alias.rev-parse alias.rev-list; do \
                 git config $key '!../../run'; done && \
             for key in core.pager pager.status pager.config pager.rev-list diff.external \
                 diff.x.command diff.x.textconv merge.x.driver gpg.program credential.helper \
                 core.askPass core.sshCommand core.gitProxy core.editor filter.x.smudge \
                 core.alternateRefsCommand hook.x.command; do \
                 git config $key \"$PWD/../../run\"; done && \
             git config hook.x.event post-index-change && git config log.showSignature true && \
             git config submodule.recurse true && git config status.submoduleSummary true && \
             mkdir -p .git/hooks && cp ../../run .git/hooks/post-index-change && \
             git config core.hooksPath .git/hooks",
    );
    nest.assert_loses("site", [0, 1, 0]);
    assert!(!nest.ran());
}

/// Runs itself again with a global config of its own, which a process
/// can't change for itself safely.
#[test]
fn the_users_own_filter_is_run_in_a_nested_repo_unless_the_repo_extends_it() {
    const BASE: &str = "NESTED_FILTER_TEST";
    if let Some(base) = std::env::var_os(BASE) {
        let within = PathBuf::from(base).join("folder");
        let found = Nest::unsaved_within("site", within.clone()).expect("reads");
        let work = Work {
            unpushed_commits: 1,
            ..Work::default()
        };
        assert_eq!(found, Unsaved::of(work));
        assert!(Nest::unsaved_within("extended", within).is_err());
        return;
    }
    let nest = Nest::new();
    nest.trap("site");
    nest.trap("extended");
    nest.sh(
        "folder/extended",
        "git config lfs.extension.x.clean ../../run",
    );
    nest.sh(".", "git config -f global filter.x.clean \"$PWD/run\"");
    let name = "tests::the_users_own_filter_is_run_in_a_nested_repo_unless_the_repo_extends_it";
    let again = Command::new(std::env::current_exe().expect("a test binary"))
        .args(["--exact", name])
        .env("GIT_CONFIG_GLOBAL", nest.base.join("global"))
        .env(BASE, &nest.base)
        .output()
        .expect("runs");
    let said = String::from_utf8_lossy(&again.stdout);
    assert!(again.status.success(), "{said}");
    assert!(said.contains("1 passed"), "{said}");
    assert!(nest.ran(), "the user's filter");
}

#[test]
fn dirty_files_and_detached_commits_are_counted() {
    let tmp = tempfile::tempdir().expect("a temp dir");
    let dir = tmp.path().canonicalize().expect("exists");
    let sh = |script: &str| {
        assert!(
            Command::new("sh")
                .arg("-c")
                .arg(script)
                .current_dir(&dir)
                .status()
                .expect("succeeds")
                .success()
        );
    };
    let commit = "git -c user.name=t -c user.email=t@t commit -q --allow-empty -m";
    sh(&format!("git init -q -b main && {commit} init"));
    assert_eq!(Git.dirty_files(&at(&dir)).expect("succeeds"), 0);
    sh("echo x > new.txt && echo y > other.txt");
    assert_eq!(Git.dirty_files(&at(&dir)).expect("succeeds"), 2);
    assert_eq!(Git.unreachable_commits(&at(&dir)).expect("succeeds"), 0);
    sh(&format!("git checkout -q --detach && {commit} detached"));
    assert_eq!(Git.unreachable_commits(&at(&dir)).expect("succeeds"), 1);
}

#[test]
fn a_commit_splits_into_files_with_counts() {
    let out = "diff --git a/src/a.rs b/src/a.rs\nindex 1..2 100644\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,2 +1,2 @@\n-old\n+new\n keep\ndiff --git a/img.png b/img.png\nBinary files a/img.png and b/img.png differ\n";
    let files = split_commit(out, false);
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].0.path, PathBuf::from("src/a.rs"));
    assert_eq!(
        files[0].0.lines(),
        Lines::Counted {
            added: 1,
            removed: 1
        }
    );
    assert_eq!(files[1].0.path, PathBuf::from("img.png"));
    assert_eq!(files[1].0.lines(), Lines::Binary);
}

#[test]
fn commit_paths_survive_quoting_tabs_and_deletions() {
    let out = concat!(
        "diff --git \"a/q\\\"x.rs\" \"b/q\\\"x.rs\"\n--- \"a/q\\\"x.rs\"\n+++ \"b/q\\\"x.rs\"\n@@ -1 +1 @@\n-a\n+b\n",
        "diff --git a/my file.rs b/my file.rs\n--- a/my file.rs\t\n+++ b/my file.rs\t\n@@ -1 +1 @@\n-a\n+b\n",
        "diff --git \"a/caf\\303\\251.rs\" \"b/caf\\303\\251.rs\"\ndeleted file mode 100644\n--- \"a/caf\\303\\251.rs\"\n+++ /dev/null\n@@ -1 +0,0 @@\n-a\n",
        "diff --git a/mode.sh b/mode.sh\nold mode 100644\nnew mode 100755\n",
        "diff --git a/dir b/x b/dir b/x\nold mode 100644\nnew mode 100755\n",
    );
    let paths: Vec<_> = split_commit(out, false)
        .into_iter()
        .map(|(c, _)| c.path)
        .collect();
    assert_eq!(
        paths,
        [
            PathBuf::from("q\"x.rs"),
            PathBuf::from("my file.rs"),
            PathBuf::from("caf\u{e9}.rs"),
            PathBuf::from("mode.sh"),
            PathBuf::from("dir b/x"),
        ]
    );
}

#[test]
fn a_cut_commit_says_so_in_its_last_file() {
    let out = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,2 +1,2 @@\n-a\n+b\ndiff --git a/b.rs b/b.rs\n--- a/b.rs\n+++ b/b.rs\n@@ -1 +1 @@\n-x\n+par";
    let files = split_commit(out, true);
    let text = |i: usize| match &files[i].1 {
        FileDiff::Text { lines, .. } => lines.clone(),
        FileDiff::Binary { .. } => panic!("text"),
    };
    assert!(text(0).iter().all(|l| !l.contains("too big")));
    assert!(
        text(1)
            .last()
            .is_some_and(|l| l.contains("too big to show")),
        "{:?}",
        text(1)
    );
}

fn commit_file(dir: &Path, name: &str, text: &str) -> CommitSha {
    std::fs::write(dir.join(name), text).expect("writes");
    run_git(dir, &["--literal-pathspecs", "add", name]);
    run_git(dir, &["commit", "-q", "-m", &format!("write {name}")]);
    head_sha(dir)
}

fn head_sha(dir: &Path) -> CommitSha {
    let sha = run_git(dir, &["rev-parse", "HEAD"]);
    sha.parse().expect("a sha")
}

fn paths_in(repo: &RepoRoot, range: &DiffRange) -> Vec<PathBuf> {
    let read = Git.range_changes(repo, range).expect("reads");
    read.files.into_iter().map(|c| c.path).collect()
}

fn lines_of(repo: &RepoRoot, read: &ReadRange, change: &Change) -> Vec<String> {
    match Git.range_file_diff(repo, read, change).expect("reads") {
        FileDiff::Text { lines, .. } => lines,
        FileDiff::Binary { .. } => panic!("expected text"),
    }
}

fn on(base: BranchBase, head: &str) -> BranchRange {
    BranchRange {
        base,
        head: branch(head),
    }
}

#[test]
fn a_commits_files_are_what_it_changed_from_nothing_or_from_its_parent() {
    let (_tmp, origin, _) = clone_with(&[("a.txt", "hello\n")]);
    let repo = RepoRoot::new(origin.clone()).expect("absolute");
    let root = DiffRange::Commit(head_sha(&origin));
    let RangeFiles { read, files } = Git.range_changes(&repo, &root).expect("reads");
    assert_eq!(paths_in(&repo, &root), [Path::new("a.txt")]);
    assert_eq!(lines_of(&repo, &read, &files[0])[1..], ["+hello"]);

    let second = DiffRange::Commit(commit_file(&origin, "a.txt", "hello\nworld\n"));
    let RangeFiles { read, files } = Git.range_changes(&repo, &second).expect("reads");
    assert_eq!(paths_in(&repo, &second), [Path::new("a.txt")]);
    assert_eq!(lines_of(&repo, &read, &files[0])[1..], [" hello", "+world"]);
}

#[test]
fn a_merge_commit_shows_only_what_it_brought_to_its_first_parent() {
    let (_tmp, _origin, work) = clone_with(&[("a.txt", "one\n")]);
    run_git(&work, &["checkout", "-q", "-b", "side"]);
    commit_file(&work, "side.txt", "side\n");
    run_git(&work, &["checkout", "-q", "main"]);
    commit_file(&work, "main.txt", "main\n");
    run_git(&work, &["merge", "-q", "--no-ff", "-m", "merge", "side"]);
    let sha = head_sha(&work);
    let repo = RepoRoot::new(work.clone()).expect("absolute");
    let merge = DiffRange::Commit(sha.clone());
    let RangeFiles { read, files } = Git.range_changes(&repo, &merge).expect("reads");
    assert_eq!(paths_in(&repo, &merge), [Path::new("side.txt")]);
    assert_eq!(lines_of(&repo, &read, &files[0])[1..], ["+side"]);
    let whole = Git.commit_diff(&at(&work), &sha).expect("reads");
    let whole: Vec<_> = whole.iter().map(|(c, _)| c.path.as_path()).collect();
    assert_eq!(whole, [Path::new("side.txt")]);
}

#[test]
fn a_commit_that_renames_a_file_reads_the_same_whole_and_file_by_file() {
    let (_tmp, _origin, work) = clone_with(&[("old.txt", "one\ntwo\nthree\n")]);
    for (key, value) in [
        ("diff.renames", "copies"),
        ("diff.noprefix", "true"),
        ("diff.mnemonicPrefix", "true"),
        ("color.diff", "always"),
    ] {
        run_git(&work, &["config", key, value]);
    }
    run_git(&work, &["mv", "old.txt", "new.txt"]);
    run_git(&work, &["commit", "-q", "-m", "rename"]);
    let sha = head_sha(&work);
    let repo = RepoRoot::new(work.clone()).expect("absolute");
    let whole = Git.commit_diff(&at(&work), &sha).expect("reads");
    let range = DiffRange::Commit(sha);
    let RangeFiles {
        read,
        files: listed,
    } = Git.range_changes(&repo, &range).expect("reads");
    let changes: Vec<Change> = whole.iter().map(|(change, _)| change.clone()).collect();
    assert_eq!(changes, listed);
    assert_eq!(listed.len(), 2);
    for (change, diff) in &whole {
        let alone = Git.range_file_diff(&repo, &read, change).expect("reads");
        assert_eq!(diff, &alone, "{change:?}");
    }
}

#[test]
fn a_head_on_something_that_is_no_branch_is_unreadable() {
    let (_tmp, _origin, work) = clone_with(&[("a.txt", "one\n")]);
    run_git(&work, &["update-ref", "refs/other/x", "HEAD"]);
    run_git(&work, &["symbolic-ref", "HEAD", "refs/other/x"]);
    assert!(Git.head(&at(&work)).is_err());
}

#[test]
fn a_default_branch_that_isnt_origins_leaves_the_usual_ones() {
    let (_tmp, _origin, work) = clone_with(&[("a.txt", "one\n")]);
    run_git(
        &work,
        &["update-ref", "refs/remotes/upstream/develop", "HEAD"],
    );
    let repo = RepoRoot::new(work.clone()).expect("absolute");
    let main = Git.remote_branch(&repo, &branch("main")).expect("reads");
    for elsewhere in ["refs/heads/main", "refs/remotes/upstream/develop"] {
        run_git(
            &work,
            &["symbolic-ref", "refs/remotes/origin/HEAD", elsewhere],
        );
        assert_eq!(
            Git.trunk(&repo).expect("reads"),
            main.clone().into(),
            "{elsewhere}"
        );
    }
}

#[test]
fn a_repos_refs_say_the_trunk_that_origins_head_names_until_that_is_gone() {
    let (_tmp, _origin, work) = clone_with(&[("a.txt", "one\n")]);
    let repo = RepoRoot::new(work.clone()).expect("absolute");
    let trunk = || {
        let trunk = Git.refs(&repo).expect("reads").trunk().clone();
        assert_eq!(trunk, Git.trunk(&repo).expect("reads"));
        trunk
    };
    let (develop, head) = ("refs/remotes/origin/develop", "refs/remotes/origin/HEAD");
    let newer = commit_file(&work, "b.txt", "two\n");
    run_git(&work, &["update-ref", develop, "HEAD"]);
    run_git(&work, &["symbolic-ref", head, develop]);
    let named = remote_branch("develop", newer.as_str());
    assert_eq!(trunk(), Trunk::OnOrigin(named));
    run_git(&work, &["update-ref", "-d", develop]);
    let main = Git.remote_branch(&repo, &branch("main")).expect("reads");
    assert_eq!(trunk(), main.into());
    run_git(&work, &["update-ref", "-d", "refs/remotes/origin/main"]);
    assert_eq!(trunk(), Trunk::Assumed);
}

#[test]
fn the_logs_of_branches_leave_out_one_that_is_gone() {
    let (_tmp, _origin, work) = clone_with(&[("a.txt", "one\n")]);
    let [main, gone] = ["main", "gone"].map(|name| local_ref(&branch(name)));
    let logs = Git::reflogs(&work, &[gone.clone(), main.clone()]).expect("reads");
    assert_eq!(logs.keys().collect::<Vec<_>>(), [&main]);
    let logs = Git::reflogs(&work, std::slice::from_ref(&gone)).expect("reads");
    assert!(!logs.contains_key(&gone));
    run_git(&work, &["checkout", "-q", "--orphan", "unborn"]);
    Git::reflogs(&work, &[gone]).expect("reads with no commit checked out");
}

#[test]
fn a_branch_is_gone_from_its_remote_though_one_ending_in_its_name_is_there() {
    let (_tmp, origin, work) = clone_with(&[("a.txt", "one\n")]);
    run_git(&work, &["checkout", "-q", "-b", "fix"]);
    commit_file(&work, "fix.txt", "fix\n");
    run_git(&work, &["push", "-q", "-u", "origin", "fix"]);
    run_git(&origin, &["branch", "team/fix"]);
    run_git(&origin, &["branch", "-D", "fix"]);
    let repo = RepoRoot::new(work).expect("absolute");
    assert_eq!(
        Git.branch_state(&repo, &branch("fix")).expect("reads"),
        BranchState::Safe
    );
}

#[test]
fn a_worktree_is_made_from_the_branch_and_not_from_a_tag_of_its_name() {
    let (tmp, origin, work) = clone_with(&[("a.txt", "one\n")]);
    let main = head_sha(&origin);
    for name in ["tracked", "reviewed"] {
        run_git(&origin, &["branch", name]);
    }
    run_git(&work, &["fetch", "-q"]);
    run_git(&work, &["branch", "local"]);
    commit_file(&work, "b.txt", "two\n");
    for tag in ["local", "origin/main", "origin/tracked", "origin/reviewed"] {
        run_git(&work, &["tag", tag]);
    }
    let repo = RepoRoot::new(work.clone()).expect("absolute");
    let layout = agent_core::paths::Layout::new(tmp.path().join("made")).expect("absolute");
    let remote = |name: &str| {
        let found = Git.remote_branch(&repo, &branch(name)).expect("asks");
        found.expect("on origin")
    };
    let local = Git.local_branch(&repo, &branch("local")).expect("asks");
    let on = |name: &str| Head::Branch(branch(name));
    for (name, start, head) in [
        (
            "base",
            WorktreeStart::DefaultBase(Git.base(&repo).expect("asks").expect("a base")),
            Head::Detached,
        ),
        (
            "local",
            WorktreeStart::Branch(local.expect("there")),
            on("local"),
        ),
        (
            "tracked",
            WorktreeStart::TrackRemote(remote("tracked")),
            on("tracked"),
        ),
        (
            "reviewed",
            WorktreeStart::AtRemote(remote("reviewed")),
            on("reviewed"),
        ),
    ] {
        let made = layout.worktree(&repo, name.parse().expect("a name"));
        Git.add_worktree(&repo, &made, &start).expect(name);
        assert_eq!(head_sha(made.path()), main, "{name}");
        let checkout = model::Checkout::Agent(made);
        assert_eq!(Git.head(&checkout).expect("reads"), head, "{name}");
    }
    let merge = run_git(&work, &["config", "branch.tracked.merge"]);
    assert_eq!(merge, "refs/heads/tracked");
}

#[test]
fn a_tag_with_a_branchs_name_is_never_taken_for_the_branch() {
    let (_tmp, _origin, work) = clone_with(&[("a.txt", "one\n")]);
    run_git(&work, &["checkout", "-q", "-b", "fix"]);
    run_git(&work, &["tag", "fix"]);
    commit_file(&work, "fix.txt", "fix\n");
    let tip = commit_file(&work, "more.txt", "more\n");
    run_git(&work, &["tag", "main"]);
    run_git(&work, &["tag", "origin/main"]);

    let repo = RepoRoot::new(work.clone()).expect("absolute");
    let fix = branch("fix");
    let found = Git.local_branch(&repo, &fix).expect("asks");
    assert_eq!(found, Some(local_branch("fix", tip.as_str())));
    let refs = Git.refs(&repo).expect("lists");
    let listed = &refs.branches().local;
    assert_eq!(
        listed.iter().map(LocalBranch::name).collect::<Vec<_>>(),
        [&fix, &branch("main")]
    );
    assert_eq!(listed[0].tip(), &tip);
    assert_eq!(
        Git.head(&at(&work)).expect("reads"),
        Head::Branch(fix.clone())
    );
    let facts = Git.facts(&at(&work), &BTreeMap::new()).expect("reads");
    assert_eq!(
        facts.compared,
        Compared::Branch {
            branch: fix.clone(),
            base: BranchBase::from(&remote_branch("main", "a1"))
        }
    );
    assert_eq!((facts.ahead, facts.changed.len()), (2, 2));
    assert_eq!(
        Git.branch_state(&repo, &fix).expect("reads"),
        BranchState::Unmerged {
            ahead: NonZeroUsize::new(2).expect("two")
        }
    );
    for base in [
        BranchBase::from(&local_branch("main", "a1")),
        BranchBase::from(&remote_branch("main", "a1")),
    ] {
        let range = on(base, "fix");
        assert_eq!(
            Git.range_log(&repo, &range).expect("reads").commits.len(),
            2
        );
        assert_eq!(
            paths_in(&repo, &DiffRange::Branch(range)),
            [Path::new("fix.txt"), Path::new("more.txt")]
        );
    }
}

#[test]
fn a_base_only_on_origin_is_read_from_there() {
    let (_tmp, origin, work) = clone_with(&[("a.txt", "one\n")]);
    run_git(&origin, &["checkout", "-q", "-b", "parent"]);
    commit_file(&origin, "parent.txt", "parent\n");
    run_git(&work, &["fetch", "-q"]);
    run_git(&work, &["checkout", "-q", "-b", "child", "origin/parent"]);
    let tip = commit_file(&work, "child.txt", "child\n");
    let repo = RepoRoot::new(work).expect("absolute");
    assert_eq!(
        Git.local_branch(&repo, &branch("parent")).expect("asks"),
        None
    );
    let range = on(BranchBase::from(&remote_branch("parent", "a1")), "child");
    assert_eq!(
        Git.range_log(&repo, &range).expect("reads").commits,
        [Commit {
            sha: tip,
            subject: "write child.txt".into()
        }]
    );
    assert_eq!(
        paths_in(&repo, &DiffRange::Branch(range)),
        [Path::new("child.txt")]
    );
}

/// `low`, `mid` and `top`, each with a commit on top of the one before,
/// and `top` checked out.
fn stack_of_three() -> (tempfile::TempDir, PathBuf) {
    let (tmp, _origin, work) = clone_with(&[("a.txt", "one\n")]);
    for name in ["low", "mid", "top"] {
        run_git(&work, &["checkout", "-q", "-b", name]);
        commit_file(&work, &format!("{name}.txt"), "one\n");
    }
    (tmp, work)
}

fn stacks<const N: usize>(bases: [(&str, BranchBase); N]) -> BTreeMap<BranchName, BranchBase> {
    bases.map(|(head, base)| (branch(head), base)).into()
}

fn subjects(work: &Path, compared: &Compared) -> Vec<String> {
    let log = Git.branch_log(&at(work), compared).expect("reads");
    log.commits.into_iter().map(|c| c.subject).collect()
}

#[test]
fn a_stacked_checkout_is_read_against_the_branch_under_it_with_its_uncommitted_work() {
    let (_tmp, work) = stack_of_three();
    std::fs::write(work.join("top.txt"), "one\ntwo\n").expect("writes");
    std::fs::write(work.join("new.txt"), "x\n").expect("writes");
    let mid = BranchBase::from(&local_branch("mid", "a1"));
    run_git(&work, &["branch", "-q", "copy", "mid"]);
    run_git(&work, &["push", "-q", "origin", "copy:only-there"]);
    run_git(&work, &["fetch", "-q"]);
    let on_origin = BranchBase::from(&remote_branch("only-there", "a1"));
    let origin_main = BranchBase::from(&remote_branch("main", "a1"));
    let gone = BranchBase::from(&local_branch("gone", "a1"));
    let tree = run_git(&work, &["rev-parse", "HEAD^{tree}"]);
    let root = run_git(&work, &["commit-tree", "-m", "root", &tree]);
    run_git(&work, &["branch", "-q", "unrelated", &root]);
    let unrelated = BranchBase::from(&local_branch("unrelated", "a1"));
    let whole = ["write top.txt", "write mid.txt", "write low.txt"];
    for (stacked, base, commits) in [
        (("top", mid.clone()), &mid, &whole[..1]),
        (("top", on_origin.clone()), &on_origin, &whole[..1]),
        (("top", gone), &origin_main, &whole),
        (("another", mid.clone()), &origin_main, &whole),
        (("top", unrelated), &origin_main, &whole),
    ] {
        let facts = Git.facts(&at(&work), &stacks([stacked])).expect("reads");
        assert_eq!(facts.compared.base(), Some(base));
        assert_eq!((facts.ahead, facts.behind), (commits.len(), 0));
        assert_eq!(subjects(&work, &facts.compared), commits);
        assert_eq!(facts.changed.len(), commits.len() + 1);
        assert_eq!(facts.pending.len(), 2);
        let mut changed = facts.changed.iter();
        let top = changed.find(|c| c.path == Path::new("top.txt"));
        let fork = DiffBase::from(&facts.compared);
        let FileDiff::Text { lines, .. } = Git
            .file_diff(&at(&work), top.expect("changed"), &fork)
            .expect("reads")
        else {
            panic!("expected text");
        };
        assert_eq!(lines[1..], ["+one", "+two"]);
    }
}

#[test]
fn a_checkout_that_changes_branch_is_read_as_one_branch_or_the_other() {
    let (_tmp, work) = stack_of_three();
    let base = |name| BranchBase::from(&local_branch(name, "a1"));
    let stacked = stacks([("mid", base("low")), ("top", base("mid"))]);
    let top = Git.facts(&at(&work), &stacked).expect("reads").compared;
    run_git(&work, &["checkout", "-q", "mid"]);
    assert_eq!(subjects(&work, &top), ["write top.txt"]);
    let facts = Git.facts(&at(&work), &stacked).expect("reads");
    assert_eq!(
        (facts.compared.base(), facts.ahead),
        (Some(&base("low")), 1)
    );
    assert_eq!(subjects(&work, &facts.compared), ["write mid.txt"]);

    run_git(&work, &["checkout", "-q", "--detach", "top"]);
    let detached = Git.facts(&at(&work), &stacked).expect("reads").compared;
    run_git(&work, &["checkout", "-q", "--detach", "low"]);
    let all = ["write top.txt", "write mid.txt", "write low.txt"];
    assert_eq!(subjects(&work, &detached), all);
}

#[test]
fn a_branch_moved_onto_the_trunk_is_read_against_it_though_its_pull_request_isnt() {
    let (tmp, work) = stack_of_three();
    let repo = RepoRoot::new(work.clone()).expect("absolute");
    let mid = BranchBase::from(&local_branch("mid", "a1"));
    let stacked = stacks([("top", mid.clone())]);
    let range = on(mid.clone(), "top");
    let read = || {
        let facts = Git.facts(&at(&work), &stacked).expect("reads");
        let log = Git.range_log(&repo, &range).expect("reads");
        assert_eq!(log.base.as_ref(), facts.compared.base());
        let listed: Vec<_> = log.commits.iter().map(|c| c.subject.clone()).collect();
        assert_eq!(subjects(&work, &facts.compared), listed);
        let asked = DiffRange::Branch(range.clone());
        let RangeFiles { read, files } = Git.range_changes(&repo, &asked).expect("reads");
        let base = facts.compared.base().expect("a base").clone();
        assert_eq!(*read.range(), DiffRange::Branch(on(base, "top")));
        assert_eq!(facts.changed.len(), files.len());
        assert_eq!(lines_of(&repo, &read, &files[0])[1..], ["+one"]);
        (facts.compared.base().cloned(), listed)
    };
    run_git(&work, &["checkout", "-q", "mid"]);
    run_git(&work, &["commit", "-q", "--amend", "-m", "amended"]);
    run_git(&work, &["checkout", "-q", "top"]);
    let both = ["write top.txt", "write mid.txt"].map(String::from);
    assert_eq!(read(), (Some(mid), both.to_vec()));

    let origin = tmp.path().join("origin");
    commit_file(&origin, "mid.txt", "one\n");
    commit_file(&origin, "low.txt", "one\n");
    run_git(&work, &["fetch", "-q"]);
    run_git(&work, &["rebase", "-q", "--onto", "origin/main", "top~1"]);
    let trunk = BranchBase::from(&remote_branch("main", "a1"));
    assert_eq!(read(), (Some(trunk), both[..1].to_vec()));
}

#[test]
fn a_branch_still_on_its_parent_is_read_against_it_though_both_merged_the_trunk() {
    let (_tmp, origin, work) = clone_with(&[("a.txt", "one\n")]);
    run_git(&work, &["checkout", "-q", "-b", "mid"]);
    commit_file(&work, "mid.txt", "one\n");
    let older =
        "alias.older=!GIT_COMMITTER_DATE='2020-01-01T00:00:00Z' git commit -q --amend --no-edit";
    run_git(&work, &["-c", older, "older"]);
    run_git(&work, &["branch", "-q", "top"]);
    for (trunk, into) in [("one.txt", &["mid", "top"][..]), ("two.txt", &["top"])] {
        commit_file(&origin, trunk, "one\n");
        run_git(&work, &["fetch", "-q"]);
        for branch in into {
            run_git(&work, &["checkout", "-q", branch]);
            run_git(
                &work,
                &["merge", "-q", "--no-ff", "-m", branch, "origin/main"],
            );
        }
    }
    let mid = BranchBase::from(&local_branch("mid", "a1"));
    let facts = Git.facts(&at(&work), &stacks([("top", mid.clone())]));
    assert_eq!(facts.expect("reads").compared.base(), Some(&mid));
}

#[test]
fn a_path_that_reads_as_a_pattern_is_only_that_file() {
    let (_tmp, _origin, work) = clone_with(&[("a.txt", "one\n")]);
    run_git(&work, &["checkout", "-q", "-b", "fix"]);
    commit_file(&work, "[ab].rs", "pattern\n");
    commit_file(&work, "a.rs", "a\n");
    std::fs::write(work.join("a.rs"), "a\nedited\n").expect("writes");
    let repo = RepoRoot::new(work.clone()).expect("absolute");
    let main = BranchBase::from(&local_branch("main", "a1"));
    let range = DiffRange::Branch(on(main.clone(), "fix"));
    let RangeFiles { read, files } = Git.range_changes(&repo, &range).expect("reads");
    let odd = files
        .iter()
        .find(|c| c.path == Path::new("[ab].rs"))
        .expect("listed");
    assert_eq!(lines_of(&repo, &read, odd)[1..], ["+pattern"]);
    let FileDiff::Text { lines, .. } = Git
        .file_diff(&at(&work), odd, &DiffBase::Fork(main))
        .expect("reads")
    else {
        panic!("expected text");
    };
    assert_eq!(lines[1..], ["+pattern"]);
}

struct BranchRepo {
    _tmp: tempfile::TempDir,
    world: World,
    origin: PathBuf,
    work: PathBuf,
}

impl BranchRepo {
    /// A clone with a branch in each state, named for it. Origin deleted `gone`
    /// after it was squash-merged, and that wasn't fetched.
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("a temp dir");
        let (origin, work) = (tmp.path().join("origin"), tmp.path().join("work"));
        run_git(
            tmp.path(),
            &["init", "-q", "--bare", "-b", "main", "origin"],
        );
        run_git(tmp.path(), &["clone", "-q", "origin", "work"]);
        let commit = ["commit", "-q", "--allow-empty", "-m", "one"];
        run_git(&work, &["switch", "-q", "-C", "main"]);
        run_git(&work, &commit);
        let work_on = |branches: &[&str]| {
            for branch in branches {
                run_git(&work, &["switch", "-q", "-c", branch, "main"]);
                std::fs::write(work.join(branch), branch).expect("writes");
                run_git(&work, &["add", branch]);
                run_git(&work, &commit);
            }
            run_git(&work, &["switch", "-q", "main"]);
        };
        work_on(&["merged", "merged-2"]);
        run_git(&work, &["merge", "-q", "--ff-only", "merged"]);
        run_git(&work, &["merge", "-q", "--no-ff", "--no-edit", "merged-2"]);
        run_git(&work, &["branch", "new"]);
        run_git(&work, &["switch", "-q", "-c", "new-2"]);
        work_on(&["ahead", "gone", "parent", "pushed"]);
        run_git(&work, &["merge", "-q", "--squash", "gone"]);
        run_git(&work, &["commit", "-q", "-m", "gone (#1)"]);
        let push = ["push", "-q", "-u", "origin", "main", "ahead", "gone"];
        run_git(&work, &[&push[..], &["pushed"]].concat());
        run_git(&origin, &["branch", "-D", "gone"]);
        run_git(&work, &["branch", "--no-track", "never", "parent"]);
        run_git(&work, &["branch", "--track", "child", "parent"]);
        run_git(&work, &["branch", "-D", "parent"]);
        run_git(&work, &["branch", "--track", "new-3", "origin/main"]);
        run_git(&work, &["branch", "--track", "on-gone", "origin/gone"]);
        run_git(&work, &["switch", "-q", "ahead"]);
        run_git(&work, &commit);
        run_git(&work, &commit);
        run_git(&work, &["switch", "-q", "main"]);
        run_git(&work, &["worktree", "add", "-q", "-b", "there", "../there"]);
        Self {
            _tmp: tmp,
            world: World::new(),
            origin,
            work,
        }
    }

    fn svc(&self) -> Services<'_> {
        Services {
            vcs: &Git,
            ..self.world.svc()
        }
    }

    fn listed(&self) -> ListedBranches {
        let repo = RepoRoot::new(self.work.clone()).expect("absolute");
        list_branches(self.svc(), repo).expect("lists")
    }
}

fn branches_in(dir: &Path) -> Vec<String> {
    let args = ["for-each-ref", "--format=%(refname:short)", "refs/heads"];
    let listed = run_git(dir, &args);
    listed.lines().map(str::to_string).collect()
}

fn rows(listed: &ListedBranches) -> Vec<(&str, Backing, Selected)> {
    let rows = listed.choices.as_ref().map_or(&[][..], BranchChoices::rows);
    let row = rows.iter();
    row.map(|r| (r.branch.name().as_str(), r.backing, r.selected))
        .collect()
}

#[test]
fn every_branch_says_what_has_its_commits_and_only_ones_gone_from_origin_or_merged_are_selected() {
    let f = BranchRepo::new();
    let listed = f.listed();
    assert_eq!(listed.warning, None);
    let two = NonZeroUsize::new(2).expect("two");
    assert_eq!(
        rows(&listed),
        [
            ("gone", Backing::RemoteGone, Selected::Yes),
            ("merged", Backing::Merged, Selected::Yes),
            ("merged-2", Backing::Merged, Selected::Yes),
            (
                "ahead",
                Backing::Unpushed(Unpushed::Commits(two)),
                Selected::No
            ),
            ("child", Backing::Unpushed(Unpushed::Never), Selected::No),
            ("never", Backing::Unpushed(Unpushed::Never), Selected::No),
            ("new", Backing::New, Selected::No),
            ("new-2", Backing::New, Selected::No),
            ("new-3", Backing::New, Selected::No),
            ("on-gone", Backing::Unpushed(Unpushed::Never), Selected::No),
            ("pushed", Backing::Pushed, Selected::No),
        ]
    );
    let mut choices = listed.choices.expect("eleven");
    choices.toggle(10);
    let deleted = delete_selected(f.svc(), choices);
    assert_eq!(deleted.count.map(usize::from), Some(4));
    assert_eq!(deleted.warnings, Vec::<String>::new());
    let left = "ahead child main never new new-2 new-3 on-gone there";
    assert_eq!(branches_in(&f.work).join(" "), left);
    assert_eq!(branches_in(&f.origin), ["ahead", "main", "pushed"]);
}

#[test]
fn branches_are_listed_and_kept_when_origin_cant_be_pruned() {
    let f = BranchRepo::new();
    let here = branches_in(&f.work);
    let was = |listed: &ListedBranches, name| {
        let rows = rows(listed);
        rows.iter().find(|r| r.0 == name).map(|r| (r.1, r.2))
    };
    let url = run_git(&f.work, &["remote", "get-url", "origin"]);
    run_git(&f.work, &["remote", "set-url", "origin", "../nowhere"]);
    let listed = f.listed();
    let why = listed.warning.as_deref().expect("it failed");
    assert!(why.starts_with("couldn't ask origin: "), "{why}");
    let pushed = Some((Backing::Pushed, Selected::No));
    assert_eq!(was(&listed, "gone"), pushed);

    run_git(&f.work, &["remote", "set-url", "origin", url.trim()]);
    let mirrored = [
        "config",
        "remote.origin.fetch",
        "+refs/heads/*:refs/heads/*",
    ];
    run_git(&f.work, &mirrored);
    assert_eq!(f.listed().warning, None);
    assert_eq!(branches_in(&f.work), here);

    let usual = "+refs/heads/*:refs/remotes/origin/*";
    run_git(&f.work, &["config", "remote.origin.fetch", usual]);
    run_git(&f.work, &["remote", "remove", "origin"]);
    let listed = f.listed();
    assert_eq!(listed.warning, None);
    let never = Some((Backing::Unpushed(Unpushed::Never), Selected::No));
    assert_eq!(was(&listed, "gone"), never);
    assert_eq!(was(&listed, "merged").map(|w| w.0), Some(Backing::Merged));
    assert_eq!(was(&listed, "main"), None);
}

#[test]
fn a_repos_refs_say_which_branches_have_commits_only_this_machine_has() {
    let f = BranchRepo::new();
    let repo = RepoRoot::new(f.work.clone()).expect("absolute");
    let unpushed = || {
        let refs = Git.refs(&repo).expect("reads");
        let all = refs.branches().unpushed.iter();
        all.map(|(b, n)| (b.to_string(), *n)).collect::<Vec<_>>()
    };
    let commits = |n| Unpushed::Commits(NonZeroUsize::new(n).expect("some"));
    let never = |b: &str| (b.to_string(), Unpushed::Never);
    let ahead = ("ahead".to_string(), commits(2));
    assert_eq!(
        unpushed(),
        [ahead, never("child"), never("never"), never("on-gone")]
    );
    let refs = Git.refs(&repo).expect("reads");
    let used = refs.branches().in_worktrees.iter();
    let used: Vec<_> = used.map(BranchName::as_str).collect();
    assert_eq!(used, ["main", "there"]);

    run_git(&f.work, &["push", "-q", "origin", "child", "never"]);
    run_git(&f.work, &["switch", "-q", "never"]);
    run_git(&f.work, &["commit", "-q", "--allow-empty", "-m", "more"]);
    run_git(&f.work, &["switch", "-q", "main"]);
    let without_u = unpushed();
    assert_eq!(
        without_u[1..],
        [("never".to_string(), commits(1)), never("on-gone")]
    );
    let listed = f.listed();
    let child = rows(&listed).into_iter().find(|r| r.0 == "child");
    assert_eq!(child, Some(("child", Backing::Pushed, Selected::No)));

    run_git(&f.work, &["remote", "remove", "origin"]);
    assert_eq!(unpushed(), []);
}

#[test]
fn a_branch_that_was_pushed_moved_or_checked_out_since_it_was_listed_stays() {
    let f = BranchRepo::new();
    let mut choices = f.listed().choices.expect("nine");
    choices.toggle(2);
    choices.toggle(5);
    run_git(&f.work, &["push", "-q", "origin", "gone"]);
    run_git(&f.work, &["branch", "-f", "never", "main"]);
    run_git(&f.work, &["switch", "-q", "merged"]);
    let here = branches_in(&f.work);
    let deleted = delete_selected(f.svc(), choices);
    assert_eq!(deleted.count, None);
    let kept = ["gone", "merged", "never"].map(|b| format!("kept {b}, changed since"));
    assert_eq!(deleted.warnings, kept);
    assert_eq!(branches_in(&f.work), here);
}
