//! Removing an agent with no repo.

use std::os::unix::fs::PermissionsExt;

use super::*;
use crate::contents::{Gap, Held, Place, Tally, Work};
use crate::ops::removal::remove_within;
use crate::ports::SurvivorState;
use crate::sessions::{Identity, LaunchId};
use crate::tenancy::{Keeper, SessionFate};
use crate::testing::{Lurking, Step, Stopping};

/// What happens to an agent while its box is open.
type Change = fn(&Stats);
type Status = fn(Option<PathBuf>) -> SessionStatus;

/// The agent `stats` in its own empty folder, with a conversation, an
/// activity, a scratch directory on disk and a pin.
struct Stats {
    w: World,
    folder: OwnFolder,
    scratch: PathBuf,
    scratches: tempfile::TempDir,
}

impl Stats {
    fn new() -> Self {
        let w = World::new();
        let folder = w.own_folder("stats");
        w.converses("stats");
        w.store.activities.lock().expect("lock").insert(
            name(),
            Activity::next(
                None,
                Reported::main(MainEvent::Prompted(Input::User("go".into()))),
                SystemTime::UNIX_EPOCH,
            ),
        );
        let dir = tempfile::tempdir().expect("a temp dir");
        *w.store.scratches_in.lock().expect("lock") = Some(dir.path().to_path_buf());
        w.store.scratch(&name()).expect("makes one");
        let scratch = dir.path().join("stats");
        std::fs::create_dir(&scratch).expect("creates");
        pin_in(&w, "stats");
        Self {
            w,
            folder,
            scratch,
            scratches: dir,
        }
    }

    fn with(status: Status) -> Self {
        let stats = Self::new();
        stats.session(status);
        stats
    }

    fn session(&self, status: Status) {
        self.w.host.sessions.lock().expect("lock").clear();
        let cwd = Some(self.folder.path().to_path_buf());
        self.w.add_session("stats", status(cwd));
    }

    fn write(&self, inside: &str) {
        put(&self.folder.path().join(inside));
    }

    fn nested(&self, inside: &str, work: Option<Work>) {
        self.w.nested(self.folder.path().join(inside), work);
    }

    fn said(&self) -> Vec<String> {
        let hazards = self.plan().hazards();
        hazards.iter().map(ToString::to_string).collect()
    }

    fn plan(&self) -> RemovalPlan {
        plan_removal(self.w.svc(), Removable::Folder(self.folder.clone()))
            .expect("plans")
            .elsewhere()
            .expect("not own")
    }

    fn agreed(&self) -> Approved {
        match self.plan().approve() {
            Ok(approved) => approved,
            Err(hazardous) => hazardous.force(),
        }
    }

    fn discarded(&self) -> Approved {
        self.plan().discard()
    }

    fn remove(&self, approved: Approved) -> Result<Removed> {
        remove_within(self.w.svc(), approved, NOW)
    }

    /// Whether its record, activity, scratch directory and pin are there.
    fn kept(&self) -> [bool; 4] {
        let store = &self.w.store;
        [
            store.records.lock().expect("lock").contains_key(&name()),
            store.activities.lock().expect("lock").contains_key(&name()),
            store.existing_scratch(&name()).expect("reads").is_some(),
            pins(&self.w).contains(&name()),
        ]
    }

    /// So that the temp directories can be deleted.
    fn unlock(&self) {
        let mut chmod = std::process::Command::new("chmod");
        chmod.args(["-R", "u+rwx"]);
        chmod.args([self.w.layout.root(), self.scratches.path()]);
        assert!(chmod.status().expect("runs").success());
    }

    fn sessions(&self) -> usize {
        self.w.host.sessions.lock().expect("lock").len()
    }

    fn trashed(&self) -> usize {
        std::fs::read_dir(self.w.layout.trash()).map_or(0, Iterator::count)
    }

    fn assert_untouched(&self, context: &str) {
        assert!(self.folder.path().is_dir(), "{context}");
        assert_eq!(self.kept(), [true; 4], "{context}");
        assert_eq!(self.trashed(), 0, "{context}");
    }

    fn assert_gone(&self, removed: &Removed) {
        assert!(
            matches!(removed, Removed::Folder { folder, warnings, .. }
                if *folder == self.folder && warnings.is_empty()),
            "{removed:?}"
        );
        assert!(!self.folder.path().exists());
        assert_eq!(self.kept(), [false; 4]);
        assert_eq!(self.sessions(), 0);
        assert_eq!(self.trashed(), 1);
    }
}

