use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::fmt::Display;
use std::io::ErrorKind;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::str::FromStr;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use agent_core::branches::{
    Backing, Base, BranchAge, BranchState, Branches, Checkout, LocalBranch, RemoteBranch, RepoRefs,
    RepoWorktrees, Trunk, Unpushed, WorktreeStart,
};
use agent_core::changes::{
    Added, BranchLog, Change, ChangeKind, Compared, DiffBase, Edit, FileDiff, FileState, Lines,
    RangeFiles, TrackedState, Uncommitted, WorktreeFacts,
};
use agent_core::contents::own_repo::Stage;
use agent_core::contents::{NestedRepo, Unsaved, Work};
use agent_core::model::{self, Head, Worktree};
use agent_core::names::{self, BranchName, NameError, PullRequest, WebLink};
use agent_core::paths::{AgentWorktree, RepoRoot, Searchable, resolved};
use agent_core::ports::{Diffs, Forge, NestedRepos, Refs, Worktrees};
use agent_core::process::{self, Capped, CommandError};
use agent_core::pulls::{
    BranchPullRequest, CheckState, Checks, ChecksRollup, Fetch, HeadSince, Heard, ListError,
    Maturity, Partial, PullCheck, PullChecks, PullRequestHead, PullRequestState, Rest,
    ReviewDecision, ReviewThread, Unlisted, reviewed_pull_request,
};
use agent_core::revision::{
    BaseRef, BranchBase, BranchRange, Commit, CommitSha, DiffRange, ReadRange,
};
use serde_json::Value;

#[cfg(test)]
mod moving;
mod nested;
mod reflog;
mod refs;

use nested::NestedGit;
use refs::{AtHead, Remote, Tracked, Used};

/// A diff over this many lines keeps only the first of them.
const DIFF_LINES: usize = 5000;
/// How much of a diff's text is read, and how much of one line is kept.
const DIFF_BYTES: u64 = 2 * 1024 * 1024;
const DIFF_LINE_CHARS: usize = 2000;
/// The most bytes one facts read spends counting untracked files. A file
/// that doesn't fit what is left is listed unread.
const UNTRACKED_BUDGET: u64 = 8 * 1024 * 1024;
/// How much of a file git looks at to call it binary.
const BINARY_PROBE: usize = 8000;
/// A diff that takes longer than this to produce is given up on.
const DIFF_TIMEOUT: Duration = Duration::from_secs(20);

/// How many branches' logs one command is asked for, whose arguments the
/// system limits.
const REFLOGS_AT_ONCE: usize = 500;

const PRUNE_TIMEOUT: Duration = Duration::from_secs(5);

/// A checkout of a large repo can take minutes.
const CHECKOUT_TIMEOUT: Duration = Duration::from_secs(600);

/// [`Vcs`](agent_core::ports::Vcs) backed by the `git` CLI.
#[derive(Debug, Default, Clone, Copy)]
pub struct Git;

/// GitHub through the `gh` CLI.
#[derive(Debug, Default)]
pub struct GitHub {
    /// Repos on a server that refused [`STACK_FIELD`], which fails the whole
    /// query, so it isn't asked of them again.
    without_stacks: Mutex<HashSet<RepoRoot>>,
}

impl GitHub {
    fn pulls_of(
        &self,
        repo: &RepoRoot,
        branches: &[BranchName],
        ask: impl Fn(&BranchQuery) -> Result<Output, ListError>,
    ) -> Result<Vec<BranchPullRequest>, ListError> {
        let refused = self
            .without_stacks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(repo);
        if !refused {
            let answer = ask(&BranchQuery::of(branches, Stacks::Asked))?;
            if !refuses_stacks(&answer) {
                return read_branch_pull_requests(&answer, branches);
            }
            let mut repos = self
                .without_stacks
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            repos.insert(repo.clone());
        }
        let answer = ask(&BranchQuery::of(branches, Stacks::Unknown))?;
        read_branch_pull_requests(&answer, branches)
    }

    /// Asks about `branches` some at a time, and gives up on the rest once one
    /// fails in a way the next would too.
    fn every_pull_of(
        &self,
        repo: &RepoRoot,
        branches: &[BranchName],
        ask: impl Fn(&BranchQuery) -> Result<Output, ListError>,
    ) -> Heard {
        let mut heard = Heard::default();
        for chunk in branches.chunks(BRANCHES_PER_QUERY) {
            match self.pulls_of(repo, chunk, &ask) {
                Ok(found) => {
                    heard.about.extend(chunk.iter().cloned());
                    heard.found.extend(found);
                }
                Err(why) => match why.kind {
                    Unlisted::Unreadable => {
                        heard.failed.get_or_insert(why);
                    }
                    Unlisted::NoTool
                    | Unlisted::NotHosted
                    | Unlisted::Unauthenticated
                    | Unlisted::NoAccess
                    | Unlisted::RateLimited
                    | Unlisted::Unreachable => {
                        heard.failed = Some(why);
                        break;
                    }
                },
            }
        }
        heard
    }
}

impl Forge for GitHub {
    fn pull_request_head(&self, pr: &PullRequest) -> Result<PullRequestHead, CommandError> {
        let mut cmd = process::quiet("gh");
        cmd.args(["pr", "view", &pr.number.to_string(), "--repo", &pr.slug()])
            .args(["--json", "headRefName,isCrossRepository"])
            .args(["--jq", "[.headRefName, .isCrossRepository] | @tsv"]);
        let out = process::run(&mut cmd)?;
        parse_pull_request_head(out.trim()).map_err(|detail| CommandError::Parse {
            command: "gh pr view".into(),
            detail,
        })
    }

    fn branch_pull_requests(&self, repo: &RepoRoot, branches: &[BranchName]) -> Heard {
        self.every_pull_of(repo, branches, |query| ask_about_branches(repo, query))
    }

    fn pull_request_checks(
        &self,
        repo: &RepoRoot,
        pr: &PullRequest,
    ) -> Result<PullChecks, CommandError> {
        ask_about_checks(repo, pr)
    }
}

/// How long asking about a repo's branches, or about one pull request, may
/// take.
const GH_TIMEOUT: Duration = Duration::from_secs(30);
/// Branches asked about in one `gh api graphql` call, to keep each query
/// well inside GitHub's limits on a query's cost.
const BRANCHES_PER_QUERY: usize = 50;
/// Pull requests read per branch name. Forks open theirs from branches of
/// the same name, so the repo's own may not be the newest.
const PULLS_PER_BRANCH: usize = 10;
const PULL_FIELDS: &str = "number title url state isDraft isCrossRepository headRefName \
    headRefOid headRef { target { oid } } baseRefName reviewDecision \
    commits(last: 1) { nodes { commit { statusCheckRollup { state } } } }";
/// Unknown to a GitHub Enterprise server without stacks.
const STACK_FIELD: &str = "stack { number }";
const CHECK_FIELDS: &str = "commits(last: 1) { nodes { commit { statusCheckRollup { \
      contexts(first: 50) { totalCount nodes { \
        __typename \
        ... on CheckRun { name status conclusion detailsUrl title } \
        ... on StatusContext { context state targetUrl description } \
      } } \
    } } } }";
/// A page is as long as GitHub allows, and it can't be asked for the
/// unresolved ones alone.
const THREAD_FIELDS: &str = "reviewThreads(first: 100, after: $after) { \
      totalCount pageInfo { hasNextPage endCursor } nodes { \
        isResolved path line \
        comments(first: 1) { nodes { author { login } body url } } \
      } }";
/// The most pages of review threads read of one pull request.
const THREAD_PAGES: usize = 10;

fn ask_about_checks(repo: &RepoRoot, pr: &PullRequest) -> Result<PullChecks, CommandError> {
    let deadline = Instant::now() + GH_TIMEOUT;
    let ask = |fields: &[&str], after: Option<&str>| {
        ask_about_pull_request(repo, pr, fields, after, deadline)
    };
    let first = ask(&[CHECK_FIELDS, THREAD_FIELDS], None)?;
    let threads = ThreadPage::of(&first.fields).map_err(graphql_unreadable)?;
    Ok(PullChecks {
        checks: first.checks,
        threads: every_thread(threads, |after| {
            let page = ask(&[THREAD_FIELDS], Some(after))?;
            ThreadPage::of(&page.fields).map_err(graphql_unreadable)
        }),
    })
}

fn graphql_unreadable(detail: String) -> CommandError {
    CommandError::Parse {
        command: "gh api graphql".into(),
        detail,
    }
}

/// The `pullRequest` object GitHub answers with `fields` of `pr`, its review
/// threads those that come after the cursor `after`.
fn ask_about_pull_request(
    repo: &RepoRoot,
    pr: &PullRequest,
    fields: &[&str],
    after: Option<&str>,
    deadline: Instant,
) -> Result<PullAnswer, CommandError> {
    let number = i32::try_from(pr.number).map_err(|_| {
        graphql_unreadable(format!("pull request number {} out of range", pr.number))
    })?;
    let query = format!(
        "query($owner: String!, $name: String!, $number: Int!, $after: String) {{ \
           repository(owner: $owner, name: $name) {{ \
             pullRequest(number: $number) {{ {} }} }} }}",
        fields.join(" ")
    );
    let mut cmd = process::quiet("gh");
    cmd.current_dir(repo.path())
        .args(["api", "graphql"])
        .args(["-f", &format!("owner={}", pr.owner)])
        .args(["-f", &format!("name={}", pr.repo)])
        .args(["-F", &format!("number={number}")])
        .args(["-f", &format!("query={query}")]);
    if let Some(after) = after {
        cmd.args(["-f", &format!("after={after}")]);
    }
    let left = deadline.saturating_duration_since(Instant::now());
    let out = process::output_within(&mut cmd, left)?;
    read_answer(&out, parse_pull_request)
}

