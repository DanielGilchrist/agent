use std::os::unix::fs::{MetadataExt, symlink};

use agent_core::contents::RepoWork;
use agent_core::contents::first_commit::{FirstCommit, LeftOut, Plan, Selection};
use agent_core::discover;
use agent_core::ops::{self, Error, Services};
use agent_core::paths::Layout;
use agent_core::testing::World;

use super::*;
use crate::Git;

const ME: &str = "[user]\nname = Me\nemail = me@example.com\n";
const INNER: &str = "FIRST_COMMIT_TEST";

/// Runs the calling test again with a global config of its own, which a
/// process can't change for itself safely. `false` when this is that run.
fn again_with(config: &str) -> bool {
    if std::env::var_os(INNER).is_some() {
        return false;
    }
    let base = tempfile::tempdir().expect("a temp dir");
    let home = base.path().canonicalize().expect("exists");
    let config = config.replace("HOME", home.to_str().expect("UTF-8"));
    std::fs::write(home.join("global"), config).expect("writes");
    let mut again = Command::new(std::env::current_exe().expect("a test binary"));
    for (variable, _) in std::env::vars_os() {
        let name = variable.to_string_lossy();
        if name.starts_with("GIT_") || name == "EMAIL" {
            again.env_remove(&variable);
        }
    }
    let thread = thread::current();
    let out = again
        .args(["--exact", thread.name().expect("named after its test")])
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("GIT_CONFIG_GLOBAL", home.join("global"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(INNER, &home)
        .output()
        .expect("runs");
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{said}");
    assert!(said.contains("1 passed"), "{said}");
    true
}

/// An agent's folder and `repos`, where it is to go as `site`.
struct Idea {
    base: PathBuf,
    layout: Layout,
    folder: OwnFolder,
    destination: RepoRoot,
}

impl Idea {
    /// In the directory of its own that the test was run again with.
    fn with(files: &[(&str, &str)]) -> Self {
        let home = PathBuf::from(std::env::var_os(INNER).expect("run again"));
        let base = tempfile::tempdir_in(home).expect("a temp dir").keep();
        Self::within(base, files)
    }

    fn within(base: PathBuf, files: &[(&str, &str)]) -> Self {
        let layout = Layout::new(base.join("worktrees")).expect("absolute");
        let folder = layout.own_folder("idea".parse().expect("parses"));
        std::fs::create_dir_all(folder.path()).expect("creates");
        std::fs::create_dir_all(base.join("repos")).expect("creates");
        let destination = RepoRoot::new(base.join("repos/site")).expect("absolute");
        let made = Self {
            base,
            layout,
            folder,
            destination,
        };
        for (file, text) in files {
            made.put(file, text);
        }
        made
    }

    fn put(&self, file: &str, text: &str) {
        let at = self.folder.path().join(file);
        std::fs::create_dir_all(at.parent().expect("a parent")).expect("creates");
        std::fs::write(at, text).expect("writes");
    }

    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.folder.path().join(file)).expect("reads")
    }

    fn sh(&self, script: &str) {
        let mut sh = Command::new("sh");
        sh.args(["-ec", script]).current_dir(self.folder.path());
        assert!(sh.status().expect("runs").success(), "{script}");
    }

    fn git(&self, args: &[&str]) -> String {
        crate::tests::run_git(self.folder.path(), args)
    }

    fn plan(&self) -> Result<Plan, Error> {
        Plan::of(&Git, &self.layout, &self.folder, &self.destination)
    }

    #[track_caller]
    fn planned(&self) -> FirstCommit {
        match self.plan().expect("plans") {
            Plan::Commit(first) => first,
            Plan::Already { work, .. } => panic!("a repo with {work:?}"),
        }
    }

    fn carry_out(&self, first: FirstCommit) -> Result<Selection, Error> {
        first.carry_out(&Git, &self.layout)
    }

    fn committed(&self) -> Vec<String> {
        let listed = self.git(&["ls-tree", "-r", "--name-only", "-z", "HEAD"]);
        let names = listed.split_terminator('\0');
        names.map(String::from).collect()
    }

    /// The commit has only `files`, git finds nothing left to commit, and
    /// nothing is left beside where the folder goes.
    #[track_caller]
    fn assert_commits(&self, files: &[&str]) {
        let committed = self.carry_out(self.planned()).expect("commits");
        assert_eq!(self.committed(), files);
        assert_eq!(names(committed.files()), files);
        assert_eq!(self.git(&["status", "--porcelain"]), "");
        assert_eq!(self.beside(), [] as [PathBuf; 0]);
    }

    /// Planning is refused, and neither it nor anything before it changed
    /// anything.
    #[track_caller]
    fn assert_no_plan(&self, refused: impl Fn(&FirstCommitError) -> bool) {
        let before = self.everything();
        let found = self.plan();
        let as_expected = matches!(&found, Err(Error::FirstCommit(e)) if refused(e));
        assert!(as_expected, "{found:?}");
        assert_eq!(self.everything(), before);
    }

    #[track_caller]
    fn assert_changed(&self, first: FirstCommit) {
        let before = self.everything();
        let refused = self.carry_out(first);
        assert!(matches!(refused, Err(Error::Changed(_))), "{refused:?}");
        assert_eq!(self.everything(), before);
    }

    fn beside(&self) -> Vec<PathBuf> {
        let entries = std::fs::read_dir(self.base.join("repos")).expect("reads");
        entries.map(|entry| entry.expect("reads").path()).collect()
    }

    /// Each path in the folder and beside where it goes, with its mode, times
    /// and contents.
    fn everything(&self) -> Vec<String> {
        let mut left = vec![self.folder.path().to_path_buf(), self.base.join("repos")];
        let mut found = Vec::new();
        while let Some(at) = left.pop() {
            let meta = at.symlink_metadata().expect("exists");
            let bytes = if meta.is_file() {
                std::fs::read(&at).ok()
            } else {
                None
            };
            // Planning makes and deletes a directory in `repos`.
            let mtime = (at != self.base.join("repos")).then(|| (meta.mtime(), meta.mtime_nsec()));
            found.push(format!("{at:?} {:o} {mtime:?} {bytes:?}", meta.mode()));
            if meta.is_dir() {
                let entries = std::fs::read_dir(&at).into_iter().flatten();
                left.extend(entries.map(|entry| entry.expect("reads").path()));
            }
        }
        found.sort();
        found
    }
}