fn name() -> SessionName {
    session("stats")
}

const CLEAN: Option<Work> = Some(work(0, 0));

const fn work(uncommitted_files: usize, unpushed_commits: usize) -> Work {
    Work {
        uncommitted_files,
        unpushed_commits,
        stashes: 0,
    }
}

fn mode(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("changes");
}

fn put(file: &Path) {
    std::fs::create_dir_all(file.parent().expect("a parent")).expect("creates");
    std::fs::write(file, "four").expect("writes");
}

fn changed(refused: &Result<Removed>) -> bool {
    matches!(refused, Err(Error::Changed(_)))
}

#[test]
fn removing_the_agent_takes_its_folder_session_and_all_that_is_kept_under_its_name() {
    let [live, exited] = LAUNCHED;
    let kill = Step::Kill(name());
    let delete = Step::Delete(name());
    for (status, steps) in [
        (Some(live), vec![kill, delete.clone()]),
        (Some(exited), vec![delete]),
        (None, vec![]),
    ] {
        for files in [false, true] {
            let stats = Stats::new();
            if let Some(status) = status {
                stats.session(status);
            }
            if files {
                stats.write("data/a.csv");
            }
            let removed = stats.remove(stats.agreed()).expect("removes");
            stats.assert_gone(&removed);
            assert_eq!(stats.w.journal().steps(), steps);
        }
    }
}

#[test]
fn one_that_was_never_recorded_is_removed_and_one_whose_record_cant_be_read_is_refused_untouched() {
    let stats = Stats::new();
    stats.w.store.records.lock().expect("lock").clear();
    let removed = stats.remove(stats.agreed()).expect("removes");
    stats.assert_gone(&removed);

    let stats = Stats::new();
    stats.w.store.record_fails.store(true, Ordering::SeqCst);
    let planned = plan_removal(stats.w.svc(), Removable::Folder(stats.folder.clone()));
    assert!(matches!(planned, Err(Error::Store(_))), "{planned:?}");
    stats.assert_untouched("a damaged record");
}

#[test]
fn only_files_make_it_lose_work_and_the_box_is_told_what_is_there() {
    let stats = Stats::new();
    assert_eq!(stats.plan().hazards(), []);
    std::fs::create_dir(stats.folder.path().join("empty")).expect("creates");
    assert_eq!(stats.plan().hazards(), []);
    stats.write("b/deep/two");
    stats.write("a");
    let plan = stats.plan();
    let Deletes::Folder { session, contents } = plan.deletes() else {
        panic!("{plan:?}");
    };
    assert_eq!(*session, SessionFate::Goes);
    let Held::Files { tally, top } = contents.folder() else {
        panic!("{contents:?}");
    };
    assert_eq!(tally.count().to_string(), "2 files");
    assert_eq!(tally.size().as_deref(), Some("8 bytes"));
    assert_eq!(top.iter().collect::<Vec<_>>(), ["a", "b", "empty"]);
    assert_eq!(stats.said(), ["2 files (8 bytes) in its folder"]);
    assert!(plan.approve().is_err(), "it has to be forced");
}

#[test]
fn files_in_the_scratch_directory_count_apart_from_what_the_harness_put_there() {
    let stats = Stats::new();
    put(&stats.scratch.join("harness/task/output"));
    assert_eq!(stats.plan().hazards(), []);
    put(&stats.scratch.join("notes.md"));
    let hazards = stats.plan().hazards();
    assert!(
        matches!(
            hazards.as_slice(),
            [Hazard::Files { tally: Tally::Exact { files, .. }, place: Place::Scratch }]
                if files.get() == 1
        ),
        "{hazards:?}"
    );
}

#[test]
fn a_scratch_directory_that_stays_isnt_counted_as_lost() {
    let stats = Stats::new();
    put(&stats.scratch.join("notes.md"));
    stats.w.existing_worktree("stats");
    let plan = stats.plan();
    assert!(matches!(
        plan.deletes(),
        Deletes::Folder {
            session: SessionFate::GoesAlone(Keeper::Namesake(_)),
            ..
        }
    ));
    assert_eq!(plan.hazards(), []);
}