/// `gh` fails when GitHub says anything is wrong, with what it did answer in
/// its output.
fn read_answer<T>(
    out: &Output,
    parse: impl FnOnce(&str) -> Result<T, String>,
) -> Result<T, CommandError> {
    parse(&String::from_utf8_lossy(&out.stdout)).map_err(|detail| {
        if out.status.success() {
            graphql_unreadable(detail)
        } else {
            gh_graphql_failed(out)
        }
    })
}

/// `first` and the pages after it, up to [`THREAD_PAGES`] and to the first
/// that can't be read.
fn every_thread(
    first: ThreadPage,
    mut page_after: impl FnMut(&str) -> Result<ThreadPage, CommandError>,
) -> Partial<ReviewThread> {
    let ThreadPage {
        threads: mut read,
        mut received,
        mut total,
        mut next,
    } = first;
    let mut failed = None;
    for _ in 1..THREAD_PAGES {
        let Some(after) = next.take() else {
            break;
        };
        match page_after(&after) {
            Ok(page) => {
                read.extend(page.threads);
                received += page.received;
                total = page.total;
                next = page.next;
            }
            Err(e) => {
                failed = Some(e.to_string());
                break;
            }
        }
    }
    let unread = total.saturating_sub(received);
    Partial {
        malformed: received - read.len(),
        read,
        rest: match failed {
            Some(why) => Rest::Failed { unread, why },
            None => Rest::capped(unread),
        },
    }
}

fn ask_about_branches(repo: &RepoRoot, query: &BranchQuery) -> Result<Output, ListError> {
    let mut cmd = process::quiet("gh");
    cmd.current_dir(repo.path())
        .args(["api", "graphql"])
        .args(["-F", "owner={owner}", "-F", "name={repo}"])
        .args(["-f", &format!("query={}", query.text)]);
    for (variable, branch) in &query.variables {
        cmd.args(["-f", &format!("{variable}={branch}")]);
    }
    process::output_within(&mut cmd, GH_TIMEOUT).map_err(|error| ListError {
        kind: match &error {
            CommandError::Spawn { source, .. } if source.kind() == std::io::ErrorKind::NotFound => {
                Unlisted::NoTool
            }
            _ => Unlisted::Unreachable,
        },
        error,
    })
}

fn refuses_stacks(answer: &Output) -> bool {
    let answer: Value = serde_json::from_slice(&answer.stdout).unwrap_or_default();
    let mut errors = answer["errors"].as_array().into_iter().flatten();
    errors.any(|error| {
        let about = &error["extensions"];
        about["code"] == "undefinedField" && about["fieldName"] == "stack"
    })
}

fn read_branch_pull_requests(
    out: &Output,
    branches: &[BranchName],
) -> Result<Vec<BranchPullRequest>, ListError> {
    read_answer(out, |text| parse_branch_pull_requests(text, branches)).map_err(|error| ListError {
        kind: unlisted_by(out),
        error,
    })
}

fn gh_graphql_failed(out: &Output) -> CommandError {
    process::failed(Command::new("gh").args(["api", "graphql"]), out)
}

/// Why `gh` didn't list anything. Its exit code doesn't say, since it is 1 for
/// any error GitHub answers with, which is then in the output.
fn unlisted_by(out: &Output) -> Unlisted {
    let stderr = String::from_utf8_lossy(&out.stderr);
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    let mut errors = answer["errors"].as_array().into_iter().flatten();
    if stderr.contains("no git remotes found")
        || stderr.contains("remotes configured for this repository point to a known GitHub host")
    {
        Unlisted::NotHosted
    } else if stderr.contains("gh auth login")
        || stderr.contains("not logged into")
        || stderr.contains("HTTP 401")
        || stderr.contains("Bad credentials")
    {
        Unlisted::Unauthenticated
    } else if stderr.contains("rate limit")
        || stderr.contains("HTTP 429")
        || errors.clone().any(|error| error["type"] == "RATE_LIMITED")
    {
        Unlisted::RateLimited
    } else if out.stdout.trim_ascii().is_empty() {
        Unlisted::Unreachable
    } else if errors.any(|error| error["path"] == serde_json::json!(["repository"])) {
        Unlisted::NoAccess
    } else {
        Unlisted::Unreadable
    }
}

/// Whether the server a query is for has stacks to ask about.
#[derive(Debug, Clone, Copy)]
enum Stacks {
    Asked,
    Unknown,
}

/// One GraphQL query asking for the pull requests of `branches`, the `i`th
/// under the alias `b<i>`: a `pr/N` branch as pull request N, any other by
/// the head branch its pull requests were opened from.
#[derive(Debug, PartialEq, Eq)]
struct BranchQuery {
    text: String,
    /// `-f` values: each head branch, by its variable's name.
    variables: Vec<(String, String)>,
}

impl BranchQuery {
    fn of(branches: &[BranchName], stacks: Stacks) -> Self {
        let of_each = match stacks {
            Stacks::Asked => format!("{PULL_FIELDS} {STACK_FIELD}"),
            Stacks::Unknown => PULL_FIELDS.to_string(),
        };
        let mut declared = vec!["$owner: String!".to_string(), "$name: String!".to_string()];
        let mut fields = Vec::new();
        let mut variables = Vec::new();
        for (i, branch) in branches.iter().enumerate() {
            let alias = format!("b{i}");
            match reviewed_pull_request(branch).map(i32::try_from) {
                Some(Ok(number)) => {
                    fields.push(format!(
                        "{alias}: pullRequest(number: {number}) {{ {of_each} }}"
                    ));
                }
                Some(Err(_)) => {}
                None => {
                    declared.push(format!("${alias}: String!"));
                    fields.push(format!(
                        "{alias}: pullRequests(headRefName: ${alias}, first: {PULLS_PER_BRANCH}, \
                         orderBy: {{field: CREATED_AT, direction: DESC}}, \
                         states: [OPEN, MERGED, CLOSED]) {{ nodes {{ {of_each} }} }}"
                    ));
                    variables.push((alias, branch.as_str().to_string()));
                }
            }
        }
        Self {
            text: format!(
                "query({}) {{ repository(owner: $owner, name: $name) {{ {} }} }}",
                declared.join(", "),
                fields.join(" ")
            ),
            variables,
        }
    }
}

/// What GitHub answered. A pull request it can't find is null in it.
struct Answer {
    data: Value,
    /// Where in `data` the pull requests are whose checks the user may not
    /// read. The rest of each is there.
    no_checks: HashSet<String>,
}

impl Answer {
    fn of(text: &str) -> Result<Self, String> {
        let mut answer: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
        let mut no_checks = HashSet::new();
        let errors = answer.get("errors").and_then(Value::as_array);
        for error in errors.into_iter().flatten() {
            let forbidden = match json_text(error, "type") {
                Some("NOT_FOUND") => continue,
                Some("FORBIDDEN") => pull_request_of_checks(&error["path"]),
                _ => None,
            };
            no_checks.insert(forbidden.ok_or_else(|| format!("GitHub said {error}"))?);
        }
        Ok(Self {
            data: answer.get_mut("data").map_or(Value::Null, Value::take),
            no_checks,
        })
    }
}

/// Where the pull request is that `path` leads through to its checks, if it
/// does.
fn pull_request_of_checks(path: &Value) -> Option<String> {
    let steps = path.as_array()?;
    let commits = steps.iter().position(|step| step == "commits")?;
    let (pull, checks) = steps.split_at(commits);
    checks.iter().find(|step| *step == "statusCheckRollup")?;
    let pointer = pull.iter().map(|step| match step {
        Value::String(name) => format!("/{name}"),
        other => format!("/{other}"),
    });
    Some(pointer.collect())
}

fn json_text<'a>(node: &'a Value, key: &str) -> Option<&'a str> {
    node.get(key)?.as_str()
}

/// The answer to a [`BranchQuery`] for `branches`: each branch's open pull
/// request if it has one, else its newest. An alias that is null or absent
/// is a branch with none.
fn parse_branch_pull_requests(
    text: &str,
    branches: &[BranchName],
) -> Result<Vec<BranchPullRequest>, String> {
    let answer = Answer::of(text)?;
    let repository = answer
        .data
        .get("repository")
        .filter(|r| r.is_object())
        .ok_or_else(|| format!("no repository in {text:?}"))?;
    let mut found = Vec::new();
    for (i, branch) in branches.iter().enumerate() {
        let at = format!("/repository/b{i}");
        let candidates = match repository.get(format!("b{i}")) {
            None | Some(Value::Null) => continue,
            Some(field) => match field.get("nodes") {
                Some(Value::Array(nodes)) => {
                    let at = |n| format!("{at}/nodes/{n}");
                    (0..).map(at).zip(nodes).collect()
                }
                Some(other) => {
                    return Err(format!("expected a list of pull requests, got {other}"));
                }
                None => vec![(at, field)],
            },
        };
        let mut from_branch = Vec::new();
        for (at, node) in candidates {
            let mut pull = parse_pull_request_node(node)?;
            if answer.no_checks.contains(&at) {
                pull.checks = Some(ChecksRollup::Forbidden);
            }
            if &pull.local_branch() == branch {
                from_branch.push(pull);
            }
        }
        let open = from_branch.iter().position(|p| p.state.is_open());
        if let Some(chosen) = open.or((!from_branch.is_empty()).then_some(0)) {
            found.push(from_branch.swap_remove(chosen));
        }
    }
    Ok(found)
}

