use super::*;
use crate::document::Doc;
use crate::fixtures::{log, modified, point_at_branch, read_commits};
use agent_core::changes::{Change, Compared, WorktreeFacts};

const WHO: &str = "obs-layout-4";

/// `files` changed and uncommitted with `branch` checked out.
fn on(branch: &str, files: &[Change]) -> WorktreeFacts {
    WorktreeFacts {
        pending: files.to_vec(),
        changed: files.to_vec(),
        ..WorktreeFacts::unchanged(Compared::Branch {
            branch: branch.parse().expect("valid"),
            base: crate::fixtures::origin_main(),
        })
    }
}

fn on_feature(files: &[Change]) -> WorktreeFacts {
    on("feature", files)
}

fn failed() -> Cause {
    Cause::message("git timed out".into())
}

fn status(m: &Model) -> Option<&str> {
    m.status.as_ref().map(|s| s.text.as_str())
}

/// Git answers another ask for the facts, which is then drawn.
fn facts_again(m: &mut Model, read: Result<WorktreeFacts, Cause>) {
    let at = m.clock.mono();
    let created = Ok(m.track(&name(WHO)).created_branches.clone());
    m.track(&name(WHO)).inspection = Some(crate::fixtures::inspection(at));
    let answer = Msg::Inspected {
        name: name(WHO),
        stacking: Stacking::default(),
        read: read.map(Inspected::of),
        created,
    };
    update(m, answer);
    crate::fixtures::painted(m, (140, 48));
}