fn names(files: &BTreeSet<PathBuf>) -> Vec<&str> {
    let files = files.iter();
    files.map(|file| file.to_str().expect("UTF-8")).collect()
}

fn left_out(selection: &Selection) -> Vec<(&str, LeftOut)> {
    let paths = selection.left_out().iter();
    paths
        .map(|(path, why)| (path.to_str().expect("UTF-8"), *why))
        .collect()
}

#[test]
fn a_plan_says_what_goes_in_and_what_is_left_out_and_changes_nothing() {
    if again_with(ME) {
        return;
    }
    let made = Idea::with(&[
        ("notes.md", "four"),
        ("web/app.js", "123456"),
        ("web/node_modules/x/index.js", "x"),
        ("web/.env", "KEY=1"),
        ("web/.env.example", "KEY="),
        ("docs/target", "x"),
        ("web/target/debug/app", "x"),
        ("out.log", "x"),
        (".gitignore", "*.log"),
        ("lib/f", "x"),
    ]);
    made.sh("git init -q lib && chmod 640 .gitignore");
    let before = made.everything();
    let plan = made.planned();
    assert_eq!(made.everything(), before);
    let shown = plan.selection();
    let files = [
        ".gitignore",
        "docs/target",
        "notes.md",
        "web/.env.example",
        "web/app.js",
    ];
    assert_eq!(names(shown.files()), files);
    let tally = shown.tally().expect("files");
    assert_eq!(tally.size().as_deref(), Some("20 bytes"));
    assert_eq!(
        left_out(shown),
        [
            ("lib", LeftOut::Repo),
            ("out.log", LeftOut::Ignored),
            ("web/.env", LeftOut::LooksSecret),
            ("web/node_modules", LeftOut::Generated),
            ("web/target", LeftOut::Generated),
        ]
    );
    made.assert_commits(&files);
    assert_eq!(
        made.read(".gitignore"),
        "*.log\n/lib\n/web/.env\nnode_modules/\ntarget/\n"
    );
    let mode = made.folder.path().join(".gitignore").metadata();
    assert_eq!(mode.expect("exists").mode() & 0o777, 0o640);
}