#[test]
fn a_repo_inside_is_named_with_the_work_no_remote_has_and_one_with_none_isnt() {
    let stats = Stats::new();
    stats.nested("site", Some(work(2, 3)));
    stats.nested("clean", CLEAN);
    stats.nested("deep/broken", None);
    stats.w.nested(stats.scratch.join("try"), Some(work(1, 0)));
    assert_eq!(
        stats.said(),
        [
            "deep/broken can't be checked for unpushed work",
            "site has 2 uncommitted files and 3 unpushed commits",
            "scratch/try has 1 uncommitted file",
        ]
    );
    let plan = stats.plan();
    let Deletes::Folder { contents, .. } = plan.deletes() else {
        panic!("{plan:?}");
    };
    assert_eq!(contents.folder(), Held::NoFiles, "what git keeps isn't one");
}

#[test]
fn a_repo_is_asked_about_with_the_scratch_directory_only_when_that_goes() {
    for kept in [false, true] {
        let stats = Stats::new();
        stats.nested("site", CLEAN);
        if kept {
            stats.w.existing_worktree("stats");
        }
        stats.plan();
        let asked = stats.w.vcs.asked_unsaved.lock().expect("lock");
        let deleted: Vec<&Path> = asked.last().expect("asked").deleted().collect();
        let mut expected = vec![stats.folder.path()];
        if !kept {
            expected.push(&stats.scratch);
        }
        assert_eq!(deleted, expected, "kept: {kept}");
    }
}

#[test]
fn nothing_outside_the_folder_is_deleted_through_a_link_in_it_or_in_its_scratch_directory() {
    let stats = Stats::with(LAUNCHED[0]);
    let outside = tempfile::tempdir().expect("a temp dir");
    put(&outside.path().join("mine"));
    let other = stats.w.own_folder("other");
    put(&other.path().join("theirs"));
    for (from, to) in [
        (stats.folder.path(), outside.path()),
        (stats.folder.path(), other.path()),
        (&stats.scratch, outside.path()),
    ] {
        let link = from.join(to.file_name().expect("a name"));
        std::os::unix::fs::symlink(to, link).expect("links");
    }
    let removed = stats.remove(stats.agreed()).expect("removes");
    stats.assert_gone(&removed);
    sweep(&stats.w.layout, &[]).expect("sweeps");
    assert_eq!(stats.trashed(), 0);
    assert!(outside.path().join("mine").exists());
    assert!(other.path().join("theirs").exists());
}

#[test]
fn a_folder_replaced_by_a_link_or_by_another_folder_since_the_plan_is_refused() {
    for agree in [Stats::agreed, Stats::discarded] {
        for linked in [false, true] {
            let stats = Stats::new();
            stats.write("a");
            let agreed = agree(&stats);
            let outside = tempfile::tempdir().expect("a temp dir");
            let moved = outside.path().join("moved");
            std::fs::rename(stats.folder.path(), &moved).expect("moves");
            if linked {
                std::os::unix::fs::symlink(&moved, stats.folder.path()).expect("links");
            } else {
                stats.write("a");
            }
            let refused = stats.remove(agreed);
            assert!(changed(&refused), "{refused:?}");
            assert!(moved.join("a").exists() && stats.folder.path().join("a").exists());
            assert_eq!(stats.kept(), [true; 4]);
        }
    }
}

#[test]
fn nothing_is_removed_from_past_a_link_where_the_folders_are_kept() {
    for agree in [Stats::agreed, Stats::discarded] {
        let stats = Stats::new();
        stats.write("a");
        let agreed = agree(&stats);
        let dir = stats.w.layout.own_folders_dir();
        let outside = tempfile::tempdir().expect("a temp dir");
        let moved = outside.path().join("moved");
        std::fs::rename(&dir, &moved).expect("moves");
        std::os::unix::fs::symlink(&moved, &dir).expect("links");
        let refused = stats.remove(agreed);
        assert!(refused.is_err(), "{refused:?}");
        let planned = plan_removal(stats.w.svc(), Removable::Folder(stats.folder.clone()));
        assert!(matches!(planned, Err(Error::Io { .. })), "{planned:?}");
        let found = removable(stats.w.svc(), &name());
        assert!(matches!(found, Err(Error::Io { .. })), "{found:?}");
        assert!(moved.join("stats/a").exists());
        assert_eq!(stats.kept(), [true; 4]);
    }
}

