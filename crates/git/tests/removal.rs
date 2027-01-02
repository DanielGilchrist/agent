//! Removal over real git: which branches an agent's removal deletes, read
//! from the reflogs of a real worktree.

use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::Command;

use agent_core::branches::LocalBranch;
use agent_core::model::Removable;
use agent_core::names::BranchName;
use agent_core::ops::{self, Deletes, Doom, Error, Hazard, RemovalPlan, Removed, Services};
use agent_core::paths::{AgentWorktree, Layout, RepoRoot};
use agent_core::ports::{Refs, Worktrees};
use agent_core::sessions::Attachment;
use agent_core::several::Several;
use agent_core::testing::World;
use agent_git::Git;

/// Runs git in `dir` as if at `secs` past the epoch, which is the time its
/// reflog entries record.
fn git_at(dir: &Path, secs: u64, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "core.logAllRefUpdates=true",
        ])
        .args(args)
        .env("GIT_COMMITTER_DATE", format!("@{secs} +0000"))
        .env("GIT_AUTHOR_DATE", format!("@{secs} +0000"))
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct Fixture {
    _tmp: tempfile::TempDir,
    world: World,
    layout: Layout,
    repo: RepoRoot,
    worktree: AgentWorktree,
    exe: PathBuf,
}

impl Fixture {
    /// A clone with a branch `pre` made before the agent's worktree, which
    /// starts detached at origin's default branch as `agent` makes them.
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("a temp dir");
        let base = tmp.path().canonicalize().expect("canonical");
        let origin = base.join("origin");
        std::fs::create_dir_all(&origin).expect("creates");
        git_at(&origin, 50, &["init", "-q", "-b", "main"]);
        git_at(
            &origin,
            50,
            &["commit", "-q", "--allow-empty", "-m", "init"],
        );
        git_at(
            &base,
            60,
            &["clone", "-q", origin.to_str().expect("utf-8"), "work"],
        );
        let work = base.join("work");
        git_at(&work, 100, &["branch", "pre"]);
        let repo = RepoRoot::new(work.clone()).expect("absolute");
        let layout = Layout::new(base.join("worktrees")).expect("absolute");
        let worktree = layout.worktree(&repo, "fix".parse().expect("a name"));
        git_at(
            &work,
            200,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                worktree.path().to_str().expect("utf-8"),
                "origin/main",
            ],
        );
        Self {
            _tmp: tmp,
            world: World::new(),
            layout,
            repo,
            worktree,
            exe: PathBuf::from("/bin/agent"),
        }
    }

    fn svc(&self) -> Services<'_> {
        Services {
            vcs: &Git,
            forge: &self.world.forge,
            host: &self.world.host,
            store: &self.world.store,
            harnesses: &self.world.harnesses,
            layout: &self.layout,
            exe: &self.exe,
            own: None,
            attachment: Attachment::Window,
        }
    }

    fn agent(&self, secs: u64, args: &[&str]) {
        git_at(self.worktree.path(), secs, args);
    }

    fn plan(&self) -> RemovalPlan {
        ops::plan_removal(self.svc(), Removable::Worktree(self.worktree.clone()))
            .expect("plans")
            .elsewhere()
            .expect("not our own session")
    }

    fn local_branches(&self) -> Vec<String> {
        git_at(
            self.repo.path(),
            0,
            &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
        )
        .lines()
        .map(str::to_string)
        .collect()
    }
}

fn doomed(plan: &RemovalPlan) -> Vec<String> {
    match plan.deletes() {
        Deletes::Agent { branches, .. } => branches
            .into_iter()
            .flat_map(Several::iter)
            .map(|b| b.name().to_string())
            .collect(),
        Deletes::Session { .. } | Deletes::Folder { .. } => Vec::new(),
    }
}

fn dooms(plan: &RemovalPlan) -> Vec<(String, Doom)> {
    match plan.deletes() {
        Deletes::Agent { branches, .. } => branches
            .into_iter()
            .flat_map(Several::iter)
            .map(|b| (b.name().to_string(), b.doom()))
            .collect(),
        Deletes::Session { .. } | Deletes::Folder { .. } => Vec::new(),
    }
}

fn branch(name: &str) -> BranchName {
    name.parse().expect("a branch name")
}