#[test]
fn a_secret_isnt_committed_wherever_it_is_and_however_it_is_spelt() {
    if again_with(ME) {
        return;
    }
    let made = Idea::with(&[
        ("a/b/.ENV.local", "x"),
        ("a/ID_rsa", "x"),
        ("a/Server.PEM", "x"),
        ("Secrets/db.yml", "x"),
        ("odd [1] \\*?.key", "x"),
        ("token end ", "x"),
        ("token.\r", "x"),
        ("a/keep", "x"),
    ]);
    made.assert_commits(&[".gitignore", "a/keep", "token end "]);
}

#[test]
fn a_secret_an_existing_gitignore_brings_back_is_ignored_again() {
    if again_with(ME) {
        return;
    }
    let made = Idea::with(&[
        (".gitignore", ".env\n!.env"),
        (".env", "x"),
        ("app/.gitignore", "!.env\n"),
        ("app/.env", "x"),
    ]);
    made.assert_commits(&[".gitignore", "app/.gitignore"]);
    assert_eq!(made.read(".gitignore"), ".env\n!.env\n/.env\n");
    assert_eq!(made.read("app/.gitignore"), "!.env\n/.env\n");
}

#[test]
fn a_gitignore_that_is_itself_ignored_gets_the_lines_and_isnt_committed() {
    if again_with(ME) {
        return;
    }
    let made = Idea::with(&[(".gitignore", ".gitignore\n"), (".env", "x"), ("a", "x")]);
    made.assert_commits(&["a"]);
    assert_eq!(made.read(".gitignore"), ".gitignore\n/.env\n");
}

#[test]
fn a_name_git_wont_track_is_left_out_and_said() {
    if again_with(ME) {
        return;
    }
    let made = Idea::with(&[("a", "x"), ("git~1", "x")]);
    symlink("a", made.folder.path().join(".gitmodules")).expect("links");
    assert_eq!(
        left_out(made.planned().selection()),
        [
            (".gitmodules", LeftOut::Untrackable),
            ("git~1", LeftOut::Untrackable),
        ]
    );
    made.assert_commits(&[".gitignore", "a"]);
}

#[test]
fn a_commit_that_lacks_a_file_or_has_another_never_reaches_the_folder() {
    if again_with(ME) {
        return;
    }
    let made = Idea::with(&[("a", "x"), ("git~1", "x"), ("other", "x")]);
    let started = || Beside::start(&made.folder, &made.destination).expect("starts");
    let files = |names: &[&str]| names.iter().map(PathBuf::from).collect();
    let differs = |done: Result<()>, by: &str| {
        let as_expected =
            matches!(&done, Err(FirstCommitError::Differs(path)) if path == Path::new(by));
        assert!(as_expected, "{done:?}");
        assert!(!made.folder.path().join(".git").exists());
        assert_eq!(made.beside(), [] as [PathBuf; 0]);
    };
    differs(Box::new(started()).commit(&files(&["a", "git~1"])), "git~1");
    let more = started();
    let staged = more
        .command()
        .args(["update-index", "--add", "other"])
        .status();
    assert!(staged.expect("runs").success());
    differs(Box::new(more).commit(&files(&["a"])), "other");
    let replaced = started();
    replaced.list().expect("lists");
    made.sh("rm a && git init -q a && git -C a commit -qm one --allow-empty");
    differs(Box::new(replaced).commit(&files(&["a"])), "a");
}

#[test]
fn an_edit_as_soon_as_the_commit_is_made_is_seen() {
    if again_with("[core]\ntrustctime = false\n[user]\nname = Me\nemail = m@e\n") {
        return;
    }
    let made = Idea::with(&[("a", "one")]);
    made.carry_out(made.planned()).expect("commits");
    made.put("a", "two");
    assert_eq!(made.git(&["status", "--porcelain"]), "M a");
}

#[test]
fn what_the_plan_left_out_is_refused_once_nothing_keeps_it_out() {
    if again_with(ME) {
        return;
    }
    let made = Idea::with(&[(".gitignore", "*.log\n"), ("a.log", "x"), (".env", "x")]);
    let plan = made.planned();
    made.put(".gitignore", "");
    made.assert_changed(plan);

    let made = Idea::with(&[("lib/f", "x")]);
    made.sh("git init -q lib");
    let plan = made.planned();
    made.sh("mv lib/.git ../gone");
    made.assert_changed(plan);
}