#[test]
fn an_agent_started_again_since_the_plan_keeps_everything() {
    let [live, exited] = LAUNCHED;
    let started = [
        (None, live),
        (None, exited),
        (Some(exited), live),
        (Some(live), live),
    ];
    let agrees = [Stats::agreed, Stats::discarded];
    for ((shown, now), agree) in started
        .into_iter()
        .flat_map(|sessions| agrees.map(|agree| (sessions, agree)))
    {
        let stats = Stats::new();
        if let Some(status) = shown {
            stats.session(status);
        }
        let agreed = agree(&stats);
        stats.session(now);
        for session in stats.w.host.sessions.lock().expect("lock").iter_mut() {
            session.identity = Identity::Start(LaunchId::new("another"));
        }
        let refused = stats.remove(agreed);
        assert!(changed(&refused), "{refused:?}");
        assert_eq!(stats.w.journal().steps(), []);
        assert_eq!(stats.sessions(), 1);
        stats.assert_untouched("started again");
    }
}

#[test]
fn a_session_running_again_once_it_was_killed_keeps_the_folder() {
    let stats = Stats::with(LAUNCHED[0]);
    let cwd = Some(stats.folder.path().to_path_buf());
    let agreed = stats.agreed();
    *stats.w.host.taken_over.lock().expect("lock") = Some(SessionStatus::Live { cwd });
    let refused = stats.remove(agreed);
    assert!(changed(&refused), "{refused:?}");
    stats.assert_untouched("running again");
}

/// The last look lists the sessions for the agent's own and then for others
/// of its name, and nothing can tell of a start after the first of those.
#[test]
fn an_agent_started_at_any_point_before_the_last_look_keeps_everything() {
    for status in LAUNCHED {
        let started_after = |listings: usize| {
            let stats = Stats::new();
            let agreed = stats.agreed();
            let started = SessionInfo {
                name: name(),
                status: status(Some(stats.folder.path().to_path_buf())),
                identity: Identity::Start(LaunchId::new("another")),
            };
            *stats.w.host.appears.lock().expect("lock") = Some((listings, started));
            let done = stats.remove(agreed);
            let appeared = stats.w.host.appears.lock().expect("lock").is_none();
            (stats, done, appeared)
        };
        let listed = (0..20)
            .find(|&listings| !started_after(listings).2)
            .expect("it stops listing");
        assert!(listed > 2, "{listed}");
        for listings in 0..listed - 1 {
            let (stats, done, _) = started_after(listings);
            assert!(changed(&done), "after {listings}: {done:?}");
            stats.assert_untouched("started meanwhile");
            assert_eq!(stats.sessions(), 1);
        }
    }
}

#[test]
fn more_than_was_shown_refuses_the_removal_whether_or_not_it_was_forced() {
    let more: [(&str, Change); 5] = [
        ("a file", |s| s.write("new")),
        ("a file in place of another", |s| {
            let _ = std::fs::remove_file(s.folder.path().join("a"));
            s.write("new");
        }),
        ("a scratch file", |s| put(&s.scratch.join("new"))),
        ("work in a repo", |s| s.nested("site", Some(work(1, 0)))),
        ("a folder that can't be read", |s| {
            std::fs::create_dir(s.folder.path().join("locked")).expect("creates");
            mode(&s.folder.path().join("locked"), 0o000);
        }),
    ];
    for (what, add) in more {
        for files in [false, true] {
            let stats = Stats::with(LAUNCHED[1]);
            if files {
                stats.write("a");
                stats.nested("site", CLEAN);
            }
            let agreed = stats.agreed();
            add(&stats);
            let refused = stats.remove(agreed);
            assert!(changed(&refused), "{what}, {files}: {refused:?}");
            stats.assert_untouched(what);
            let removed = stats.remove(stats.agreed()).expect("asked again");
            stats.assert_gone(&removed);
            stats.unlock();
        }
    }
}

#[test]
fn less_than_was_shown_or_a_longer_file_is_no_change() {
    let stats = Stats::new();
    stats.write("a");
    stats.write("b");
    let agreed = stats.agreed();
    std::fs::remove_file(stats.folder.path().join("b")).expect("deletes");
    std::fs::write(stats.folder.path().join("a"), "longer").expect("writes");
    let removed = stats.remove(agreed).expect("removes");
    stats.assert_gone(&removed);
}