#[test]
fn removal_deletes_every_branch_the_agent_created_and_keeps_the_rest() {
    let f = Fixture::new();
    f.agent(210, &["checkout", "-q", "-b", "first-try"]);
    f.agent(211, &["commit", "-q", "--allow-empty", "-m", "attempt"]);
    f.agent(220, &["switch", "-q", "-c", "second-try"]);
    f.agent(230, &["checkout", "-q", "pre"]);
    f.agent(240, &["checkout", "-q", "-b", "fix"]);
    git_at(f.repo.path(), 245, &["branch", "made-in-main"]);
    f.agent(250, &["checkout", "-q", "made-in-main"]);
    f.agent(260, &["checkout", "-q", "fix"]);

    let plan = f.plan();
    assert_eq!(doomed(&plan), ["first-try", "fix", "second-try"]);
    assert_eq!(
        plan.hazards()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        [
            "first-try has 1 unmerged commit",
            "second-try has 1 unmerged commit"
        ]
    );

    let removed =
        ops::remove(f.svc(), plan.approve().expect_err("loses work").force()).expect("removes");
    let Removed::Agent {
        branches, warnings, ..
    } = removed
    else {
        panic!("an agent was removed");
    };
    assert_eq!(
        branches,
        [branch("first-try"), branch("fix"), branch("second-try")]
    );
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(f.local_branches(), ["made-in-main", "main", "pre"]);
}

#[test]
fn a_branch_checked_out_in_another_worktree_is_kept() {
    let f = Fixture::new();
    f.agent(210, &["checkout", "-q", "-b", "handed-over"]);
    f.agent(220, &["checkout", "-q", "-b", "fix"]);
    let elsewhere = f.layout.worktree(&f.repo, "other".parse().expect("a name"));
    git_at(
        f.repo.path(),
        230,
        &[
            "worktree",
            "add",
            "-q",
            elsewhere.path().to_str().expect("utf-8"),
            "handed-over",
        ],
    );
    assert_eq!(doomed(&f.plan()), ["fix"]);
}

#[test]
fn a_change_in_the_branches_between_plan_and_removal_is_refused() {
    let f = Fixture::new();
    f.agent(210, &["checkout", "-q", "-b", "fix"]);
    let forced = f.plan().approve().expect("nothing to lose");
    f.agent(220, &["checkout", "-q", "-b", "late"]);
    f.agent(221, &["checkout", "-q", "fix"]);
    assert!(matches!(
        ops::remove(f.svc(), forced),
        Err(Error::Changed(_))
    ));
    assert!(f.worktree.path().exists());
    assert_eq!(f.local_branches(), ["fix", "late", "main", "pre"]);

    let again = f.plan();
    assert_eq!(doomed(&again), ["fix", "late"]);
    ops::remove(f.svc(), again.approve().expect("nothing to lose")).expect("removes");
    assert_eq!(f.local_branches(), ["main", "pre"]);
}

#[test]
fn the_branch_a_worktree_was_made_on_and_a_renamed_branch_count_as_created_there() {
    let f = Fixture::new();
    let born = f
        .layout
        .worktree(&f.repo, "review".parse().expect("a name"));
    git_at(
        f.repo.path(),
        300,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "reviewed",
            born.path().to_str().expect("utf-8"),
            "origin/main",
        ],
    );
    git_at(born.path(), 310, &["checkout", "-q", "-b", "draft"]);
    git_at(born.path(), 320, &["branch", "-m", "renamed"]);
    git_at(born.path(), 330, &["checkout", "-q", "reviewed"]);
    let names = |worktree| -> Vec<String> {
        let created = created(worktree).into_iter();
        created.map(|(name, _)| name).collect()
    };
    assert_eq!(names(&born), ["renamed", "reviewed"]);
    assert_eq!(names(&f.worktree), Vec::<String>::new());
}

/// The branches made in `worktree` and where each is.
fn created(worktree: &AgentWorktree) -> Vec<(String, String)> {
    let found = Git.created_branches(worktree).expect("reads");
    let of = |b: &LocalBranch| (b.name().to_string(), b.tip().to_string());
    found.iter().map(of).collect()
}