#[test]
fn a_folder_that_became_a_repo_or_was_replaced_is_refused() {
    if again_with(ME) {
        return;
    }
    let made = Idea::with(&[("a", "x")]);
    let plan = made.planned();
    made.sh("git init -q");
    made.assert_changed(plan);

    let made = Idea::with(&[("a", "x")]);
    let plan = made.planned();
    std::fs::rename(made.folder.path(), made.base.join("was")).expect("moves");
    std::fs::create_dir(made.folder.path()).expect("creates");
    made.assert_changed(plan);
}

#[test]
fn what_was_carried_out_says_what_differs_from_the_plan() {
    if again_with(ME) {
        return;
    }
    let made = Idea::with(&[("a", "x"), ("gone", "x")]);
    let plan = made.planned();
    made.put("sub/token.txt", "x");
    made.put("b", "x");
    made.sh("rm gone");
    let done = made.carry_out(plan).expect("commits");
    assert_eq!(names(done.files()), [".gitignore", "a", "b"]);
    assert_eq!(left_out(&done), [("sub/token.txt", LeftOut::LooksSecret)]);
    assert_eq!(done.ignores().len(), 1);
    assert_eq!(made.committed(), [".gitignore", "a", "b"]);
}

#[test]
fn an_accent_the_file_system_spells_another_way_is_no_other_file() {
    if again_with(ME) {
        return;
    }
    let made = Idea::with(&[
        ("cafe\u{301}/.git/x", "x"),
        ("cafe\u{301}/f", "x"),
        ("the\u{301}/menu", "x"),
        ("the\u{301}/.env", "x"),
        ("the\u{301}/.gitignore", "*.log\n"),
    ]);
    let left: Vec<_> = made
        .planned()
        .selection()
        .left_out()
        .values()
        .copied()
        .collect();
    assert_eq!(left, [LeftOut::Repo, LeftOut::LooksSecret]);
    made.carry_out(made.planned()).expect("commits");
    assert_eq!(made.committed().len(), 3);
    assert_eq!(made.git(&["status", "--porcelain"]), "");
}

#[test]
fn a_nested_repo_isnt_committed_empty_whole_damaged_or_linked() {
    if again_with(ME) {
        return;
    }
    let made = Idea::with(&[
        ("empty/f", "x"),
        ("damaged/.git/x", "x"),
        ("damaged/sub/f", "x"),
        ("linked/.git", "gitdir: /nowhere\n"),
        ("linked/f", "x"),
        ("whole/f", "x"),
    ]);
    made.sh(
        "git init -q empty && git init -q whole && git -C whole add f && \
             git -C whole commit -qm one",
    );
    let repos = ["damaged", "empty", "linked", "whole"].map(|repo| (repo, LeftOut::Repo));
    assert_eq!(left_out(made.planned().selection()), repos);
    made.assert_commits(&[".gitignore"]);
}

#[test]
fn a_bare_repo_is_left_out_as_a_repo() {
    if again_with(ME) {
        return;
    }
    let made = Idea::with(&[("a", "x")]);
    made.sh(
        "git init -q ../src && git -C ../src commit -qm one --allow-empty && \
             git clone -q --bare ../src mirror.git",
    );
    assert_eq!(
        left_out(made.planned().selection()),
        [("mirror.git", LeftOut::Repo)]
    );
    made.assert_commits(&[".gitignore", "a"]);
}

#[test]
fn a_folder_that_is_a_bare_repo_is_refused_and_so_is_one_that_became_one() {
    if again_with(ME) {
        return;
    }
    let made = Idea::with(&[("a", "x")]);
    let planned = made.planned();
    made.sh("git init -q --bare .");
    let became = made.carry_out(planned);
    assert!(matches!(became, Err(Error::Changed(_))), "{became:?}");
    made.assert_no_plan(|e| matches!(e, FirstCommitError::Bare));
}

#[test]
fn a_gitignore_with_another_name_elsewhere_stays_one_file() {
    if again_with(ME) {
        return;
    }
    let made = Idea::with(&[(".gitignore", "*.log"), (".env", "x")]);
    made.sh("ln .gitignore ../other");
    made.assert_commits(&[".gitignore"]);
    let other = made.folder.path().with_file_name("other");
    assert_eq!(
        std::fs::read_to_string(other).expect("reads"),
        "*.log\n/.env\n"
    );
}