fn parse_pull_request_node(node: &Value) -> Result<BranchPullRequest, String> {
    let text = |key| json_text(node, key).ok_or_else(|| format!("expected {key} in {node}"));
    let number = node
        .get("number")
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("expected a number in {node}"))?;
    let cross_repository = node
        .get("isCrossRepository")
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("expected isCrossRepository in {node}"))?;
    let is_draft = node
        .get("isDraft")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let head_sha: CommitSha = text("headRefOid")?.parse().map_err(|e| format!("{e}"))?;
    let state = match text("state")? {
        "OPEN" => PullRequestState::Open(if is_draft {
            Maturity::Draft
        } else {
            Maturity::Ready
        }),
        "MERGED" => PullRequestState::Merged(parse_head_since(node, &head_sha)?),
        "CLOSED" => PullRequestState::Closed(parse_head_since(node, &head_sha)?),
        other => return Err(format!("unknown pull request state {other:?}")),
    };
    let base = json_text(node, "baseRefName").and_then(|s| s.parse().ok());
    let review = match json_text(node, "reviewDecision") {
        Some("APPROVED") => Some(ReviewDecision::Approved),
        Some("CHANGES_REQUESTED") => Some(ReviewDecision::ChangesRequested),
        Some("REVIEW_REQUIRED") => Some(ReviewDecision::ReviewRequired),
        _ => None,
    };
    let checks = node
        .pointer("/commits/nodes/0/commit/statusCheckRollup/state")
        .and_then(Value::as_str)
        .and_then(|s| match s {
            "SUCCESS" => Some(ChecksRollup::Passing),
            "FAILURE" | "ERROR" => Some(ChecksRollup::Failing),
            "PENDING" | "EXPECTED" => Some(ChecksRollup::Pending),
            _ => None,
        });
    let url: WebLink = text("url")?.parse().map_err(|e| format!("{e}"))?;
    let pr = match url.as_str().parse() {
        Ok(names::Checkout::PullRequest(pr)) => pr,
        Ok(names::Checkout::Branch(_)) | Err(_) => {
            return Err(format!("expected a pull request link, got {url}"));
        }
    };
    if pr.number != number {
        return Err(format!("{url} isn't pull request {number}"));
    }
    let stack = node.pointer("/stack/number").and_then(Value::as_u64);
    let stack = stack
        .zip(url.as_str().rsplit_once("/pull/"))
        .and_then(|(n, (repo, _))| format!("{repo}/stack/{n}").parse().ok());
    Ok(BranchPullRequest {
        pr,
        head: PullRequestHead {
            branch: text("headRefName")?
                .parse()
                .map_err(|e: NameError| e.to_string())?,
            cross_repository,
        },
        head_sha,
        base,
        state,
        checks,
        review,
        title: text("title")?.to_string(),
        url,
        stack,
    })
}

/// Where the head branch of the pull request `node` is now, which was at
/// `ended` when it was merged or closed.
fn parse_head_since(node: &Value, ended: &CommitSha) -> Result<HeadSince, String> {
    let head = node
        .get("headRef")
        .ok_or_else(|| format!("expected headRef in {node}"))?;
    if head.is_null() {
        return Ok(HeadSince::Gone);
    }
    let now: CommitSha = head
        .pointer("/target/oid")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("expected the head's commit in {node}"))?
        .parse()
        .map_err(|e| format!("{e}"))?;
    Ok(if now == *ended {
        HeadSince::Unmoved
    } else {
        HeadSince::Moved
    })
}

/// A `pullRequest` object with what was asked of it.
#[derive(Debug)]
struct PullAnswer {
    fields: Value,
    checks: Checks,
}

fn parse_pull_request(text: &str) -> Result<PullAnswer, String> {
    const AT: &str = "/repository/pullRequest";
    let mut answer = Answer::of(text)?;
    let fields = answer.data.pointer_mut(AT).filter(|v| v.is_object());
    let fields = fields
        .map(Value::take)
        .ok_or_else(|| format!("no pullRequest in {text:?}"))?;
    let checks = if answer.no_checks.contains(AT) {
        Checks::Forbidden
    } else {
        parse_check_contexts(&fields)?
    };
    Ok(PullAnswer { fields, checks })
}

/// The link at `key` of `node`, or none when it isn't one a browser opens.
fn web_link(node: &Value, key: &str) -> Option<WebLink> {
    json_text(node, key)?.parse().ok()
}

/// The nodes GitHub gave of `list`, and how many it says there are.
fn listed(list: &Value) -> Result<(&[Value], usize), String> {
    let nodes = list
        .get("nodes")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("expected nodes in {list}"))?;
    let total = list
        .get("totalCount")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .ok_or_else(|| format!("expected totalCount in {list}"))?;
    Ok((nodes, total))
}

/// `pr` is a `pullRequest` object. One with nothing that runs has no rollup.
fn parse_check_contexts(pr: &Value) -> Result<Checks, String> {
    let Some(contexts) = pr
        .pointer("/commits/nodes/0/commit/statusCheckRollup/contexts")
        .filter(|v| v.is_object())
    else {
        return Ok(Checks::default());
    };
    let (nodes, total) = listed(contexts)?;
    let read: Vec<PullCheck> = nodes.iter().filter_map(parse_check).collect();
    Ok(Checks::Listed {
        left_out: total.max(nodes.len()) - read.len(),
        read,
    })
}

fn parse_check(node: &Value) -> Option<PullCheck> {
    let text = |key| json_text(node, key);
    let (name, state, url, summary) = match text("__typename")? {
        "CheckRun" => {
            let state = match text("conclusion") {
                _ if text("status") != Some("COMPLETED") => CheckState::Pending,
                Some("SUCCESS") => CheckState::Passing,
                Some(
                    "FAILURE" | "TIMED_OUT" | "STARTUP_FAILURE" | "ACTION_REQUIRED" | "CANCELLED",
                ) => CheckState::Failing,
                Some("NEUTRAL" | "SKIPPED") => CheckState::Neutral,
                _ => CheckState::Pending,
            };
            ("name", state, "detailsUrl", "title")
        }
        "StatusContext" => {
            let state = match text("state") {
                Some("SUCCESS") => CheckState::Passing,
                Some("FAILURE" | "ERROR") => CheckState::Failing,
                _ => CheckState::Pending,
            };
            ("context", state, "targetUrl", "description")
        }
        _ => return None,
    };
    Some(PullCheck {
        name: text(name)?.to_string(),
        state,
        url: web_link(node, url),
        summary: text(summary).filter(|s| !s.is_empty()).map(str::to_string),
    })
}

/// One page of a pull request's review threads.
struct ThreadPage {
    threads: Vec<ReviewThread>,
    /// How many GitHub gave, those that made no thread included.
    received: usize,
    /// On every page together.
    total: usize,
    /// The cursor the next page comes after, when there is one.
    next: Option<String>,
}

impl ThreadPage {
    /// `pr` is a `pullRequest` object.
    fn of(pr: &Value) -> Result<Self, String> {
        let threads = &pr["reviewThreads"];
        let (nodes, total) = listed(threads)?;
        let more = threads
            .pointer("/pageInfo/hasNextPage")
            .and_then(Value::as_bool)
            == Some(true);
        Ok(Self {
            threads: parse_review_threads(nodes),
            received: nodes.len(),
            total,
            next: threads
                .pointer("/pageInfo/endCursor")
                .and_then(Value::as_str)
                .filter(|_| more)
                .map(str::to_string),
        })
    }
}

fn parse_review_threads(nodes: &[Value]) -> Vec<ReviewThread> {
    let mut threads = Vec::new();
    for node in nodes {
        let Some(comment) = node.pointer("/comments/nodes/0") else {
            continue;
        };
        let resolved = node
            .get("isResolved")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let path = json_text(node, "path")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let line = node
            .get("line")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok());
        let author = comment
            .pointer("/author/login")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("ghost")
            .to_string();
        let body = json_text(comment, "body").unwrap_or("").trim().to_string();
        threads.push(ReviewThread {
            path,
            line,
            author,
            body,
            url: web_link(comment, "url"),
            resolved,
        });
    }
    threads
}

/// `<branch>\t<true|false>`, as `gh --jq @tsv` prints it.
fn parse_pull_request_head(line: &str) -> Result<PullRequestHead, String> {
    let (branch, cross) = line
        .split_once('\t')
        .ok_or_else(|| format!("expected '<branch>\t<bool>', got {line:?}"))?;
    let cross_repository = match cross {
        "true" => true,
        "false" => false,
        other => return Err(format!("expected true or false, got {other:?}")),
    };
    let branch = branch.parse().map_err(|e: NameError| e.to_string())?;
    Ok(PullRequestHead {
        branch,
        cross_repository,
    })
}

/// Whether the user has their own ssh command for git. If not, ours runs ssh
/// in batch mode so a passphrase prompt can't draw over the TUI.
fn custom_ssh() -> bool {
    static CUSTOM: OnceLock<bool> = OnceLock::new();
    *CUSTOM.get_or_init(|| {
        std::env::var_os("GIT_SSH_COMMAND").is_some()
            || std::env::var_os("GIT_SSH").is_some()
            || process::output(bare_git().args(["config", "--get", "core.sshCommand"]))
                .is_ok_and(|out| out.status.success())
    })
}

/// What `git rev-parse --local-env-vars` lists, and `GIT_NAMESPACE`. A hook or
/// an alias sets them, and git would answer for their repo instead of the one
/// asked about. The `-c` settings it lists are kept, as git keeps them for a
/// submodule.
const REPO_ENVIRONMENT: [&str; 14] = [
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_CONFIG",
    "GIT_DIR",
    "GIT_GRAFT_FILE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_NAMESPACE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_OBJECT_DIRECTORY",
    "GIT_PREFIX",
    "GIT_REPLACE_REF_BASE",
    "GIT_SHALLOW_FILE",
    "GIT_WORK_TREE",
];

fn bare_git() -> Command {
    let mut cmd = process::quiet("git");
    for variable in REPO_ENVIRONMENT {
        cmd.env_remove(variable);
    }
    cmd
}

fn git(dir: &Path) -> Command {
    let mut cmd = bare_git();
    // Output is parsed, and the lock reason a worktree add writes is
    // translated, so git runs in the C locale.
    cmd.env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0")
        .arg("-C")
        .arg(dir)
        .arg("--no-optional-locks");
    if !custom_ssh() {
        cmd.env("GIT_SSH_COMMAND", "ssh -oBatchMode=yes");
    }
    cmd
}