#[test]
fn each_change_to_the_branches_made_in_a_worktree_shows_in_the_next_read() {
    let f = Fixture::new();
    let tip = |of: &str| git_at(f.repo.path(), 0, &["rev-parse", of]);
    f.agent(210, &["checkout", "-q", "-b", "a"]);
    f.agent(211, &["commit", "-q", "--allow-empty", "-m", "one"]);
    f.agent(220, &["checkout", "-q", "-b", "b"]);
    let (first, base) = (tip("a"), tip("origin/main"));
    let made = |names: &[(&str, &String)]| -> Vec<(String, String)> {
        let owned = names
            .iter()
            .map(|(n, at)| ((*n).to_string(), (*at).clone()));
        owned.collect()
    };
    assert_eq!(created(&f.worktree), made(&[("a", &first), ("b", &first)]));

    f.agent(230, &["pack-refs", "--all"]);
    f.agent(231, &["tag", "a"]);
    assert_eq!(
        created(&f.worktree),
        made(&[("a", &first), ("b", &first)]),
        "packed"
    );

    f.agent(240, &["branch", "-f", "a", "origin/main"]);
    assert_eq!(
        created(&f.worktree),
        made(&[("a", &base), ("b", &first)]),
        "reset"
    );

    f.agent(250, &["branch", "-m", "c"]);
    assert_eq!(
        created(&f.worktree),
        made(&[("a", &base), ("c", &first)]),
        "renamed"
    );

    f.agent(260, &["symbolic-ref", "refs/heads/link", "refs/heads/a"]);
    f.agent(261, &["checkout", "-q", "link"]);
    assert_eq!(
        created(&f.worktree),
        made(&[("a", &base), ("c", &first)]),
        "a link"
    );

    f.agent(270, &["checkout", "-q", "-b", "d"]);
    f.agent(271, &["branch", "-q", "-D", "c"]);
    assert_eq!(
        created(&f.worktree),
        made(&[("a", &base), ("d", &base)]),
        "deleted"
    );

    let log = "logs/refs/heads/d";
    std::fs::remove_file(f.repo.path().join(".git").join(log)).expect("removes");
    assert_eq!(
        created(&f.worktree),
        made(&[("a", &base)]),
        "a log that is gone"
    );

    expire_reflogs(&f.repo);
    assert_eq!(created(&f.worktree), made(&[]), "expired");
}

#[test]
fn a_branch_that_points_at_another_and_has_no_log_goes_by_the_log_of_that_one() {
    let f = Fixture::new();
    f.agent(210, &["branch", "a"]);
    f.agent(210, &["symbolic-ref", "refs/heads/link", "refs/heads/a"]);
    let log = f.repo.path().join(".git/logs/refs/heads/link");
    if log.exists() {
        std::fs::remove_file(log).expect("removes");
    }
    f.agent(210, &["checkout", "-q", "link"]);
    f.agent(210, &["checkout", "-q", "a"]);
    let names: Vec<_> = created(&f.worktree)
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(names, ["a", "link"]);
}

const COUNTED: &str = "COUNTED_WORKTREES";

/// The only worktree there is, in a test run again by [`commands_of`].
fn counted() -> Option<AgentWorktree> {
    let root = std::env::var_os(COUNTED)?;
    let layout = Layout::new(root.into()).expect("absolute");
    layout.scan().expect("lists").pop()
}

/// The git commands `test` runs once it is run again with git told to log
/// them, which a process can't change for itself safely.
fn commands_of(test: &str, f: &Fixture) -> Vec<String> {
    let trace = f.layout.root().join("trace");
    let again = Command::new(std::env::current_exe().expect("a test binary"))
        .args(["--exact", test])
        .env("GIT_TRACE", &trace)
        .env(COUNTED, f.layout.root())
        .output()
        .expect("runs");
    let said = String::from_utf8_lossy(&again.stdout);
    assert!(said.contains("1 passed"), "{said}");
    let trace = std::fs::read_to_string(trace).expect("reads");
    let ran = trace.lines().filter_map(|line| {
        let (_, command) = line.split_once("built-in: git ")?;
        command.split(' ').next()
    });
    // The user's ssh command is looked up once for each process.
    let ran = ran.filter(|command| *command != "config");
    ran.map(str::to_string).collect()
}