#[test]
fn only_files_and_links_go_in_and_a_link_isnt_followed() {
    if again_with(ME) {
        return;
    }
    let made = Idea::with(&[("a", "x")]);
    made.sh("mkfifo pipe");
    // A socket's path is limited to about 104 bytes.
    let short = tempfile::Builder::new().tempdir_in("/tmp").expect("a dir");
    let listening = std::os::unix::net::UnixListener::bind(short.path().join("s"));
    std::fs::rename(short.path().join("s"), made.folder.path().join("socket")).expect("moves");
    std::fs::create_dir(made.base.join("outside")).expect("creates");
    std::fs::write(made.base.join("outside/private"), "x").expect("writes");
    symlink("../../../outside", made.folder.path().join("link")).expect("links");
    made.assert_commits(&["a", "link"]);
    assert_eq!(
        made.git(&["cat-file", "-p", "HEAD:link"]),
        "../../../outside"
    );
    drop(listening);
}

#[test]
fn a_gitignore_that_cant_be_read_or_added_to_is_refused_by_the_plan() {
    if again_with(ME) {
        return;
    }
    let made = Idea::with(&[(".env", "x"), ("a/.gitignore", "x"), ("a/b", "x")]);
    made.sh("chmod 000 a/.gitignore");
    made.assert_no_plan(|e| matches!(e, FirstCommitError::Unreadable(_)));

    let made = Idea::with(&[(".env", "x"), ("a", "x")]);
    made.sh("ln -s a .gitignore");
    made.assert_no_plan(|e| matches!(e, FirstCommitError::Unreadable(_)));

    let made = Idea::with(&[(".env", "x"), (".gitignore/a", "x")]);
    made.assert_no_plan(|e| matches!(e, FirstCommitError::IgnoreFile(_)));
}

#[test]
fn a_file_that_cant_be_read_is_left_out_and_a_folder_is_refused() {
    if again_with(ME) {
        return;
    }
    let made = Idea::with(&[("a", "x"), ("locked", "x")]);
    made.sh("chmod 000 locked");
    let plan = made.planned();
    let unread = [("locked", LeftOut::Unreadable)];
    assert_eq!(left_out(plan.selection()), unread);
    made.assert_commits(&[".gitignore", "a"]);

    let made = Idea::with(&[("a", "x"), ("shut/f", "x")]);
    made.sh("chmod 000 shut");
    made.assert_no_plan(|e| matches!(e, FirstCommitError::Unreadable(_)));
    made.sh("chmod 755 shut");
}

#[test]
fn a_secret_no_gitignore_can_name_is_refused() {
    if again_with(ME) {
        return;
    }
    let made = Idea::with(&[("line\nend.key", "x"), ("line end.key", "x")]);
    made.assert_no_plan(|e| matches!(e, FirstCommitError::Unignorable(_)));
    let made = Idea::with(&[("line\nend", "x"), ("line end", "x")]);
    made.assert_commits(&["line\nend", "line end"]);
}

#[test]
fn an_empty_folder_gets_an_empty_commit() {
    if again_with(ME) {
        return;
    }
    let made = Idea::with(&[]);
    assert_eq!(made.planned().selection().tally(), None);
    made.assert_commits(&[]);
    assert_eq!(made.git(&["rev-list", "--count", "HEAD"]), "1");
}

#[test]
fn a_folder_that_is_a_repo_stays_byte_for_byte_and_runs_nothing() {
    if again_with(ME) {
        return;
    }
    let made = Idea::with(&[("a", "x"), ("b", "x"), (".gitattributes", "* filter=x")]);
    made.sh("git init -q && git add . && git commit -qm one && \
             echo staged > b && git add b && echo edited > a && echo new > .env && \
             run=\"touch '$PWD/ran'; cat\" && git config core.fsmonitor \"$run\" && \
             git config filter.x.clean \"$run\" && git config gpg.program \"$run\"");
    let before = made.everything();
    let plan = made.plan().expect("plans");
    assert!(matches!(
        plan,
        Plan::Already {
            work: Some(RepoWork::Unknown),
            ..
        }
    ));
    assert_eq!(made.everything(), before);

    let made = Idea::with(&[("a", "x")]);
    made.sh("git init -q && git add a");
    let before = made.everything();
    let plan = made.plan().expect("plans");
    assert!(matches!(
        plan,
        Plan::Already { work: Some(RepoWork::Unsaved(unsaved)), .. }
            if unsaved.to_string() == "1 uncommitted file"
    ));
    assert_eq!(made.everything(), before);

    let made = Idea::with(&[("a", "x"), (".git", "gitdir: ../other\n")]);
    made.assert_no_plan(|e| matches!(e, FirstCommitError::Elsewhere));
}