/// [`git`] for a command given paths that are files' names, not patterns.
fn literal_git(dir: &Path) -> Command {
    let mut cmd = git(dir);
    cmd.arg("--literal-pathspecs");
    cmd
}

/// Whether `url` is one git reaches another machine with. One it isn't known
/// to, such as a path or a remote helper, isn't.
///
/// <https://git-scm.com/docs/git-fetch#_git_urls>
fn is_on_another_machine(url: &str) -> bool {
    const SCHEMES: [&str; 6] = ["ssh", "git", "http", "https", "ftp", "ftps"];
    match url.split_once("://") {
        Some((scheme, _)) => SCHEMES.contains(&scheme),
        None => url
            .split_once(':')
            .is_some_and(|(host, path)| !host.contains('/') && !path.starts_with(':')),
    }
}

/// The remotes in the output of `git remote --verbose` that keep a commit safe
/// when this machine's copy goes: every URL of theirs is on another one.
fn saving_remotes(listed: &str) -> Vec<&str> {
    let mut urls: BTreeMap<&str, bool> = BTreeMap::new();
    for line in listed.lines() {
        let (name, url) = line.split_once('\t').unwrap_or((line, ""));
        *urls.entry(name).or_insert(true) &= is_on_another_machine(url);
    }
    let saving = urls.into_iter().filter(|(_, saves)| *saves);
    saving.map(|(name, _)| name).collect()
}

/// Bytes left to read untracked files with.
struct Budget(u64);

/// An untracked file as `git diff --numstat` would count it if it listed
/// the file: all lines added, binary with a NUL in the first `BINARY_PROBE`
/// bytes. A file that isn't a plain one, or doesn't fit `budget`, is
/// unread and spends nothing.
fn read_added(path: &Path, budget: &mut Budget) -> Added {
    use std::io::Read;
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return Added::Unread;
    };
    if !meta.is_file() || meta.len() > budget.0 {
        return Added::Unread;
    }
    let mut bytes = Vec::new();
    let read =
        std::fs::File::open(path).and_then(|file| file.take(budget.0).read_to_end(&mut bytes));
    if read.is_err() {
        return Added::Unread;
    }
    budget.0 -= bytes.len() as u64;
    added_of(&bytes, meta.len())
}

/// `bytes` is what was read of a file that was `expected` bytes long. A file
/// that changed size in between would be counted partly, so it is unread.
fn added_of(bytes: &[u8], expected: u64) -> Added {
    if bytes.len() as u64 != expected {
        return Added::Unread;
    }
    if bytes[..bytes.len().min(BINARY_PROBE)].contains(&0) {
        return Added::Binary;
    }
    Added::Counted(bytes.split_inclusive(|&b| b == b'\n').count())
}

/// What `git status` lists, the untracked files already read.
struct Status {
    tracked: Vec<(PathBuf, TrackedState)>,
    untracked: Vec<Change>,
}

impl Status {
    fn read(dir: &Path, files: Vec<Uncommitted>) -> Self {
        let mut budget = Budget(UNTRACKED_BUDGET);
        let mut status = Self {
            tracked: Vec::new(),
            untracked: Vec::new(),
        };
        for file in files {
            if let Some(state) = file.state.tracked() {
                status.tracked.push((file.path, state));
            } else {
                let added = read_added(&dir.join(&file.path), &mut budget);
                status.untracked.push(Change::untracked(file.path, added));
            }
        }
        status
    }
}

/// `git diff --numstat -z` output: `added\tremoved\tpath\0` per file, with
/// `-` counts for binary files.
fn parse_numstat(out: &str) -> Vec<Change> {
    out.split('\0')
        .filter_map(|entry| {
            let mut fields = entry.splitn(3, '\t');
            let added = fields.next()?;
            let removed = fields.next()?;
            let path = fields.next().filter(|p| !p.is_empty())?;
            let lines = match (added.parse(), removed.parse()) {
                (Ok(added), Ok(removed)) => Lines::Counted { added, removed },
                _ => Lines::Binary,
            };
            Some(Change::tracked(path, lines, TrackedState::Committed))
        })
        .collect()
}

/// `git status --porcelain=v1 -z --no-renames` output: `XY path\0` per
/// file.
fn parse_status(out: &str) -> Vec<Uncommitted> {
    out.split('\0')
        .filter_map(|entry| {
            let mut chars = entry.chars();
            let (index, tree, space) = (chars.next()?, chars.next()?, chars.next()?);
            let path = chars.as_str();
            let state = parse_state(index, tree);
            (space == ' ' && !path.is_empty() && !state.is_committed()).then(|| Uncommitted {
                path: PathBuf::from(path),
                state,
            })
        })
        .collect()
}

fn edit_of(code: char) -> Option<Edit> {
    match code {
        'A' => Some(Edit::Added),
        'D' => Some(Edit::Deleted),
        'M' | 'T' | 'R' | 'C' => Some(Edit::Modified),
        _ => None,
    }
}

/// A porcelain `XY` pair: `X` is the index, `Y` the working tree.
fn parse_state(index: char, tree: char) -> FileState {
    if (index, tree) == ('?', '?') {
        return FileState::Untracked;
    }
    let unmerged = matches!((index, tree), ('A', 'A') | ('D', 'D')) || index == 'U' || tree == 'U';
    if unmerged {
        return FileState::Conflicted;
    }
    match (edit_of(index), edit_of(tree)) {
        (Some(staged), Some(unstaged)) => FileState::Both { staged, unstaged },
        (Some(edit), None) => FileState::Staged(edit),
        (None, Some(edit)) => FileState::Unstaged(edit),
        (None, None) => FileState::Committed,
    }
}

fn parsed<T: FromStr<Err: Display>>(cmd: &Command, raw: &str) -> Result<T, CommandError> {
    raw.parse()
        .map_err(|e: T::Err| parse_error(cmd, e.to_string()))
}

fn parse_error(cmd: &Command, detail: impl Into<String>) -> CommandError {
    CommandError::Parse {
        command: process::describe(cmd),
        detail: detail.into(),
    }
}

/// What `cmd` says, trimmed. `None` when it exits with 1, by which git means
/// no (`rev-parse --verify --quiet`).
fn answer(cmd: &mut Command) -> Result<Option<String>, CommandError> {
    let out = process::output(cmd)?;
    match out.status.code() {
        Some(0) => Ok(Some(
            String::from_utf8_lossy(&out.stdout).trim().to_string(),
        )),
        Some(1) => Ok(None),
        _ => Err(process::failed(cmd, &out)),
    }
}

fn query(cmd: &mut Command) -> Result<bool, CommandError> {
    answer(cmd).map(|said| said.is_some())
}

/// The whole name of a local branch. Its short one could be a tag's too, and
/// git takes the tag.
fn local_ref(branch: &BranchName) -> String {
    format!("refs/heads/{branch}")
}

fn origin_ref(branch: &BranchName) -> String {
    format!("refs/remotes/origin/{branch}")
}

fn base_ref(base: &BranchBase) -> String {
    match base.at() {
        BaseRef::OnOrigin(branch) => origin_ref(branch),
        BaseRef::Local(branch) => local_ref(branch),
    }
}

/// Its base, and what was checked out when it was read, which HEAD may have
/// left.
fn compared_refs(compared: &Compared) -> Option<(String, String)> {
    match compared {
        Compared::Trunk { branch, base } | Compared::Branch { branch, base } => {
            Some((base_ref(base), local_ref(branch)))
        }
        Compared::Detached { sha, base } => Some((base_ref(base), sha.clone())),
        Compared::NoBase { .. } => None,
    }
}

/// The command that shows what was `read` as a diff written in `format`.
fn range_diff(dir: &Path, read: &ReadRange, format: &[&str]) -> Command {
    let mut cmd = literal_git(dir);
    match read.range() {
        DiffRange::Branch(BranchRange { base, head }) => cmd
            .args(["diff", "--no-renames", "--no-ext-diff"])
            .args(format)
            .arg(format!("{}...{}", base_ref(base), local_ref(head))),
        DiffRange::Commit(sha) => cmd
            .args(["diff-tree", "--root", "--no-commit-id", "-r"])
            .args([
                "--diff-merges=first-parent",
                "--no-renames",
                "--no-ext-diff",
            ])
            .args(format)
            .arg(sha.as_str()),
    };
    cmd.arg("--");
    cmd
}

/// `git log` output in the format [`Git::log`] asks for.
fn parse_log(cmd: &Command, out: &str) -> Result<Vec<Commit>, CommandError> {
    out.lines()
        .map(|line| {
            let (sha, subject) = line.split_once(' ').unwrap_or((line, ""));
            Ok(Commit {
                sha: parsed(cmd, sha)?,
                subject: subject.to_string(),
            })
        })
        .collect()
}

fn parse_repo_worktrees(porcelain: &str) -> Result<RepoWorktrees, String> {
    let mut worktrees = parse_worktrees(porcelain)?.into_iter();
    let main = worktrees.next().ok_or("no worktrees listed")?;
    Ok(RepoWorktrees {
        main,
        linked: worktrees.collect(),
    })
}

fn parse_worktrees(porcelain: &str) -> Result<Vec<Worktree>, String> {
    porcelain
        .split("\n\n")
        .filter(|block| !block.trim().is_empty())
        // `locked initializing` is what `git worktree add` holds while it
        // checks the files out (builtin/worktree.c, add_worktree), so a
        // worktree listed that way isn't finished.
        .filter(|block| {
            !block
                .lines()
                .any(|l| l == "bare" || l.starts_with("prunable") || l == "locked initializing")
        })
        .map(|block| {
            let mut path = None;
            let mut head = Head::Detached;
            for line in block.lines() {
                if let Some(p) = line.strip_prefix("worktree ") {
                    path = Some(PathBuf::from(p));
                } else if let Some(b) = line.strip_prefix("branch refs/heads/") {
                    head = Head::Branch(b.parse().map_err(|e| format!("{e}"))?);
                }
            }
            let path = path.ok_or_else(|| format!("worktree block without a path: {block:?}"))?;
            Ok(Worktree { path, head })
        })
        .collect()
}