#[test]
fn a_file_the_agent_writes_as_it_is_stopped_is_seen_before_the_folder_goes() {
    let stats = Stats::with(LAUNCHED[0]);
    let agreed = stats.agreed();
    let file = stats.folder.path().join("report.md");
    *stats.w.host.writes_when_killed.lock().expect("lock") = Some(file.clone());
    let refused = stats.remove(agreed);
    assert!(changed(&refused), "{refused:?}");
    assert!(file.exists());
    stats.assert_untouched("a last file");
}

#[test]
fn a_stop_that_fails_keeps_everything_and_the_agent_can_be_removed_again() {
    let stats = Stats::with(LAUNCHED[0]);
    *stats.w.host.kill_fails.lock().expect("lock") = true;
    let refused = stats.remove(stats.agreed());
    assert!(matches!(refused, Err(Error::Host(_))), "{refused:?}");
    stats.assert_untouched("the session");
    *stats.w.host.kill_fails.lock().expect("lock") = false;
    let removed = stats.remove(stats.agreed()).expect("removes");
    stats.assert_gone(&removed);

    for how in [Stopping::Fails, Stopping::Ignored] {
        for status in LAUNCHED {
            let stats = Stats::with(status);
            let harness = &stats.w.harnesses.0;
            harness.lurk(stats.folder.path(), Lurking::Survivor(SurvivorState::Idle));
            *harness.stop.lock().expect("lock") = how;
            let refused = stats.remove(stats.agreed());
            assert!(
                matches!(refused, Err(Error::Harness(_) | Error::Survives { .. })),
                "{refused:?}"
            );
            stats.assert_untouched("the background session");
            *harness.stop.lock().expect("lock") = Stopping::Works;
            let removed = stats.remove(stats.agreed()).expect("removes");
            stats.assert_gone(&removed);
        }
    }
}

#[test]
fn a_folder_that_cant_be_moved_or_a_session_that_cant_be_held_keeps_the_agent() {
    let stats = Stats::with(LAUNCHED[1]);
    std::fs::write(stats.w.layout.trash(), "in the way").expect("writes");
    let refused = stats.remove(stats.agreed());
    assert!(matches!(refused, Err(Error::Io { .. })), "{refused:?}");
    stats.assert_untouched("no trash");
    std::fs::remove_file(stats.w.layout.trash()).expect("deletes");

    stats.w.host.started_first.store(true, Ordering::SeqCst);
    let refused = stats.remove(stats.agreed());
    assert!(changed(&refused), "{refused:?}");
    stats.assert_untouched("started first");
    let removed = stats.remove(stats.agreed()).expect("removes");
    stats.assert_gone(&removed);
}

#[test]
fn a_cleanup_that_fails_once_the_folder_is_gone_leaves_the_session_listed_to_be_removed() {
    for status in LAUNCHED {
        let stats = Stats::with(status);
        stats.w.store.scratch_fails.store(true, Ordering::SeqCst);
        let removed = stats.remove(stats.agreed()).expect("the folder goes");
        assert!(
            matches!(&removed, Removed::Folder { warnings, .. } if warnings.len() == 1),
            "{removed:?}"
        );
        assert!(!stats.folder.path().exists());
        assert_eq!(stats.sessions(), 1);

        stats.w.store.scratch_fails.store(false, Ordering::SeqCst);
        let left = removable(stats.w.svc(), &name()).expect("still listed");
        assert!(matches!(left, Removable::Session(_)), "{left:?}");
        let approved = approved_removal(&stats.w, "stats");
        remove(stats.w.svc(), approved).expect("removes");
        assert_eq!(stats.kept(), [false; 4]);
        assert_eq!(stats.sessions(), 0);
    }
}

#[test]
fn a_folder_that_went_since_the_box_is_refused_and_its_session_can_still_be_removed() {
    let stats = Stats::with(LAUNCHED[1]);
    let agreed = stats.agreed();
    std::fs::remove_dir(stats.folder.path()).expect("deletes");
    let refused = stats.remove(agreed);
    assert!(changed(&refused), "{refused:?}");
    assert_eq!(stats.kept(), [true; 4]);
    remove(stats.w.svc(), approved_removal(&stats.w, "stats")).expect("removes");
    assert_eq!(stats.kept(), [false; 4]);

    let stats = Stats::new();
    std::fs::remove_dir(stats.folder.path()).expect("deletes");
    let planned = plan_removal(stats.w.svc(), Removable::Folder(stats.folder.clone()));
    assert!(matches!(planned, Err(Error::Changed(_))), "{planned:?}");
}