#[test]
fn a_repo_that_wouldnt_work_once_its_folder_is_moved_has_no_plan() {
    if again_with(ME) {
        return;
    }
    let not_whole: fn(&FirstCommitError) -> bool = |e| matches!(e, FirstCommitError::NotWhole(_));
    let made = Idea::with(&[("a", "x"), (".git/x", "x")]);
    made.assert_no_plan(not_whole);

    let made = Idea::with(&[("a", "x")]);
    made.sh("git init -q && git config core.worktree /");
    made.assert_no_plan(not_whole);
    made.sh("git config --unset core.worktree && git config core.bare true");
    made.assert_no_plan(not_whole);
    made.sh(
        "git config core.bare false && mv .git ../kept && mkdir .git && \
             cp ../kept/HEAD .git && echo ../../kept > .git/commondir",
    );
    made.assert_no_plan(not_whole);

    let made = Idea::with(&[("a", "x")]);
    made.sh("git init -q && git add a && git commit -qm one && git worktree add -q ../../fix");
    made.assert_no_plan(|e| matches!(e, FirstCommitError::Worktrees));
    made.sh("git worktree remove ../../fix");
    assert!(matches!(made.plan().expect("plans"), Plan::Already { .. }));
}

#[test]
fn one_cut_short_before_the_rename_ends_the_same_and_isnt_listed_as_a_repo() {
    if again_with(ME) {
        return;
    }
    let made = Idea::with(&[("a", "x"), (".env", "x")]);
    let left = Beside::start(&made.folder, &made.destination).expect("starts");
    let line = BTreeSet::from([OsString::from("/.env")]);
    left.ignore(Path::new(".gitignore"), &line).expect("writes");
    let staged = left.command().args(["add", "a"]).status();
    assert!(staged.expect("runs").success());

    let refused = made.plan();
    let underway = matches!(
        &refused,
        Err(Error::FirstCommit(FirstCommitError::Underway(_)))
    );
    assert!(underway, "{refused:?}");
    let other = RepoRoot::new(made.base.join("repos/other")).expect("absolute");
    let beside = Beside::start(&made.folder, &other);
    assert!(matches!(beside, Err(FirstCommitError::Underway(_))));

    let Beside {
        git_dir,
        _lock: lock,
        ..
    } = left;
    drop(lock);
    let git_dir = git_dir.keep();
    assert_eq!(made.beside(), [git_dir]);
    let listed = discover::catalogue(&[made.base.join("repos")], &made.layout);
    assert_eq!(listed.repos(), [] as [&RepoRoot; 0]);

    made.assert_commits(&[".gitignore", "a"]);
    assert_eq!(made.read(".gitignore"), "/.env\n");
}

#[test]
fn with_no_identity_nothing_is_made() {
    if again_with("") {
        return;
    }
    let made = Idea::with(&[("a", "x")]);
    // It fails before it finds that nothing can be made there.
    made.sh("rmdir ../../../repos");
    let refused = made.plan();
    let unknown = matches!(
        &refused,
        Err(Error::FirstCommit(FirstCommitError::NoIdentity))
    );
    assert!(unknown, "{refused:?}");
}