impl Git {
    fn head_at(dir: &Path) -> Result<Head, CommandError> {
        let Some(on) = Self::symbolic_ref(dir, "HEAD")? else {
            return Ok(Head::Detached);
        };
        on.strip_prefix("refs/heads/")
            .ok_or_else(|| "it is no branch".to_string())
            .and_then(|name| name.parse().map_err(|e: NameError| e.to_string()))
            .map(Head::Branch)
            .map_err(|why| CommandError::Parse {
                command: "git symbolic-ref HEAD".into(),
                detail: format!("HEAD is on {on}: {why}"),
            })
    }

    /// The whole name of the ref the symbolic ref `name` points at. `None`
    /// when it is no symbolic ref. Git's own `--short` keeps part of the
    /// prefix when a tag has the name.
    fn symbolic_ref(dir: &Path, name: &str) -> Result<Option<String>, CommandError> {
        let mut cmd = git(dir);
        cmd.args(["symbolic-ref", "--quiet", name]);
        answer(&mut cmd)
    }

    fn config(repo: &RepoRoot, key: &str) -> Result<Option<String>, CommandError> {
        let mut cmd = git(repo.path());
        cmd.args(["config", "--get", key]);
        answer(&mut cmd)
    }

    /// Lines changed per file since `since`, committed or not.
    fn numstat(dir: &Path, since: &str) -> Result<Vec<Change>, CommandError> {
        let mut cmd = git(dir);
        cmd.args(["diff", "--numstat", "--no-renames", "-z", since]);
        let out = process::run(&mut cmd)?;
        Ok(parse_numstat(&out))
    }

    /// Every modified, staged and untracked file.
    fn status(dir: &Path) -> Result<Vec<Uncommitted>, CommandError> {
        Self::uncommitted(git(dir), &[])
    }

    fn uncommitted(mut cmd: Command, options: &[&str]) -> Result<Vec<Uncommitted>, CommandError> {
        cmd.args([
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--untracked-files=all",
        ])
        .args(options);
        Ok(parse_status(&process::run(&mut cmd)?))
    }

    fn count(dir: &Path, range: &[&str]) -> Result<usize, CommandError> {
        Self::counted(git(dir), range)
    }

    fn counted(mut cmd: Command, range: &[&str]) -> Result<usize, CommandError> {
        cmd.args(["rev-list", "--count"]).args(range);
        let count = process::run(&mut cmd)?;
        count
            .trim()
            .parse()
            .map_err(|_| parse_error(&cmd, count.trim()))
    }

    /// For a branch with commits ahead of the base: did it track its own
    /// branch on a remote that has since been deleted (merged with
    /// auto-delete)? Safe only if nothing was committed after the last push,
    /// which needs the remote-tracking ref to still be present locally.
    fn upstream_state(
        repo: &RepoRoot,
        branch: &BranchName,
        ahead: NonZeroUsize,
    ) -> Result<BranchState, CommandError> {
        let unmerged = BranchState::Unmerged { ahead };
        let (Some(remote), Some(merge)) = (
            Self::config(repo, &format!("branch.{branch}.remote"))?,
            Self::config(repo, &format!("branch.{branch}.merge"))?,
        ) else {
            return Ok(unmerged);
        };
        if merge != local_ref(branch) || remote == "." {
            return Ok(unmerged);
        }
        let mut ls = git(repo.path());
        ls.args([
            "ls-remote",
            "--exit-code",
            "--heads",
            &remote,
            &local_ref(branch),
        ]);
        let out = process::output(&mut ls)?;
        match out.status.code() {
            Some(0) => return Ok(unmerged),
            Some(2) => {}
            _ => return Err(process::failed(&ls, &out)),
        }
        let tracking = format!("refs/remotes/{remote}/{branch}");
        if Self::resolves(repo.path(), &tracking)?
            && Self::count(
                repo.path(),
                &[&format!("{tracking}..{}", local_ref(branch))],
            )? == 0
        {
            return Ok(BranchState::Safe);
        }
        Ok(BranchState::UpstreamGone { ahead })
    }

    /// The log of the worktree's own HEAD, oldest first.
    fn head_log(dir: &Path) -> Result<Vec<reflog::Entry>, CommandError> {
        match Self::reflog(dir, "HEAD") {
            // Git doesn't show the log of a HEAD whose branch has no commit yet.
            Err(_) if !Self::resolves(dir, "HEAD")? => Self::head_log_file(dir),
            read => read,
        }
    }

    /// `branch`'s log, oldest first, empty when it has no commit.
    fn branch_log(dir: &Path, branch: &BranchName) -> Result<Vec<reflog::Entry>, CommandError> {
        let reference = local_ref(branch);
        if Self::resolves(dir, &reference)? {
            Self::reflog(dir, &reference)
        } else {
            Ok(Vec::new())
        }
    }

    fn reflog(dir: &Path, reference: &str) -> Result<Vec<reflog::Entry>, CommandError> {
        let (cmd, out) = Self::show_reflogs(dir, &[], &[reference])?;
        reflog::parse(&out).map_err(|e| parse_error(&cmd, e))
    }

    fn show_reflogs(
        dir: &Path,
        options: &[&str],
        refs: &[impl AsRef<OsStr>],
    ) -> Result<(Command, String), CommandError> {
        let mut cmd = git(dir);
        cmd.args(["reflog", "show", "--date=unix", reflog::FORMAT])
            .args(options)
            .args(refs)
            .arg("--");
        let out = process::run(&mut cmd)?;
        Ok((cmd, out))
    }

    /// The log of each of `refs` that is there and has one, by its whole name
    /// and oldest first.
    fn reflogs(
        dir: &Path,
        refs: &[String],
    ) -> Result<HashMap<String, Vec<reflog::Entry>>, CommandError> {
        let mut logs = HashMap::new();
        for some in refs.chunks(REFLOGS_AT_ONCE) {
            let (cmd, out) = Self::show_reflogs(dir, &["--ignore-missing"], some)?;
            logs.extend(reflog::parse_each(&out).map_err(|e| parse_error(&cmd, e))?);
        }
        Ok(logs)
    }

    fn head_log_file(dir: &Path) -> Result<Vec<reflog::Entry>, CommandError> {
        let mut cmd = git(dir);
        cmd.args(["rev-parse", "--git-path", "logs/HEAD"]);
        let file = dir.join(process::run(&mut cmd)?.trim_end_matches('\n'));
        let log = match std::fs::read(file) {
            Ok(log) => log,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(parse_error(&cmd, e.to_string())),
        };
        reflog::parse_file(&String::from_utf8_lossy(&log)).map_err(|e| parse_error(&cmd, e))
    }

    fn checkout(dir: &Path) -> Result<Checkout, CommandError> {
        if let Head::Branch(branch) = Self::head_at(dir)? {
            return Ok(Checkout::Branch(branch));
        }
        let mut cmd = git(dir);
        cmd.args(["rev-parse", "--short", "HEAD"]);
        Ok(Checkout::Detached(
            process::run(&mut cmd)?.trim().to_string(),
        ))
    }

    /// The commit the ref named in full by `reference` is at, if there is one.
    fn tip(dir: &Path, reference: &str) -> Result<Option<CommitSha>, CommandError> {
        let mut cmd = git(dir);
        cmd.args(["rev-parse", "--verify", "--quiet", reference]);
        let at = answer(&mut cmd)?;
        at.map(|at| parsed(&cmd, &at)).transpose()
    }

    /// The newest commits of `head` that `base` doesn't have.
    fn log(dir: &Path, base: &str, head: &str) -> Result<Vec<Commit>, CommandError> {
        let mut cmd = git(dir);
        cmd.args(["log", "--format=%H %s", "--no-show-signature"])
            .args(["--no-color", "--max-count=500"])
            .arg(format!("{base}..{head}"))
            .arg("--");
        let out = process::run(&mut cmd)?;
        parse_log(&cmd, &out)
    }

    fn resolves(dir: &Path, reference: &str) -> Result<bool, CommandError> {
        query(git(dir).args(["rev-parse", "--verify", "--quiet", reference]))
    }

    /// The empty tree when HEAD has no commit yet.
    fn last_commit(dir: &Path) -> Result<String, CommandError> {
        if Self::resolves(dir, "HEAD")? {
            return Ok("HEAD".to_string());
        }
        let mut cmd = git(dir);
        cmd.args(["hash-object", "-t", "tree", "/dev/null"]);
        Ok(process::run(&mut cmd)?.trim().to_string())
    }

    /// With no base when HEAD has no commit, which forked from nothing.
    fn compared(
        dir: &Path,
        stacked: &BTreeMap<BranchName, BranchBase>,
    ) -> Result<Compared, CommandError> {
        let checkout = Self::checkout(dir)?;
        if !Self::resolves(dir, "HEAD")? {
            return Ok(Compared::NoBase { checkout });
        }
        let onto = match &checkout {
            Checkout::Branch(branch) => stacked.get_key_value(branch),
            Checkout::Detached(_) => None,
        };
        let base = match onto {
            Some((branch, onto)) if Self::resolves(dir, &base_ref(onto))? => {
                Some(Self::nearest(dir, onto, branch)?)
            }
            Some(_) | None => Self::default_base(dir)?.as_ref().map(BranchBase::from),
        };
        Ok(Compared::of(checkout, base))
    }