/// A snapshot lists the agent with `branch` checked out.
fn listed_on(m: &mut Model, branch: &str) {
    let path = "/w/helpcentre0/obs-layout-4";
    let observation = Observation {
        sessions: agent_core::testing::standing(vec![crate::fixtures::live(WHO, path)]),
        repos: vec![(
            root("/src/helpcentre0"),
            RepoWorktrees {
                main: wt("/src/helpcentre0"),
                linked: vec![crate::fixtures::on_branch(path, branch)],
            },
        )],
        ..Observation::default()
    };
    let layout = Layout::new("/w".into()).expect("absolute");
    let limit = agent_core::testing::NAME_LIMIT;
    let snapshot = assemble(&observation, &layout, &[], limit).0;
    update(m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
    crate::fixtures::painted(m, (140, 48));
}

fn refs_are(m: &mut Model, branches: &[&str]) {
    let root = crate::fixtures::root(m);
    let refs = crate::fixtures::refs(branches.iter().copied());
    crate::fixtures::set_refs(m, &root, refs);
    crate::fixtures::painted(m, (140, 48));
}

fn log_asks(m: &mut Model) -> Vec<Key> {
    let effects = tick_at(m, m.clock).into_iter();
    effects
        .filter_map(|e| match e {
            Effect::ReadDocument { key, .. } => key.commits_of().map(|_| key),
            _ => None,
        })
        .collect()
}

fn first() -> Commit {
    commit("aaa1111", "First")
}

fn second() -> Commit {
    commit("bbb2222", "Second")
}

fn on_sha(m: &Model) -> Option<String> {
    match m.hover()? {
        Hover::Commit(key) => Some(key.commit.sha.to_string()),
        _ => None,
    }
}

/// [3] Commits with the cursor on the second of two.
fn on_the_second_commit() -> Model {
    let mut m = stacked_branch_fixture();
    update(&mut m, key(KeyCode::Char('3')));
    m.show_tab(ChangesTab::Commits);
    facts_again(&mut m, Ok(on_feature(&[])));
    assert_eq!(log_asks(&mut m).len(), 1);
    read_commits(&mut m, vec![first(), second()]);
    update(&mut m, key(KeyCode::Char('j')));
    crate::fixtures::painted(&mut m, (140, 48));
    m
}

#[test]
fn the_commits_the_cursor_and_the_page_stay_while_they_are_read_again() {
    let mut m = on_the_second_commit();
    update(&mut m, key(KeyCode::Char('0')));
    let stays = |m: &mut Model, row: usize, what: &str| {
        crate::fixtures::painted(m, (140, 48));
        assert_eq!(on_sha(m), Some(second().sha.to_string()), "{what}");
        assert_eq!(m.changes_row(), Some(row), "{what}");
        assert!(m.main_focused(), "{what}");
    };
    facts_again(&mut m, Ok(on_feature(&[])));
    stays(&mut m, 1, "the facts were read");
    assert_eq!(log_asks(&mut m).len(), 1, "for the new facts");
    assert_eq!(log_asks(&mut m).len(), 0, "once");
    read_commits(&mut m, vec![commit("ccc3333", "New"), first(), second()]);
    stays(&mut m, 2, "there is one above it");

    facts_again(&mut m, Err(failed()));
    stays(&mut m, 2, "the facts couldn't be read");
    facts_again(&mut m, Ok(on_feature(&[])));
    let key = log_asks(&mut m).remove(0);
    let result = Err(failed());
    update(&mut m, Msg::Document { key, result });
    stays(&mut m, 2, "the commits couldn't be read");
    assert!(crate::fixtures::painted(&mut m, (140, 48)).contains("git: git timed out"));
    assert_eq!(log_asks(&mut m).len(), 0, "not at once");
    m.clock = m.clock.after(crate::document::ERROR_TTL);
    assert_eq!(log_asks(&mut m).len(), 1);
}

#[test]
fn reading_many_commits_takes_no_list_away() {
    let mut m = on_the_second_commit();
    for i in 0..40 {
        let key = Key::Commit(crate::document::CommitKey {
            name: name(WHO),
            commit: commit(&format!("{i:07}"), "One"),
        });
        assert!(m.docs.request(&key));
        let result = Ok(Doc::Folder(crate::document::FolderDocs::default()));
        update(&mut m, Msg::Document { key, result });
    }
    crate::fixtures::painted(&mut m, (140, 48));
    assert_eq!(on_sha(&m), Some(second().sha.to_string()));
    assert_eq!(log_asks(&mut m).len(), 0, "they are still known");
}

#[test]
fn escape_from_a_commit_goes_to_its_row_when_there_are_new_ones_above_it() {
    let mut m = on_the_second_commit();
    update(&mut m, key(KeyCode::Enter));
    assert!(m.place().drill().is_some());
    facts_again(&mut m, Ok(on_feature(&[])));
    read_commits(&mut m, vec![commit("ccc3333", "New"), first(), second()]);
    update(&mut m, key(KeyCode::Esc));
    crate::fixtures::painted(&mut m, (140, 48));
    assert_eq!(on_sha(&m), Some(second().sha.to_string()));
}

#[test]
fn the_commits_of_a_branch_are_answered_though_another_was_checked_out_since() {
    let mut m = on_the_second_commit();
    facts_again(&mut m, Ok(on_feature(&[])));
    let before = log_asks(&mut m).remove(0);
    facts_again(&mut m, Ok(on("other", &[])));
    let after = log_asks(&mut m).remove(0);
    assert_ne!(before.slot(), after.slot(), "one would replace the other");
    for (key, commit) in [(after, second()), (before, first())] {
        let result = Ok(log(vec![commit]));
        update(&mut m, Msg::Document { key, result });
    }
    crate::fixtures::painted(&mut m, (140, 48));
    assert_eq!(on_sha(&m), Some(second().sha.to_string()));
    facts_again(&mut m, Ok(on_feature(&[])));
    assert_eq!(on_sha(&m), Some(first().sha.to_string()));
}

#[test]
fn the_commit_being_read_stays_when_another_branch_is_checked_out() {
    type Step = fn(&mut Model);
    let facts: Step = |m| facts_again(m, Ok(on("other", &[])));
    let snapshot: Step = |m| listed_on(m, "other");
    for steps in [[facts, snapshot], [snapshot, facts]] {
        let mut m = stacked_branch_fixture();
        listed_on(&mut m, "feature");
        refs_are(&mut m, &["feature", "feature-child", "other"]);
        m.track(&name(WHO)).created_branches = vec!["feature".parse().expect("valid")];
        facts_again(&mut m, Ok(on_feature(&[])));
        for pressed in ['3', ']', ']'] {
            update(&mut m, key(KeyCode::Char(pressed)));
        }
        assert!(m.place().is(ChangesTab::Commits));
        read_commits(&mut m, vec![first(), second()]);
        for pressed in ['j', '0'] {
            update(&mut m, key(KeyCode::Char(pressed)));
        }
        for step in steps {
            step(&mut m);
            assert_eq!(on_sha(&m), Some(second().sha.to_string()));
            assert!(m.main_focused());
            let of = |key: Key| key.commits_of().map(|of| of.head().to_string());
            for asked in log_asks(&mut m) {
                assert_eq!(of(asked).as_deref(), Some("feature"));
            }
        }
    }
}

#[test]
fn a_late_failure_against_an_older_base_takes_nothing_from_the_commits_read_since() {
    let mut m = stacked_branch_fixture();
    facts_again(&mut m, Ok(on_feature(&[])));
    update(&mut m, key(KeyCode::Char('3')));
    m.show_tab(ChangesTab::Branches);
    point_at_branch(&mut m, "feature-child");
    m.show_tab(ChangesTab::Commits);
    let newer = log_asks(&mut m).remove(0);
    let mut older = newer.clone();
    match &mut older {
        Key::RangeBranch(key) => key.range.base = crate::fixtures::origin_main(),
        other => panic!("not a branch that isn't checked out: {other:?}"),
    }
    let late = |m: &mut Model| {
        let (key, result) = (older.clone(), Err(failed()));
        update(m, Msg::Document { key, result });
        assert!(!crate::fixtures::painted(m, (140, 48)).contains("git timed out"));
    };
    late(&mut m);
    let result = Ok(log(vec![first()]));
    update(&mut m, Msg::Document { key: newer, result });
    late(&mut m);
    assert_eq!(on_sha(&m), Some(first().sha.to_string()));
}

#[test]
fn commits_are_forgotten_with_what_they_are_of() {
    let mut m = on_the_second_commit();
    refs_are(&mut m, &["feature", "feature-child"]);
    assert_eq!(m.track(&name(WHO)).commits.len(), 1);
    for sha in ["aaa1111", "bbb2222"] {
        let compared = Compared::Detached {
            sha: sha.into(),
            base: crate::fixtures::origin_main(),
        };
        facts_again(&mut m, Ok(WorktreeFacts::unchanged(compared)));
        read_commits(&mut m, vec![first()]);
        assert_eq!(m.track(&name(WHO)).commits.len(), 2, "feature and {sha}");
    }
    refs_are(&mut m, &["feature-child"]);
    assert_eq!(m.track(&name(WHO)).commits.len(), 1, "feature was deleted");
}

fn on_path(m: &Model) -> Option<PathBuf> {
    match m.hover()? {
        Hover::Diff(key) => Some(key.change.path),
        _ => None,
    }
}

#[test]
fn the_file_being_read_stays_while_git_cant_read_the_checkout() {
    for tab in [ChangesTab::Files, ChangesTab::Branches] {
        let files = [modified("a.rs"), modified("b.rs")];
        let mut m = stacked_branch_fixture();
        facts_again(&mut m, Ok(on_feature(&files)));
        update(&mut m, key(KeyCode::Char('3')));
        m.show_tab(tab);
        m.settle();
        if tab == ChangesTab::Branches {
            update(&mut m, key(KeyCode::Enter));
            assert!(m.place().drill().is_some());
        }
        for pressed in ['j', '0'] {
            update(&mut m, key(KeyCode::Char(pressed)));
        }
        let stays = |m: &Model, row| {
            assert_eq!(on_path(m), Some("b.rs".into()), "{tab:?}");
            assert_eq!(m.changes_row(), Some(row), "{tab:?}");
            assert!(m.main_focused(), "{tab:?}");
        };
        facts_again(&mut m, Err(failed()));
        stays(&m, 1);
        let shown = crate::fixtures::painted(&mut m, (140, 48));
        assert!(shown.contains("a.rs") && shown.contains("git: git timed out"));

        let files = [modified("a.rs"), modified("aa.rs"), modified("b.rs")];
        facts_again(&mut m, Ok(on_feature(&files)));
        stays(&m, 2);
        assert!(!crate::fixtures::painted(&mut m, (140, 48)).contains("git timed out"));
    }
}

#[test]
fn the_cursor_stays_near_a_file_that_goes_from_an_open_folder() {
    let files = [
        "crates/core/src/a.rs",
        "crates/tui/src/b.rs",
        "crates/tui/src/c.rs",
    ];
    let mut m = stacked_branch_fixture();
    facts_again(&mut m, Ok(on_feature(&files.map(modified))));
    for pressed in ['3', '`'] {
        update(&mut m, key(KeyCode::Char(pressed)));
    }
    while on_path(&m) != Some(files[2].into()) {
        let row = m.changes_row();
        update(&mut m, key(KeyCode::Char('j')));
        assert_ne!(m.changes_row(), row, "c.rs is listed");
    }
    facts_again(&mut m, Ok(on_feature(&[files[0], files[1]].map(modified))));
    assert_eq!(on_path(&m), Some(files[1].into()));
}

#[test]
fn e_edits_nothing_in_a_checkout_git_cant_read() {
    for tab in [ChangesTab::Files, ChangesTab::Branches] {
        let mut m = stacked_branch_fixture();
        facts_again(&mut m, Ok(on_feature(&[modified("a.rs")])));
        update(&mut m, key(KeyCode::Char('3')));
        m.show_tab(tab);
        m.settle();
        if tab == ChangesTab::Branches {
            update(&mut m, key(KeyCode::Enter));
        }
        facts_again(&mut m, Err(failed()));
        assert_eq!(on_path(&m), Some("a.rs".into()), "{tab:?}");
        assert!(
            update(&mut m, key(KeyCode::Char('e'))).is_empty(),
            "{tab:?}"
        );
        assert_eq!(status(&m), Some("git timed out"), "{tab:?}");
    }
}

#[test]
fn the_cursor_comes_back_to_its_file_when_nothing_was_listed_for_a_while() {
    let mut m = stacked_branch_fixture();
    facts_again(
        &mut m,
        Ok(on_feature(&[modified("a.rs"), modified("b.rs")])),
    );
    for pressed in ['3', 'j'] {
        update(&mut m, key(KeyCode::Char(pressed)));
    }
    facts_again(&mut m, Ok(on_feature(&[])));
    assert_eq!(on_path(&m), None);
    let files = [modified("a.rs"), modified("aa.rs"), modified("b.rs")];
    facts_again(&mut m, Ok(on_feature(&files)));
    assert_eq!(on_path(&m), Some("b.rs".into()));
}

fn enter_says(m: &mut Model) -> Option<&str> {
    m.status = None;
    let (panel, at) = (m.panel.clone(), m.place().clone());
    let effects = update(m, key(KeyCode::Enter));
    assert!(effects.is_empty(), "{at:?}");
    assert_eq!(m.pane.session(), None, "{at:?}");
    assert_eq!(m.panel, panel, "{at:?}");
    status(m)
}

#[test]
fn enter_where_nothing_is_listed_says_why_and_never_enters_the_agent() {
    let mut m = stacked_branch_fixture();
    update(&mut m, key(KeyCode::Char('2')));
    m.toggle_activity_tab();
    assert_eq!(enter_says(&mut m), Some("no background commands"));

    update(&mut m, key(KeyCode::Char('3')));
    facts_again(&mut m, Ok(on_feature(&[])));
    assert_eq!(enter_says(&mut m), Some("no changes"));
    facts_again(&mut m, Err(failed()));
    assert_eq!(enter_says(&mut m), Some("git: git timed out"));
    facts_again(&mut m, Ok(on_feature(&[])));

    m.show_tab(ChangesTab::Commits);
    assert_eq!(enter_says(&mut m), Some("reading commits…"));
    read_commits(&mut m, Vec::new());
    assert_eq!(enter_says(&mut m), Some("no commits"));

    m.show_tab(ChangesTab::Branches);
    m.settle();
    update(&mut m, key(KeyCode::Enter));
    assert!(m.place().drill().is_some());
    assert_eq!(enter_says(&mut m), Some("no changes"));

    m.show_tab(ChangesTab::Branches);
    m.repo_refs.clear();
    m.settle();
    assert_eq!(enter_says(&mut m), Some("reading branches…"));
}

#[test]
fn e_on_a_branch_that_isnt_checked_out_or_a_commit_says_why_it_edits_nothing() {
    let mut m = stacked_branch_fixture();
    facts_again(&mut m, Ok(on_feature(&[])));
    update(&mut m, key(KeyCode::Char('3')));
    m.show_tab(ChangesTab::Commits);
    assert!(update(&mut m, key(KeyCode::Char('e'))).is_empty());
    assert_eq!(status(&m), Some("reading commits…"));

    let mut m = on_the_second_commit();
    assert!(update(&mut m, key(KeyCode::Char('e'))).is_empty());
    assert_eq!(
        status(&m),
        Some("a commit has no file to edit · ⏎ lists its files")
    );
    m.show_tab(ChangesTab::Branches);
    point_at_branch(&mut m, "feature-child");
    assert!(update(&mut m, key(KeyCode::Char('e'))).is_empty());
    assert_eq!(
        status(&m),
        Some("check out feature-child to edit its files")
    );
}

#[test]
fn the_files_of_what_is_checked_out_are_under_its_name_when_that_changes() {
    let mut m = stacked_branch_fixture();
    update(&mut m, key(KeyCode::Char('3')));
    m.show_tab(ChangesTab::Branches);
    m.settle();
    update(&mut m, key(KeyCode::Enter));
    assert!(!crate::fixtures::painted(&mut m, (140, 48)).contains("← other"));
    facts_again(&mut m, Ok(on("other", &[])));
    assert!(crate::fixtures::painted(&mut m, (140, 48)).contains("← other"));
    facts_again(&mut m, Err(failed()));
    assert!(crate::fixtures::painted(&mut m, (140, 48)).contains("← other"));
}

#[test]
fn folders_stay_closed_in_the_list_they_were_closed_in() {
    let files = [modified("lib/b.rs"), modified("src/a.rs")];
    let mut m = stacked_branch_fixture();
    m.changes_view = ChangesView::Tree;
    facts_again(&mut m, Ok(on_feature(&files)));
    update(&mut m, key(KeyCode::Char('3')));
    update(&mut m, key(KeyCode::Char('-')));
    assert_eq!(m.change_rows(), 2);

    m.show_tab(ChangesTab::Branches);
    m.settle();
    update(&mut m, key(KeyCode::Enter));
    assert_eq!(m.change_rows(), 4, "open among the files of the branch");
    for pressed in ['-', '='] {
        update(&mut m, key(KeyCode::Char(pressed)));
    }
    update(&mut m, key(KeyCode::Esc));
    m.show_tab(ChangesTab::Files);
    m.settle();
    assert_eq!(m.change_rows(), 2);

    facts_again(&mut m, Err(failed()));
    facts_again(&mut m, Ok(on_feature(&files)));
    assert_eq!(m.change_rows(), 2, "a read that failed opens none");
}

#[test]
fn the_file_being_read_stays_when_the_files_of_its_branch_are_read_again() {
    let mut m = stacked_branch_fixture();
    let root = crate::fixtures::root(&m);
    update(&mut m, key(KeyCode::Char('3')));
    m.show_tab(ChangesTab::Branches);
    point_at_branch(&mut m, "feature-child");
    update(&mut m, key(KeyCode::Enter));
    update(&mut m, key(KeyCode::Char('0')));
    crate::fixtures::painted(&mut m, (140, 48));

    let refs = m.repo_refs(&root).expect("refs");
    let moved = local_branch("feature-child", "b2");
    let refs = edited_refs(refs, |b| b.local[1] = moved);
    crate::fixtures::set_refs(&mut m, &root, refs);
    let ask = tick(&mut m).into_iter().find_map(|e| match e {
        Effect::ReadRangeChanges { range, tips, .. } => Some((range, tips)),
        _ => None,
    });
    let (range, tips) = ask.expect("asked again");
    let files = vec![modified("src/a.rs"), modified("src/child.rs")];
    let answer = Msg::RangeChanges {
        name: name(WHO),
        range: range.clone(),
        tips,
        result: Ok(crate::fixtures::range_files(range, files)),
    };
    update(&mut m, answer);
    crate::fixtures::painted(&mut m, (140, 48));
    assert!(m.main_focused());
    assert!(matches!(
        m.hover(),
        Some(Hover::Diff(k)) if k.of.range().is_some()
            && k.change.path == Path::new("src/child.rs")
    ));
}