#[test]
fn the_branches_made_in_a_worktree_take_three_commands_however_many_there_are() {
    if let Some(worktree) = counted() {
        assert_eq!(Git.created_branches(&worktree).expect("reads").len(), 12);
        return;
    }
    let f = Fixture::new();
    for k in 0..12 {
        f.agent(210 + k, &["checkout", "-q", "-b", &format!("b{k}")]);
    }
    let name = "the_branches_made_in_a_worktree_take_three_commands_however_many_there_are";
    assert_eq!(commands_of(name, &f), ["for-each-ref", "reflog", "reflog"]);
}

#[test]
fn a_repos_branches_take_two_commands_however_many_there_are_and_the_repo_of_a_folder_one() {
    if let Some(worktree) = counted() {
        let repo = Git.repo_of(worktree.searchable()).expect("asks");
        Git.refs(&repo.expect("a repo")).expect("reads");
        return;
    }
    let name =
        "a_repos_branches_take_two_commands_however_many_there_are_and_the_repo_of_a_folder_one";
    let f = Fixture::new();
    for k in 0..12 {
        f.agent(210 + k, &["checkout", "-q", "-b", &format!("b{k}")]);
    }
    let ran = commands_of(name, &f);
    assert_eq!(ran, ["worktree", "for-each-ref", "for-each-ref"]);
}

fn expire_reflogs(repo: &RepoRoot) {
    git_at(
        repo.path(),
        0,
        &["reflog", "expire", "--expire=now", "--all"],
    );
}

#[test]
fn the_branch_the_agent_is_on_is_deleted_after_its_reflogs_expire() {
    let f = Fixture::new();
    f.agent(210, &["checkout", "-q", "-b", "fix"]);
    f.agent(211, &["commit", "-q", "--allow-empty", "-m", "work"]);
    expire_reflogs(&f.repo);

    let plan = f.plan();
    assert_eq!(dooms(&plan), [("fix".to_string(), Doom::Head)]);
    ops::remove(f.svc(), plan.approve().expect_err("loses work").force()).expect("removes");
    assert_eq!(f.local_branches(), ["main", "pre"]);
}

#[test]
fn a_branch_from_before_the_worktree_that_the_agent_is_on_is_kept() {
    let f = Fixture::new();
    f.agent(210, &["checkout", "-q", "pre"]);
    f.agent(211, &["commit", "-q", "--allow-empty", "-m", "work"]);

    let plan = f.plan();
    assert_eq!(doomed(&plan), Vec::<String>::new());
    ops::remove(f.svc(), plan.approve().expect("nothing to lose")).expect("removes");
    assert_eq!(f.local_branches(), ["main", "pre"]);
}

#[test]
fn an_abandoned_branch_whose_reflogs_expired_is_kept() {
    let f = Fixture::new();
    f.agent(210, &["checkout", "-q", "-b", "abandoned"]);
    f.agent(211, &["commit", "-q", "--allow-empty", "-m", "attempt"]);
    f.agent(220, &["checkout", "-q", "-b", "fix"]);
    expire_reflogs(&f.repo);

    assert_eq!(dooms(&f.plan()), [("fix".to_string(), Doom::Head)]);
}

/// Puts the agent on a branch `work`, one commit ahead of origin, with a tag
/// of the same name at origin's commit.
fn tag_an_unmerged_branch(f: &Fixture) {
    f.agent(300, &["checkout", "-q", "-b", "work"]);
    f.agent(301, &["tag", "work"]);
    f.agent(302, &["commit", "-q", "--allow-empty", "-m", "unmerged"]);
}

#[test]
fn a_tag_with_the_branchs_name_doesnt_hide_the_commits_its_removal_would_lose() {
    let f = Fixture::new();
    tag_an_unmerged_branch(&f);
    assert_eq!(
        f.plan().hazards(),
        [Hazard::Unmerged {
            branch: branch("work"),
            ahead: NonZeroUsize::MIN
        }]
    );
}

#[test]
fn an_agent_whose_unmerged_branch_shares_a_tags_name_isnt_merged() {
    let f = Fixture::new();
    assert_eq!(ops::merged(f.svc()).expect("lists").len(), 1);
    tag_an_unmerged_branch(&f);
    assert_eq!(ops::merged(f.svc()).expect("lists"), []);
}