    /// `base`, or origin's default branch when `head` shares nothing with
    /// `base` or was moved onto the default off it: the default then has all
    /// that it shares with `base`, and shares something newer.
    fn nearest(
        dir: &Path,
        base: &BranchBase,
        head: &BranchName,
    ) -> Result<BranchBase, CommandError> {
        let head = local_ref(head);
        let default = Self::default_base(dir)?.as_ref().map(BranchBase::from);
        let Some(default) = default.filter(|default| default != base) else {
            return Ok(base.clone());
        };
        let (onto, trunk) = (base_ref(base), base_ref(&default));
        let moved = Self::shares_all(dir, [&onto, &head], &trunk)?
            && !Self::shares_all(dir, [&trunk, &head], &onto)?;
        Ok(if moved { default } else { base.clone() })
    }

    /// Whether `other` has every commit that both of `pair` have.
    fn shares_all(dir: &Path, pair: [&str; 2], other: &str) -> Result<bool, CommandError> {
        let mut cmd = git(dir);
        cmd.args(["merge-base", "--all"]).args(pair);
        let out = process::output(&mut cmd)?;
        if !matches!(out.status.code(), Some(0 | 1)) {
            return Err(process::failed(&cmd, &out));
        }
        let newest = String::from_utf8_lossy(&out.stdout);
        let mut cmd = git(dir);
        cmd.args(["rev-list", "--max-count=1"])
            .args(newest.lines())
            .args(["--not", other, "--"]);
        Ok(process::run(&mut cmd)?.is_empty())
    }

    /// The local branches the trunk has all of.
    fn merged_into(dir: &Path, all: &refs::Repo) -> Result<Vec<LocalBranch>, CommandError> {
        let into = match &all.trunk {
            Trunk::OnOrigin(default) => Some(origin_ref(default.name())),
            Trunk::Assumed => {
                let mut local = all.local.iter().map(|b| b.branch.name());
                local.find(|b| all.trunk.is(b)).map(local_ref)
            }
        };
        into.map_or_else(|| Ok(Vec::new()), |into| refs::merged(dir, &into))
    }

    /// Origin's default branch, as seen from `dir` (any of the repo's
    /// worktrees: refs are shared).
    fn default_base(dir: &Path) -> Result<Option<RemoteBranch>, CommandError> {
        refs::default(dir)
    }

    /// `changes` with the state `status` gives each file, and the untracked
    /// files last.
    fn overlay(changes: Vec<Change>, status: &Status) -> Vec<Change> {
        let states: HashMap<&Path, TrackedState> = status
            .tracked
            .iter()
            .map(|(path, state)| (path.as_path(), *state))
            .collect();
        changes
            .into_iter()
            .map(|mut change| {
                if let (ChangeKind::Tracked { state, .. }, Some(found)) =
                    (&mut change.kind, states.get(change.path.as_path()))
                {
                    *state = *found;
                }
                change
            })
            .chain(status.untracked.iter().cloned())
            .collect()
    }

    /// Every file `status` lists, counted against the last commit where a
    /// diff has counts for it. One with no diff left, such as a staged edit
    /// reverted in the working tree, is still uncommitted work.
    fn pending(
        dir: &Path,
        last_commit: &str,
        status: &Status,
    ) -> Result<Vec<Change>, CommandError> {
        let mut changes = Self::overlay(Self::numstat(dir, last_commit)?, status);
        let counted: HashSet<PathBuf> = changes.iter().map(|c| c.path.clone()).collect();
        changes.extend(
            status
                .tracked
                .iter()
                .filter(|(path, _)| !counted.contains(path))
                .map(|(path, state)| Change::tracked(path.clone(), Lines::Unknown, *state)),
        );
        Ok(changes)
    }

    /// Where HEAD forked from `base`.
    fn fork_point(dir: &Path, base: &str) -> Result<String, CommandError> {
        let mut cmd = git(dir);
        cmd.args(["merge-base", "HEAD", base]);
        Ok(process::run(&mut cmd)?.trim().to_string())
    }

    /// The files changed since the fork point from `base`, committed or not.
    fn fork_changes(dir: &Path, base: &str, status: &Status) -> Result<Vec<Change>, CommandError> {
        let fork = Self::fork_point(dir, base)?;
        Ok(Self::overlay(Self::numstat(dir, &fork)?, status))
    }

    /// How many commits `head` is `(behind, ahead)` of `base`.
    fn compare(dir: &Path, base: &str, head: &str) -> Result<(usize, usize), CommandError> {
        let mut cmd = git(dir);
        cmd.args([
            "rev-list",
            "--left-right",
            "--count",
            &format!("{base}...{head}"),
        ]);
        let counts = process::run(&mut cmd)?;
        counts
            .split_once('\t')
            .and_then(|(behind, ahead)| {
                Some((behind.trim().parse().ok()?, ahead.trim().parse().ok()?))
            })
            .ok_or_else(|| parse_error(&cmd, format!("expected two counts, got {counts:?}")))
    }
}

impl Worktrees for Git {
    fn repo_of(&self, dir: Searchable<'_>) -> Result<Option<RepoRoot>, CommandError> {
        let dir = dir.path();
        if !dir.is_dir() {
            return Ok(None);
        }
        let mut cmd = git(dir);
        cmd.args(["worktree", "list", "--porcelain"]);
        let listed = process::output(&mut cmd)?;
        if !listed.status.success() {
            let mut inside = git(dir);
            inside.args(["rev-parse", "--is-inside-work-tree"]);
            let out = process::output(&mut inside)?;
            return match out.status.code() {
                Some(0) => Err(process::failed(&cmd, &listed)),
                Some(128) => Ok(None),
                _ => Err(process::failed(&inside, &out)),
            };
        }
        let stdout = String::from_utf8_lossy(&listed.stdout);
        let worktrees = parse_repo_worktrees(&stdout).map_err(|e| parse_error(&cmd, e))?;
        RepoRoot::new(worktrees.main.path)
            .map(Some)
            .map_err(|e| parse_error(&cmd, e.to_string()))
    }

    fn worktrees(&self, repo: &RepoRoot) -> Result<RepoWorktrees, CommandError> {
        let mut cmd = git(repo.path());
        cmd.args(["worktree", "list", "--porcelain"]);
        let stdout = process::run(&mut cmd)?;
        parse_repo_worktrees(&stdout).map_err(|e| parse_error(&cmd, e))
    }

    fn head(&self, checkout: &model::Checkout) -> Result<Head, CommandError> {
        Self::head_at(checkout.path())
    }

    fn base(&self, repo: &RepoRoot) -> Result<Option<Base>, CommandError> {
        let repo = repo.path();
        if let Some(branch) = Self::default_base(repo)? {
            return Ok(Some(Base::DefaultBranch(branch)));
        }
        Ok(Self::resolves(repo, "HEAD")?.then_some(Base::Head))
    }

    fn add_worktree(
        &self,
        repo: &RepoRoot,
        at: &AgentWorktree,
        start: &WorktreeStart,
    ) -> Result<(), CommandError> {
        let mut cmd = git(repo.path());
        cmd.args([
            "-c",
            "checkout.workers=8",
            "-c",
            "checkout.thresholdForParallelism=100",
            "worktree",
            "add",
        ]);
        match start {
            WorktreeStart::DefaultBase(base) => {
                cmd.arg("--detach").arg(at.path());
                match base {
                    Base::DefaultBranch(branch) => cmd.arg(origin_ref(branch.name())),
                    Base::Head => cmd.arg("HEAD"),
                };
            }
            WorktreeStart::Branch(local) => {
                // Given its whole name, git detaches the worktree at the
                // branch's commit. The short one is the branch, whatever tag
                // has it too.
                cmd.arg(at.path()).arg(local.name().as_str());
            }
            WorktreeStart::TrackRemote(remote) => {
                let branch = remote.name();
                cmd.args(["-b", branch.as_str()])
                    .arg(at.path())
                    .arg(origin_ref(branch));
            }
            WorktreeStart::AtRemote(remote) => {
                let branch = remote.name();
                cmd.args(["--no-track", "-B", branch.as_str()])
                    .arg(at.path())
                    .arg(origin_ref(branch));
            }
        }
        let out = process::output_within(&mut cmd, CHECKOUT_TIMEOUT)?;
        if out.status.success() {
            Ok(())
        } else {
            Err(process::failed(&cmd, &out))
        }
    }

    fn prune_worktrees(&self, repo: &RepoRoot) -> Result<(), CommandError> {
        process::run(git(repo.path()).args(["worktree", "prune"])).map(drop)
    }

    fn dirty_files(&self, checkout: &model::Checkout) -> Result<usize, CommandError> {
        Ok(Self::status(checkout.path())?.len())
    }

    fn unreachable_commits(&self, checkout: &model::Checkout) -> Result<usize, CommandError> {
        Self::count(
            checkout.path(),
            &["HEAD", "--not", "--branches", "--remotes"],
        )
    }

    fn created_branches(&self, worktree: &AgentWorktree) -> Result<Vec<LocalBranch>, CommandError> {
        let worktree = worktree.path();
        let branches = refs::local(worktree)?;
        let mut at_head = branches.iter().filter(|(_, at)| *at == AtHead::CheckedOut);
        let current = at_head.next().map(|(branch, _)| branch.name());
        // Read after the refs: a branch made in between is then only missing.
        // The other way round it takes the place of the one the worktree was
        // made on, when nothing in the log names that.
        let arrivals = reflog::arrivals(&Self::head_log(worktree)?, current);
        let candidates = reflog::candidates(&arrivals);
        let mut found: Vec<LocalBranch> = branches.into_iter().map(|(b, _)| b).collect();
        found.retain(|branch| candidates.contains(branch.name()));
        let names: Vec<String> = found.iter().map(|b| local_ref(b.name())).collect();
        let logs = Self::reflogs(worktree, &names)?;
        found.retain(|branch| {
            let log = logs.get(&local_ref(branch.name()));
            log.is_some_and(|log| reflog::created_by(&arrivals, branch.name(), log))
        });
        Ok(found)
    }

