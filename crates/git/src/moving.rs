//! Moving an agent with no repo to a new one, with git's own repos.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use agent_core::contents::own_repo::OwnRepo;
use agent_core::ops::{self, Error, MoveError, Services};
use agent_core::paths::{Layout, OwnFolder};
use agent_core::testing::World;

use crate::Git;
use crate::tests::run_git;

/// The folder of the agent `idea`, which has a file.
struct Idea {
    base: tempfile::TempDir,
    folder: OwnFolder,
}

impl Idea {
    fn new() -> Self {
        let base = tempfile::tempdir().expect("a temp dir");
        let root = base.path().canonicalize().expect("exists");
        let layout = Layout::new(root.join("worktrees")).expect("absolute");
        let folder = layout.own_folder("idea".parse().expect("parses"));
        std::fs::create_dir_all(folder.path()).expect("creates");
        std::fs::write(folder.path().join("a"), "x").expect("writes");
        Self { base, folder }
    }

    fn after(script: &str) -> Self {
        let idea = Self::new();
        idea.sh(script);
        idea
    }

    fn sh(&self, script: &str) {
        let mut sh = Command::new("sh");
        sh.args(["-ec", script]).current_dir(self.folder.path());
        for who in ["AUTHOR", "COMMITTER"] {
            sh.env(format!("GIT_{who}_NAME"), "t");
            sh.env(format!("GIT_{who}_EMAIL"), "t@t");
        }
        assert!(sh.status().expect("runs").success(), "{script}");
    }

    fn becomes(&self) -> Result<OwnRepo, Error> {
        OwnRepo::of(&Git, &self.folder)
    }

    #[track_caller]
    fn assert_refused(&self, refused: impl Fn(&MoveError) -> bool) {
        let found = self.becomes();
        let as_expected = matches!(&found, Err(Error::Move(e)) if refused(e));
        assert!(as_expected, "{found:?}");
    }

    /// Each path with its mode, times and contents.
    fn everything(&self) -> Vec<String> {
        let mut left = vec![self.base.path().to_path_buf()];
        let mut found = Vec::new();
        while let Some(at) = left.pop() {
            let meta = at.symlink_metadata().expect("exists");
            let bytes = meta.is_file().then(|| std::fs::read(&at).expect("reads"));
            let changed = (meta.mode(), meta.mtime(), meta.mtime_nsec());
            found.push(format!("{at:?} {changed:?} {bytes:?}"));
            if meta.is_dir() {
                let entries = std::fs::read_dir(&at).expect("reads");
                left.extend(entries.map(|entry| entry.expect("reads").path()));
            }
        }
        found.sort();
        found
    }
}

#[test]
fn looking_at_a_folder_changes_nothing_and_runs_no_program_its_repo_names() {
    let plain = Idea::new();
    let before = plain.everything();
    assert!(matches!(plain.becomes(), Ok(OwnRepo::New(_))));
    assert_eq!(plain.everything(), before);

    let repo = Idea::after(
        "echo '* filter=x' > .gitattributes && git init -q && git add . && \
         git commit -qm one && echo edited > a && run=\"touch '$PWD/ran'; cat\" && \
         git config core.fsmonitor \"$run\" && git config filter.x.clean \"$run\"",
    );
    let before = repo.everything();
    assert!(matches!(repo.becomes(), Ok(OwnRepo::Already)));
    assert_eq!(repo.everything(), before);
}

#[test]
fn what_a_git_init_left_is_told_from_a_repo_with_something_in_it() {
    let stage = format!(".{}-init", agent_core::command::installed());
    let idea = Idea::after(&format!("git init -q {stage}"));
    assert!(matches!(idea.becomes(), Ok(OwnRepo::New(_))));
    idea.sh(&format!("cd {stage} && git commit -q --allow-empty -m one"));
    idea.assert_refused(|e| matches!(e, MoveError::InTheWay(_)));
}