#[test]
fn the_users_config_for_the_destination_applies_and_their_hooks_dont_run() {
    let config = format!(
        "{ME}[init]\ndefaultBranch = trunk\ntemplateDir = HOME/template\n\
         [core]\nhooksPath = HOME/template/hooks\n\
         [filter \"up\"]\nclean = tr a-z A-Z\n\
         [includeIf \"gitdir:HOME/work/repos/\"]\npath = HOME/work.config\n"
    );
    if again_with(&config) {
        return;
    }
    let home = PathBuf::from(std::env::var_os(INNER).expect("run again"));
    std::fs::write(home.join("work.config"), "[user]\nemail = me@work\n").expect("writes");
    let made = Idea::within(
        home.join("work"),
        &[("a", "x"), (".gitattributes", "a filter=up\n")],
    );
    made.sh(
        "mkdir -p \"$HOME/template/hooks\" \"$HOME/template/info\" && \
         echo skipped > \"$HOME/template/info/exclude\" && echo x > skipped && \
         for hook in pre-commit prepare-commit-msg commit-msg post-commit post-index-change \
             reference-transaction pre-auto-gc; do \
             printf '#!/bin/sh\\ntouch \"$HOME/ran\"\\n' > \"$HOME/template/hooks/$hook\"; \
             chmod +x \"$HOME/template/hooks/$hook\"; done",
    );
    let done = made.carry_out(made.planned()).expect("commits");
    assert!(!home.join("ran").exists());
    assert_eq!(names(done.files()), [".gitattributes", "a"]);
    assert_eq!(made.git(&["show", "HEAD:a"]), "X");
    let by = made.git(&["log", "--format=%an %ae %cn %ce", "trunk"]);
    assert_eq!(by, "Me me@work Me me@work");
    assert!(made.folder.path().join(".git/hooks/pre-commit").exists());

    let config = made.read(".git/config");
    assert!(!config.contains("worktree"), "{config}");
    assert!(config.contains("bare = false"), "{config}");
    let moved = made.destination.path();
    std::fs::rename(made.folder.path(), moved).expect("moves");
    assert_eq!(crate::tests::run_git(moved, &["status", "--porcelain"]), "");
}

#[test]
fn signing_that_fails_leaves_no_repo() {
    let config = format!("{ME}[commit]\ngpgSign = true\n[gpg]\nprogram = /usr/bin/false\n");
    if again_with(&config) {
        return;
    }
    let made = Idea::with(&[("a", "x")]);
    let before = made.everything();
    let unsigned = made.carry_out(made.planned());
    let failed = matches!(&unsigned, Err(Error::FirstCommit(FirstCommitError::Git(_))));
    assert!(failed, "{unsigned:?}");
    assert_eq!(made.everything(), before);
}

#[test]
fn a_commit_is_signed_with_the_users_key_when_they_sign_theirs() {
    let config =
        format!("{ME}signingKey = HOME/key\n[commit]\ngpgSign = true\n[gpg]\nformat = ssh\n");
    if again_with(&config) {
        return;
    }
    let made = Idea::with(&[("a", "x")]);
    made.sh("ssh-keygen -q -t ed25519 -N '' -f \"$HOME/key\"");
    made.carry_out(made.planned()).expect("commits");
    let commit = made.git(&["cat-file", "commit", "HEAD"]);
    assert!(commit.contains("BEGIN SSH SIGNATURE"), "{commit}");
}

#[test]
fn an_agent_with_no_repo_moves_to_one_that_git_finds_with_its_files_committed() {
    if again_with(ME) {
        return;
    }
    let w = World::new();
    let svc = Services {
        vcs: &Git,
        ..w.svc()
    };
    let task = "pull stats".parse().expect("parses");
    let started = ops::start_no_repo(svc, &task, w.harness()).expect("starts");
    let name = started.session.as_str().parse().expect("parses");
    let folder = w.layout.own_folder(name);
    std::fs::write(folder.path().join("notes.md"), "mine").expect("writes");
    let repos = w.layout.root().with_file_name("repos");
    std::fs::create_dir(&repos).expect("creates");
    let to = repos.join("stats");

    let plan = ops::plan_move(svc, &folder, &to).expect("plans");
    let plan = plan.elsewhere().expect("not own");
    let moved = ops::move_to_repo(svc, plan).expect("moves");
    assert_eq!(moved.launch.expect("starts").session.as_str(), "stats");
    assert!(!folder.path().exists());
    let git = |args: &[&str]| crate::tests::run_git(&to, args);
    assert_eq!(git(&["ls-files"]).trim(), "notes.md");
    assert_eq!(git(&["status", "--porcelain"]).trim(), "");
    let found = ops::repo_for(svc, &to).expect("asks");
    assert_eq!(found, Some(RepoRoot::new(to.clone()).expect("absolute")));
    let (snapshot, _) = ops::snapshot(svc).expect("discovers");
    let names: Vec<_> = snapshot.entries().map(|(_, e)| e.name().as_str()).collect();
    assert_eq!(names, ["stats"]);
    let beside = std::fs::read_dir(&repos).expect("lists").count();
    assert_eq!(beside, 1);
}