    fn branch_age(
        &self,
        worktree: &AgentWorktree,
        branch: &BranchName,
    ) -> Result<BranchAge, CommandError> {
        let worktree = worktree.path();
        Ok(reflog::age(
            &Self::head_log(worktree)?,
            &Self::branch_log(worktree, branch)?,
        ))
    }
}

impl Refs for Git {
    fn refs(&self, repo: &RepoRoot) -> Result<RepoRefs, CommandError> {
        let dir = repo.path();
        let all = refs::all(dir)?;
        let lacks = |b: &Tracked| matches!(b.remote, Remote::Lacks(_));
        let merged = if all.local.iter().any(lacks) {
            Self::merged_into(dir, &all)?
        } else {
            Vec::new()
        };
        let mut branches = Branches::default();
        for b in all.local {
            let name = b.branch.name();
            if b.used == Used::InWorktree {
                branches.in_worktrees.insert(name.clone());
            }
            match b.remote {
                Remote::Lacks(Unpushed::Never) if all.on_origin.is_empty() => {}
                Remote::Lacks(unpushed) if !merged.contains(&b.branch) => {
                    branches.unpushed.insert(name.clone(), unpushed);
                }
                Remote::Lacks(_) | Remote::Gone | Remote::HasAll => {}
            }
            branches.local.push(b.branch);
        }
        branches.on_origin = all.on_origin;
        let default = match &all.trunk {
            Trunk::OnOrigin(default) => Some(default.name()),
            Trunk::Assumed => None,
        };
        Ok(RepoRefs::new(branches, default))
    }

    fn local_branch(
        &self,
        repo: &RepoRoot,
        branch: &BranchName,
    ) -> Result<Option<LocalBranch>, CommandError> {
        let tip = Self::tip(repo.path(), &local_ref(branch))?;
        Ok(tip.map(|tip| LocalBranch::found(branch.clone(), tip)))
    }

    fn remote_branch(
        &self,
        repo: &RepoRoot,
        branch: &BranchName,
    ) -> Result<Option<RemoteBranch>, CommandError> {
        let tip = Self::tip(repo.path(), &origin_ref(branch))?;
        Ok(tip.map(|tip| RemoteBranch::found(branch.clone(), tip)))
    }

    fn fetch(&self, repo: &RepoRoot, what: &Fetch) -> Result<(), CommandError> {
        let mut cmd = git(repo.path());
        let into = origin_ref(&what.branch());
        let from = match what {
            Fetch::Branch(branch) => local_ref(branch),
            Fetch::PullRequest(number) => format!("refs/pull/{number}/head"),
        };
        // An explicit refspec lands the tracking branch even in a clone
        // whose configured refspec doesn't cover it (`--single-branch`).
        cmd.args(["fetch", "-q", "origin"])
            .arg(format!("+{from}:{into}"));
        let out = process::output_within(&mut cmd, CHECKOUT_TIMEOUT)?;
        if out.status.success()
            || String::from_utf8_lossy(&out.stderr).contains("couldn't find remote ref")
        {
            Ok(())
        } else {
            Err(process::failed(&cmd, &out))
        }
    }

    fn branch_state(
        &self,
        repo: &RepoRoot,
        branch: &BranchName,
    ) -> Result<BranchState, CommandError> {
        let Some(local) = self.local_branch(repo, branch)? else {
            return Ok(BranchState::Missing);
        };
        let branch = local.name();
        let Some(base) = Self::default_base(repo.path())? else {
            return Ok(BranchState::Unknown);
        };
        let ahead = Self::count(
            repo.path(),
            &[&format!(
                "{}..{}",
                origin_ref(base.name()),
                local_ref(branch)
            )],
        )?;
        match NonZeroUsize::new(ahead) {
            None => Ok(BranchState::Safe),
            Some(ahead) => Self::upstream_state(repo, branch, ahead),
        }
    }

    fn delete_branch(&self, repo: &RepoRoot, branch: LocalBranch) -> Result<(), CommandError> {
        process::run(git(repo.path()).args(["branch", "-D", branch.name().as_str()])).map(drop)
    }

    fn prune(&self, repo: &RepoRoot) -> Result<(), CommandError> {
        let mut config = git(repo.path());
        config.args(["config", "--get-all", "remote.origin.fetch"]);
        let refspecs = process::output(&mut config)?.stdout;
        let refspecs = String::from_utf8_lossy(&refspecs);
        let mut into = refspecs.lines().filter_map(|r| Some(r.split_once(':')?.1));
        // Into any other ref, as in a mirror, it would delete local branches.
        if refspecs.is_empty() || !into.all(|r| r.starts_with(refs::REMOTES)) {
            return Ok(());
        }
        let mut cmd = git(repo.path());
        cmd.args(["remote", "prune", "origin"]);
        let out = process::output_within(&mut cmd, PRUNE_TIMEOUT)?;
        if !out.status.success() {
            return Err(process::failed(&cmd, &out));
        }
        Ok(())
    }

    fn deletable(&self, repo: &RepoRoot) -> Result<Vec<(LocalBranch, Backing)>, CommandError> {
        let dir = repo.path();
        let all = refs::all(dir)?;
        let merged = Self::merged_into(dir, &all)?;
        let free = all
            .local
            .into_iter()
            .filter(|b| b.used == Used::Nowhere && !all.trunk.is(b.branch.name()));
        let mut branches: Vec<(LocalBranch, Backing)> = free
            .map(|Tracked { branch, remote, .. }| {
                let backing = match (remote, merged.contains(&branch)) {
                    (Remote::Gone, _) => Backing::RemoteGone,
                    (Remote::Lacks(Unpushed::Never), true) => Backing::New,
                    (Remote::Lacks(Unpushed::Commits(_)) | Remote::HasAll, true) => Backing::Merged,
                    (Remote::Lacks(unpushed), false) => Backing::Unpushed(unpushed),
                    (Remote::HasAll, false) => Backing::Pushed,
                };
                (branch, backing)
            })
            .collect();
        let new = branches.iter().filter(|(_, b)| *b == Backing::New);
        let new: Vec<String> = new.map(|(b, _)| local_ref(b.name())).collect();
        let logs = Self::reflogs(dir, &new)?;
        for (branch, backing) in &mut branches {
            let log = logs.get(&local_ref(branch.name()));
            if *backing == Backing::New && !log.is_some_and(|log| reflog::only_created(log)) {
                *backing = Backing::Merged;
            }
        }
        Ok(branches)
    }

    fn trunk(&self, repo: &RepoRoot) -> Result<Trunk, CommandError> {
        Self::default_base(repo.path()).map(Trunk::from)
    }
}

impl NestedRepos for Git {
    fn unsaved(&self, repo: &NestedRepo) -> Result<Option<Unsaved>, CommandError> {
        let git = NestedGit::open(repo)?;
        let uncommitted_files = git.uncommitted()?.len();
        let kept_in = resolved(&git.common_dir()?);
        if !repo.deleted().any(|dir| kept_in.starts_with(resolved(dir))) {
            let only_here = ["HEAD", "--not", "--branches", "--tags", "--remotes"];
            return Ok(Unsaved::of(Work {
                uncommitted_files,
                unpushed_commits: if git.resolves("HEAD")? {
                    git.count(&only_here)?
                } else {
                    0
                },
                stashes: git.autostashes()?,
            }));
        }
        let listed = git.remotes()?;
        let remotes = saving_remotes(&listed);
        let mut unpushed = vec!["--exclude=refs/stash".to_string()];
        // A release tag can be on no branch of the remote it was fetched from.
        if !remotes.is_empty() {
            unpushed.push("--exclude=refs/tags/*".to_string());
        }
        unpushed.extend(["--all", "--not"].map(String::from));
        unpushed.extend(remotes.iter().map(|name| format!("--remotes={name}")));
        let unpushed: Vec<&str> = unpushed.iter().map(String::as_str).collect();
        let stashed = if git.resolves("refs/stash")? {
            // A stash outlives its reflog, which is all that counts them.
            git.count(&["--walk-reflogs", "refs/stash"])?.max(1)
        } else {
            0
        };
        Ok(Unsaved::of(Work {
            uncommitted_files,
            unpushed_commits: git.count(&unpushed)?,
            stashes: stashed + git.every_autostash()?,
        }))
    }

    fn check_whole(&self, repo: &NestedRepo) -> Result<(), CommandError> {
        NestedGit::check_whole(repo)
    }

    fn init(&self, at: &Stage) -> Result<(), CommandError> {
        process::run(git(at.path()).args(["init", "-q"])).map(drop)
    }
}

impl Diffs for Git {
    fn facts(
        &self,
        checkout: &model::Checkout,
        stacked: &BTreeMap<BranchName, BranchBase>,
    ) -> Result<WorktreeFacts, CommandError> {
        let worktree = checkout.path();
        let status = Status::read(worktree, Self::status(worktree)?);
        let pending = Self::pending(worktree, &Self::last_commit(worktree)?, &status)?;
        let compared = Self::compared(worktree, stacked)?;
        let Some((base, head)) = compared_refs(&compared) else {
            return Ok(WorktreeFacts {
                changed: pending.clone(),
                pending,
                ..WorktreeFacts::unchanged(compared)
            });
        };
        let (behind, ahead) = Self::compare(worktree, &base, &head)?;
        Ok(WorktreeFacts {
            ahead,
            behind,
            changed: Self::fork_changes(worktree, &base, &status)?,
            pending,
            compared,
        })
    }

    fn branch_log(
        &self,
        checkout: &model::Checkout,
        compared: &Compared,
    ) -> Result<BranchLog, CommandError> {
        let worktree = checkout.path();
        Ok(BranchLog {
            base: compared.base().cloned(),
            commits: match compared_refs(compared) {
                Some((base, head)) => Self::log(worktree, &base, &head)?,
                None => Vec::new(),
            },
            uncommitted: Self::status(worktree)?,
        })
    }