#[test]
fn a_repo_that_wouldnt_work_once_its_folder_is_moved_is_refused() {
    let not_whole: fn(&MoveError) -> bool = |e| matches!(e, MoveError::NotWhole(_));
    Idea::after("mkdir .git && touch .git/x").assert_refused(not_whole);
    let idea = Idea::after("git init -q && git config core.worktree /");
    idea.assert_refused(not_whole);
    idea.sh("git config --unset core.worktree && git config core.bare true");
    idea.assert_refused(not_whole);
    idea.sh(
        "git config core.bare false && mv .git ../kept && mkdir .git && \
         cp ../kept/HEAD .git && echo ../../kept > .git/commondir",
    );
    idea.assert_refused(not_whole);
    Idea::after("echo 'gitdir: ../other' > .git")
        .assert_refused(|e| matches!(e, MoveError::RepoElsewhere));
    Idea::after("git init -q --bare .").assert_refused(|e| matches!(e, MoveError::Bare));

    let idea = Idea::after(
        "git init -q && git add a && git commit -qm one && git worktree add -q ../../fix",
    );
    idea.assert_refused(|e| matches!(e, MoveError::Worktrees));
    idea.sh("git worktree remove ../../fix");
    assert!(matches!(idea.becomes(), Ok(OwnRepo::Already)));
}

/// The agent `pull-stats` in a folder with a file and a repo in it, and where
/// it is to go.
fn started(w: &World) -> (Services<'_>, OwnFolder, PathBuf) {
    let svc = Services {
        vcs: &Git,
        ..w.svc()
    };
    let task = "pull stats".parse().expect("parses");
    let started = ops::start_no_repo(svc, &task, w.harness()).expect("starts");
    let name = started.session.as_str().parse().expect("parses");
    let folder = w.layout.own_folder(name);
    std::fs::write(folder.path().join("notes.md"), "mine").expect("writes");
    let nested = folder.path().join("site");
    std::fs::create_dir(&nested).expect("creates");
    run_git(&nested, &["init", "-q"]);
    let repos = w.layout.root().with_file_name("repos");
    std::fs::create_dir(&repos).expect("creates");
    (svc, folder, repos.join("stats"))
}

fn go(svc: Services<'_>, folder: &OwnFolder, to: &Path) -> Result<ops::Moved, Error> {
    let plan = ops::plan_move(svc, folder, to).expect("plans");
    ops::move_to_repo(svc, plan.elsewhere().expect("not own"))
}

#[test]
fn a_repo_left_by_a_move_that_was_given_up_is_moved_by_the_next_and_its_files_count_when_removed() {
    use std::os::unix::fs::PermissionsExt;
    let w = World::new();
    let (svc, folder, to) = started(&w);
    let repos = to.parent().expect("a parent").to_path_buf();
    let allow = move |mode| {
        let mode = std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(&repos, mode).expect("allowed");
    };
    let forbid = allow.clone();
    w.journal().meanwhile(move |_| forbid(0o500));
    assert!(go(svc, &folder, &to).is_err());
    w.journal().alone();
    allow(0o700);
    assert!(folder.path().join(".git/HEAD").is_file());

    let target = agent_core::model::Removable::Folder(folder.clone());
    let plan = ops::plan_removal(svc, target).expect("plans");
    let said = format!("{plan:?}");
    assert!(said.contains("uncommitted_files: 2"), "{said}");

    let moved = go(svc, &folder, &to).expect("moves");
    assert_eq!(moved.launch.expect("starts").session.as_str(), "stats");
    assert!(!folder.path().exists());
    let status = run_git(&to, &["status", "--porcelain"]);
    assert_eq!(status, "?? notes.md\n?? site/");
    assert!(to.join("site/.git").is_dir());
    let found = ops::repo_for(svc, &to).expect("asks").expect("a repo");
    assert_eq!(found.path(), to);
    let (snapshot, _) = ops::snapshot(svc).expect("discovers");
    let names: Vec<_> = snapshot.entries().map(|(_, e)| e.name().as_str()).collect();
    assert_eq!(names, ["stats"]);
}