#[test]
fn what_another_agent_of_the_name_needs_stays_and_so_does_its_session() {
    for launched_in_folder in [false, true] {
        let stats = Stats::new();
        let worktree = stats.w.existing_worktree("stats");
        let at = if launched_in_folder {
            stats.folder.path()
        } else {
            worktree.path()
        };
        let cwd = Some(at.to_path_buf());
        stats.w.add_session("stats", SessionStatus::Live { cwd });
        let removed = stats.remove(stats.agreed()).expect("removes");
        assert!(matches!(removed, Removed::Folder { .. }));
        assert!(!stats.folder.path().exists());
        assert!(worktree.path().exists());
        let others = !launched_in_folder;
        assert_eq!(stats.kept(), [others, others, true, others]);
        assert_eq!(stats.sessions(), usize::from(!launched_in_folder));
        let killed = stats.w.host.killed();
        assert_eq!(killed.len(), usize::from(launched_in_folder));
    }
}

#[test]
fn a_worktree_of_the_name_made_since_the_box_refuses_the_removal() {
    let stats = Stats::new();
    let agreed = stats.agreed();
    stats.w.existing_worktree("stats");
    let refused = stats.remove(agreed);
    assert!(changed(&refused), "{refused:?}");
    stats.assert_untouched("a namesake");
}

#[test]
fn an_agent_removing_itself_is_told_what_is_lost_and_never_kills_its_own_session() {
    let mut stats = Stats::with(LAUNCHED[0]);
    stats.write("a");
    let agreed = stats.agreed();
    stats.w.own = Some(name());
    let planned = plan_removal(stats.w.svc(), Removable::Folder(stats.folder.clone()));
    let Ok(Planned::Own(own)) = planned else {
        panic!("{planned:?}");
    };
    assert_eq!(own.plan().hazards().len(), 1);
    let refused = stats.remove(agreed);
    assert!(matches!(refused, Err(Error::OwnSession(_))), "{refused:?}");
    assert_eq!(stats.w.journal().steps(), []);
    stats.assert_untouched("its own");
}

#[test]
fn discarding_takes_whatever_is_in_the_folder_by_then() {
    for files in [false, true] {
        let stats = Stats::with(LAUNCHED[0]);
        if files {
            stats.write("a");
        }
        let agreed = stats.discarded();
        stats.write("new");
        put(&stats.scratch.join("new"));
        stats.nested("site", None);
        let last = stats.folder.path().join("report.md");
        *stats.w.host.writes_when_killed.lock().expect("lock") = Some(last);
        let removed = stats.remove(agreed).expect("removes");
        stats.assert_gone(&removed);
    }
}

#[test]
fn a_folder_that_cant_be_read_is_a_loss_to_be_agreed_to_and_not_a_failed_plan() {
    let stats = Stats::new();
    stats.write("locked/a");
    put(&stats.scratch.join("locked/a"));
    let locked = [
        stats.folder.path().join("locked"),
        stats.scratch.join("locked"),
    ];
    for dir in &locked {
        mode(dir, 0o000);
    }
    let plan = stats.plan();
    let hazards = plan.hazards();
    assert_eq!(
        hazards,
        [Place::Folder, Place::Scratch].map(|place| Hazard::Unseen(Gap::Unreadable(place)))
    );
    assert_eq!(
        stats.said(),
        [
            "part of its folder couldn't be read",
            "part of its scratch directory couldn't be read",
        ]
    );
    let Deletes::Folder { contents, .. } = plan.deletes() else {
        panic!("{plan:?}");
    };
    assert_eq!(contents.folder(), Held::Unread);
    assert!(plan.approve().is_err(), "it has to be forced");

    let agreed = stats.agreed();
    mode(&locked[1], 0o755);
    let removed = stats.remove(agreed).expect("what was unread was agreed to");
    stats.assert_gone(&removed);
    stats.unlock();
}

/// The last look goes by the fate that was shown, and would otherwise find
/// files in the scratch directory that nobody was told of.
#[test]
fn files_in_a_scratch_directory_that_stays_dont_stop_the_removal() {
    let stats = Stats::new();
    put(&stats.scratch.join("notes.md"));
    stats.w.existing_worktree("stats");
    let removed = stats.remove(stats.agreed()).expect("removes");
    assert!(matches!(removed, Removed::Folder { .. }));
    assert!(stats.scratch.join("notes.md").exists());
}