    fn commit_diff(
        &self,
        checkout: &model::Checkout,
        sha: &CommitSha,
    ) -> Result<Vec<(Change, FileDiff)>, CommandError> {
        let worktree = checkout.path();
        let commit = ReadRange::found(DiffRange::Commit(sha.clone()));
        let mut cmd = range_diff(worktree, &commit, &["--patch", "--no-color"]);
        match process::output_capped(&mut cmd, DIFF_TIMEOUT, DIFF_BYTES * 4)? {
            Capped::Whole(out) if !out.status.success() => Err(process::failed(&cmd, &out)),
            Capped::Whole(out) => Ok(split_commit(&String::from_utf8_lossy(&out.stdout), false)),
            Capped::Cut { stdout } => Ok(split_commit(&String::from_utf8_lossy(&stdout), true)),
        }
    }

    fn file_diff(
        &self,
        checkout: &model::Checkout,
        change: &Change,
        base: &DiffBase,
    ) -> Result<FileDiff, CommandError> {
        let worktree = checkout.path();
        let path = change.path.as_path();
        let binary = || FileDiff::Binary {
            bytes: std::fs::metadata(worktree.join(path)).ok().map(|m| m.len()),
        };
        let mut cmd = literal_git(worktree);
        cmd.args(["diff", "--no-color", "--no-ext-diff"]);
        let untracked = match change.kind {
            ChangeKind::Tracked {
                lines: Lines::Binary,
                ..
            } => return Ok(binary()),
            ChangeKind::Tracked { .. } => {
                let since = match base {
                    DiffBase::Fork(base) => Self::fork_point(worktree, &base_ref(base))?,
                    DiffBase::Head => Self::last_commit(worktree)?,
                };
                cmd.arg(since).arg("--").arg(path);
                false
            }
            ChangeKind::Untracked { .. } => {
                cmd.args(["--no-index", "--", "/dev/null"]).arg(path);
                true
            }
        };
        run_capped_diff(&mut cmd, untracked, binary)
    }

    fn range_changes(
        &self,
        repo: &RepoRoot,
        range: &DiffRange,
    ) -> Result<RangeFiles, CommandError> {
        let read = ReadRange::found(match range {
            DiffRange::Branch(BranchRange { base, head }) => DiffRange::Branch(BranchRange {
                base: Self::nearest(repo.path(), base, head)?,
                head: head.clone(),
            }),
            DiffRange::Commit(_) => range.clone(),
        });
        let out = process::run(&mut range_diff(repo.path(), &read, &["--numstat", "-z"]))?;
        let files = parse_numstat(&out);
        Ok(RangeFiles { read, files })
    }

    fn range_file_diff(
        &self,
        repo: &RepoRoot,
        read: &ReadRange,
        change: &Change,
    ) -> Result<FileDiff, CommandError> {
        if change.lines() == Lines::Binary {
            return Ok(FileDiff::Binary { bytes: None });
        }
        let mut cmd = range_diff(repo.path(), read, &["--patch", "--no-color"]);
        cmd.arg(&change.path);
        run_capped_diff(&mut cmd, false, || FileDiff::Binary { bytes: None })
    }

    fn range_log(&self, repo: &RepoRoot, range: &BranchRange) -> Result<BranchLog, CommandError> {
        let base = Self::nearest(repo.path(), &range.base, &range.head)?;
        Ok(BranchLog {
            commits: Self::log(repo.path(), &base_ref(&base), &local_ref(&range.head))?,
            base: Some(base),
            uncommitted: Vec::new(),
        })
    }
}

fn run_capped_diff(
    cmd: &mut Command,
    allow_exit_1: bool,
    binary: impl FnOnce() -> FileDiff,
) -> Result<FileDiff, CommandError> {
    let (stdout, cut) = match process::output_capped(cmd, DIFF_TIMEOUT, DIFF_BYTES)? {
        Capped::Cut { stdout } => (stdout, true),
        Capped::Whole(out) => {
            let ok = out.status.success() || (allow_exit_1 && out.status.code() == Some(1));
            if !ok {
                return Err(process::failed(cmd, &out));
            }
            (out.stdout, false)
        }
    };
    let text = String::from_utf8_lossy(&stdout);
    Ok(parse_diff(&text, DIFF_LINES, cut).unwrap_or_else(binary))
}

/// Undoes git's quoting of a path with a quote, backslash or control
/// character in it: `"a\"b"` with C escapes and octal bytes.
fn unquote(token: &str) -> Option<String> {
    let inner = token.strip_prefix('"')?.strip_suffix('"')?;
    let mut bytes = Vec::with_capacity(inner.len());
    let mut chars = inner.bytes().peekable();
    while let Some(b) = chars.next() {
        if b != b'\\' {
            bytes.push(b);
            continue;
        }
        let escaped = chars.next()?;
        bytes.push(match escaped {
            b'a' => 7,
            b'b' => 8,
            b'f' => 12,
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'v' => 11,
            b'0'..=b'7' => {
                let mut value = u32::from(escaped - b'0');
                for _ in 0..2 {
                    let digit = chars.next_if(|d| (b'0'..=b'7').contains(d))?;
                    value = value * 8 + u32::from(digit - b'0');
                }
                u8::try_from(value).ok()?
            }
            other => other,
        });
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// A path as a header line gives it, minus the `prefix` git puts on it:
/// possibly quoted, and followed by a tab when it has a space in it.
fn header_path(raw: &str, prefix: &str) -> Option<String> {
    let path = if raw.starts_with('"') {
        unquote(raw)?
    } else {
        raw.strip_suffix('\t').unwrap_or(raw).to_string()
    };
    path.strip_prefix(prefix).map(str::to_string)
}

/// `x` in `a/x b/x`, which a path with ` b/` in it can't confuse: both halves
/// are the same length.
fn same_path_halves(rest: &str) -> Option<String> {
    let path_len = rest.len().checked_sub(5)? / 2;
    let (old, new) = (rest.get(..2 + path_len)?, rest.get(3 + path_len..)?);
    let path = old.strip_prefix("a/")?;
    (rest.as_bytes().get(2 + path_len) == Some(&b' ') && new.strip_prefix("b/") == Some(path))
        .then(|| path.to_string())
}

/// The new path in `diff --git a/x b/y`, for diffs with no `+++` line.
fn git_header_path(rest: &str) -> Option<String> {
    let second = if rest.starts_with('"') {
        let mut escaped = false;
        let end = rest.char_indices().skip(1).find(|&(_, c)| {
            let closes = c == '"' && !escaped;
            escaped = c == '\\' && !escaped;
            closes
        })?;
        rest[end.0 + 1..].trim_start()
    } else if let Some(at) = rest.find(" \"") {
        &rest[at + 1..]
    } else {
        return same_path_halves(rest).or_else(|| {
            rest.strip_prefix("a/")?
                .split(" b/")
                .next()
                .map(str::to_string)
        });
    };
    header_path(second, "b/")
}

/// The path a file's chunk of a commit's diff is about.
fn chunk_path(chunk: &[&str]) -> Option<String> {
    let first_of = |prefix: &str, strip: &str| {
        chunk
            .iter()
            .find_map(|l| l.strip_prefix(prefix).and_then(|r| header_path(r, strip)))
    };
    first_of("+++ ", "b/")
        .or_else(|| first_of("--- ", "a/"))
        .or_else(|| git_header_path(chunk[0].strip_prefix("diff --git ")?))
}

/// The per-file diffs in a commit's diff, in git's order, with their
/// counts. A `cut` output ended in the middle of its last file.
fn split_commit(out: &str, cut: bool) -> Vec<(Change, FileDiff)> {
    let mut chunks: Vec<Vec<&str>> = Vec::new();
    for line in out.lines() {
        if line.starts_with("diff --git ") {
            chunks.push(Vec::new());
        }
        if let Some(chunk) = chunks.last_mut() {
            chunk.push(line);
        }
    }
    let last = chunks.len().saturating_sub(1);
    chunks
        .into_iter()
        .enumerate()
        .filter_map(|(i, chunk)| {
            let path = chunk_path(&chunk)?;
            let text = chunk.join("\n");
            let diff = parse_diff(&text, DIFF_LINES, cut && i == last)
                .unwrap_or(FileDiff::Binary { bytes: None });
            let lines = match &diff {
                FileDiff::Binary { .. } => Lines::Binary,
                FileDiff::Text { lines, .. } => Lines::Counted {
                    added: lines.iter().filter(|l| l.starts_with('+')).count(),
                    removed: lines.iter().filter(|l| l.starts_with('-')).count(),
                },
            };
            Some((Change::tracked(path, lines, TrackedState::Committed), diff))
        })
        .collect()
}

/// The hunks of `git diff` output, from the first `@@`, at most `keep` lines
/// of them. `None` when git says the file is binary. A `cut` diff ended
/// mid-line because it was too big to read whole.
fn parse_diff(out: &str, keep: usize, cut: bool) -> Option<FileDiff> {
    let mut lines = out.lines().skip_while(|l| !l.starts_with("@@")).peekable();
    if lines.peek().is_none() && out.lines().any(|l| l.starts_with("Binary files")) {
        return None;
    }
    let short = |line: &str| -> String {
        if line.chars().count() > DIFF_LINE_CHARS {
            line.chars()
                .take(DIFF_LINE_CHARS)
                .chain(std::iter::once('…'))
                .collect()
        } else {
            line.to_string()
        }
    };
    let mut kept: Vec<String> = lines.by_ref().take(keep).map(short).collect();
    let more = lines.count();
    if cut && more == 0 {
        kept.pop();
        kept.push("@@ … the rest of the diff is too big to show".to_string());
    }
    Some(FileDiff::Text { lines: kept, more })
}

#[cfg(test)]
mod tests;
