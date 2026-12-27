use super::*;
use crate::model::{Entry, EntryKind, EntryState, Hosted, RepoKey, Revival};
use crate::paths::AgentDir;
use crate::tenancy::{Keeper, SessionFate};
use std::os::unix::fs::PermissionsExt;

fn shown(w: &World) -> Snapshot {
    snapshot(w.svc()).expect("discovers").0
}

fn entry(w: &World, name: &str) -> Entry {
    let snapshot = shown(w);
    let (_, entry) = snapshot.entry(&session(name)).expect("listed");
    entry.clone()
}

fn is_no_repo(entry: &Entry) -> bool {
    matches!(entry.kind(), EntryKind::NoRepo { .. })
}

fn groups(w: &World) -> Vec<RepoKey> {
    let snapshot = shown(w);
    snapshot.repos().iter().map(|r| r.key().clone()).collect()
}

fn plan_for(w: &World, name: &str) -> Result<AttachPlan> {
    plan(w.svc(), &agent(name), MadeIn::Here(Some(&w.vcs.root)))
}

fn starts_at<D: AgentDir + Clone>(dir: &D) -> Plan
where
    Startable: From<Hosted<D>>,
{
    let at = Hosting::admit(crate::testing::NAME_LIMIT, dir.clone()).startable();
    Plan::Start(Start::Existing(at.expect("admitted")))
}

#[test]
fn an_empty_folder_with_no_session_or_record_is_an_idle_agent_after_every_repo() {
    let w = World::new();
    let folder = w.own_folder("stats");
    w.store.list_repo(&w.vcs.root).expect("lists");
    assert_eq!(
        groups(&w),
        [RepoKey::Root(w.vcs.root.clone()), RepoKey::NoRepo]
    );
    let stats = entry(&w, "stats");
    assert!(is_no_repo(&stats));
    assert_eq!(stats.path(), Some(folder.path()));
    assert_eq!(stats.checkout(), None);
    assert!(matches!(stats.state(), EntryState::Idle(at) if at.cwd() == folder.path()));
}

#[test]
fn a_session_launched_in_the_folder_is_its_agents_with_or_without_a_record() {
    for status in LAUNCHED {
        for recorded in [false, true] {
            let w = World::new();
            let folder = w.own_folder("stats");
            w.add_session("stats", status(Some(folder.path().into())));
            if recorded {
                w.records("stats");
            }
            assert_eq!(groups(&w), [RepoKey::NoRepo]);
            let stats = entry(&w, "stats");
            assert!(is_no_repo(&stats));
            assert!(matches!(
                stats.state(),
                EntryState::Live | EntryState::Exited(Revival::Restart(_))
            ));
        }
    }
}

#[test]
fn a_folder_whose_name_the_host_cant_take_is_listed_and_not_startable() {
    let w = World::new();
    w.own_folder("a-folder-name-over-the-limit");
    let long = entry(&w, "a-folder-name-over-the-limit");
    assert!(matches!(long.state(), EntryState::Unhostable(_)));
}

#[test]
fn a_repo_made_in_a_folder_is_never_listed_and_git_isnt_asked_about_it() {
    let w = World::new();
    let folder = w.own_folder("stats");
    let made = folder.path().join("site");
    let elsewhere = w.vcs.root.path().with_file_name("linked");
    for dir in [&made, &elsewhere] {
        std::fs::create_dir(dir).expect("creates");
    }
    let inside = RepoRoot::new(folder.path().into()).expect("absolute");
    w.vcs.other_repos.lock().expect("lock").extend([
        (folder.path().to_path_buf(), inside.clone()),
        (made.clone(), inside.clone()),
        (elsewhere.clone(), inside.clone()),
    ]);
    for (name, dir) in [
        ("stats", folder.path()),
        ("in-it", &made),
        ("linked", &elsewhere),
    ] {
        let cwd = Some(dir.to_path_buf());
        w.add_session(name, SessionStatus::Live { cwd });
    }
    w.store.list_repo(&inside).expect("lists");

    assert_eq!(
        groups(&w),
        [
            RepoKey::Orphan(session("in-it")),
            RepoKey::Orphan(session("linked")),
            RepoKey::NoRepo
        ]
    );
    assert!(is_no_repo(&entry(&w, "stats")));
    assert!(matches!(
        list_repo(w.svc(), folder.path()),
        Err(Error::NotARepo(_))
    ));
    let asked = w.vcs.asked_of.lock().expect("lock");
    assert!(
        !asked.iter().any(|dir| dir.starts_with(folder.path())),
        "{asked:?}"
    );
}

#[test]
fn a_session_whose_folder_has_gone_is_an_orphan_and_no_repos_of_its_name() {
    for status in LAUNCHED {
        for name in ["stats", "api"] {
            let w = World::new();
            w.store.list_repo(&w.vcs.root).expect("lists");
            let gone = w.layout.own_folder(agent(name));
            w.add_session(name, status(Some(gone.path().into())));
            let orphan = entry(&w, name);
            assert!(
                matches!(orphan.kind(), EntryKind::Orphan { .. }),
                "{orphan:?}"
            );
            assert_eq!(w.host.sessions.lock().expect("lock").len(), 1);
        }
    }
}

/// A checkout with the name of the folder, and where it is.
type Namesake = (&'static str, fn(&World) -> PathBuf);

const NAMESAKES: [Namesake; 2] = [
    ("fix", |w| w.existing_worktree("fix").path().to_path_buf()),
    ("api", |w| w.vcs.root.path().to_path_buf()),
];

#[test]
fn of_a_folder_and_a_checkout_with_one_name_the_one_its_session_was_launched_in_is_shown() {
    for status in LAUNCHED {
        for (name, checkout) in NAMESAKES {
            for in_folder in [true, false] {
                let w = World::new();
                w.store.list_repo(&w.vcs.root).expect("lists");
                let checkout = checkout(&w);
                let folder = w.own_folder(name).path().to_path_buf();
                let (own, other) = if in_folder {
                    (folder, checkout)
                } else {
                    (checkout, folder)
                };
                w.add_session(name, status(Some(own.clone())));
                let (snapshot, warnings) = snapshot(w.svc()).expect("discovers");
                let (_, shown) = snapshot.entry(&session(name)).expect("listed");
                assert_eq!(is_no_repo(shown), in_folder, "{name}");
                assert_eq!(shown.path(), Some(own.as_path()));
                assert!(shown.presence().is_some());
                assert!(
                    matches!(warnings.as_slice(), [Warning::NameClash { hidden, holder, .. }]
                        if *hidden == other && *holder == own),
                    "{warnings:?}"
                );
            }
        }
    }
}

#[test]
fn attaching_by_name_starts_the_agent_in_its_folder_and_makes_no_worktree() {
    let [_, exited] = LAUNCHED;
    for status in [None, Some(exited)] {
        for recorded in [false, true] {
            let w = World::new();
            let folder = w.own_folder("stats");
            if let Some(status) = status {
                w.add_session("stats", status(Some(folder.path().into())));
            }
            if recorded {
                w.records("stats");
            }
            let plan = plan_for(&w, "stats").expect("plans");
            assert_eq!(plan.0, starts_at(&folder));
            assert_eq!(plan.new_worktree(), None);
            execute(w.svc(), plan, None, w.harness()).expect("starts");
            let created = w.host.created.lock().expect("lock");
            assert_eq!(created.len(), 1);
            assert_eq!(created[0].pane.cwd(), folder.path());
            assert_eq!(w.layout.scan_states().expect("scans"), []);
        }
    }
}

#[test]
fn attaching_by_name_joins_the_live_session_in_its_folder() {
    let w = World::new();
    let folder = w.own_folder("stats");
    let cwd = Some(folder.path().to_path_buf());
    w.add_session("stats", SessionStatus::Live { cwd: cwd.clone() });
    let plan = plan_for(&w, "stats").expect("plans");
    assert_eq!(
        plan.0,
        Plan::Attach {
            session: session("stats"),
            presence: Presence::Live,
            cwd,
        }
    );
}

/// The home of `name` by name, which is a folder exactly when discovery shows
/// one under it.
fn home_as_shown(w: &World, name: &str, context: &str) -> Option<Home> {
    let session = find_session(w.svc(), &session(name)).expect("lists");
    let home = find_home(w.svc(), &agent(name), session.as_ref()).expect(context);
    let in_folder = matches!(home, Some(Home::Folder(_)));
    assert_eq!(in_folder, is_no_repo(&entry(w, name)), "{context}");
    home
}

/// A worktree `fix` of the repo `web`.
fn worktree_of_web(w: &World) -> AgentWorktree {
    let web = RepoRoot::new(w.vcs.root.path().with_file_name("web")).expect("absolute");
    let worktree = w.layout.worktree(&web, agent("fix"));
    w.vcs
        .add_worktree(
            &web,
            &worktree,
            &WorktreeStart::DefaultBase(crate::ports::Base::Head),
        )
        .expect("adds");
    let mut others = w.vcs.other_repos.lock().expect("lock");
    others.insert(worktree.path().to_path_buf(), web);
    worktree
}

fn initialise(w: &World, name: &str) {
    let admin = w.vcs.root.path().join(".git/worktrees").join(name);
    std::fs::write(admin.join("locked"), "initializing").expect("writes");
}

/// What may keep the worktree `fix` from being reached by name, and what makes it
/// so.
type Spoiled = (&'static str, fn(&World));

#[test]
fn a_name_is_the_folders_by_name_exactly_when_the_folder_is_shown_under_it() {
    let beside = |w: &World, dir: &str| w.vcs.root.path().with_file_name(dir);
    for (name, checkout) in NAMESAKES {
        for launched in [
            "nowhere", "unknown", "folder", "checkout", "gone", "standing",
        ] {
            for status in LAUNCHED {
                let w = World::new();
                w.store.list_repo(&w.vcs.root).expect("lists");
                let checkout = checkout(&w);
                let folder = w.own_folder(name);
                std::fs::create_dir(beside(&w, "standing")).expect("creates");
                let cwd = match launched {
                    "folder" => Some(folder.path().to_path_buf()),
                    "checkout" => Some(checkout),
                    "unknown" | "nowhere" => None,
                    other => Some(beside(&w, other)),
                };
                if launched != "nowhere" {
                    w.add_session(name, status(cwd));
                }
                let context = format!("{name} launched in {launched}");
                let home = home_as_shown(&w, name, &context);
                let in_folder = matches!(home, Some(Home::Folder(_)));
                assert_eq!(in_folder, launched == "folder", "{context}");
                assert_eq!(home.is_some(), in_folder || name == "fix", "{context}");
            }
        }
    }

    let unusable: [Spoiled; 2] = [
        ("in two repos", |w| {
            worktree_of_web(w);
        }),
        ("being created", |w| initialise(w, "fix")),
    ];
    for (context, spoil) in unusable {
        for status in LAUNCHED {
            let w = World::new();
            w.existing_worktree("fix");
            spoil(&w);
            let folder = w.own_folder("fix");
            w.add_session("fix", status(Some(folder.path().into())));
            let home = home_as_shown(&w, "fix", context);
            assert_eq!(home, Some(Home::Folder(folder)), "{context}");
        }
    }

    let w = World::new();
    w.store.list_repo(&w.vcs.root).expect("lists");
    let junk = w.layout.worktree(&w.vcs.root, agent("fix"));
    std::fs::create_dir_all(junk.path()).expect("creates");
    let git = w.vcs.root.path().join(".git/worktrees");
    std::fs::create_dir_all(&git).expect("creates");
    let link = format!("gitdir: {}\n", git.join("fix").display());
    std::fs::write(junk.path().join(".git"), link).expect("writes");
    let mut not_repos = w.vcs.not_repos.lock().expect("lock");
    not_repos.push(junk.path().to_path_buf());
    drop(not_repos);
    assert_eq!(
        junk.state(),
        WorktreeState::Unlinked(crate::paths::Unlink::RepoReachable)
    );
    let folder = w.own_folder("fix");
    let home = home_as_shown(&w, "fix", "a leftover worktree");
    assert_eq!(home, Some(Home::Folder(folder)));
}

#[test]
fn attaching_by_name_goes_to_the_checkout_its_session_was_launched_in_and_not_the_folder() {
    let [live, exited] = LAUNCHED;
    for (name, checkout) in NAMESAKES {
        let planned = |status: fn(Option<PathBuf>) -> SessionStatus| {
            let w = World::new();
            let checkout = checkout(&w);
            w.own_folder(name);
            w.add_session(name, status(Some(checkout.clone())));
            let worktree = w.layout.worktree(&w.vcs.root, agent(name));
            (plan_for(&w, name).expect("plans").0, checkout, worktree)
        };
        let (plan, checkout, _) = planned(live);
        assert_eq!(
            plan,
            Plan::Attach {
                session: session(name),
                presence: Presence::Live,
                cwd: Some(checkout),
            }
        );
        let (plan, _, worktree) = planned(exited);
        let expected = if name == "fix" {
            starts_at(&worktree)
        } else {
            Plan::Attach {
                session: session(name),
                presence: Presence::Exited,
                cwd: None,
            }
        };
        assert_eq!(plan, expected);
    }
}

#[test]
fn a_name_a_folder_and_a_worktree_both_have_is_the_worktrees_until_a_session_is_launched_in_the_folder()
 {
    let w = World::new();
    let worktree = w.existing_worktree("fix");
    let folder = w.own_folder("fix");
    assert_eq!(plan_for(&w, "fix").expect("plans").0, starts_at(&worktree));
    assert_eq!(
        removable(w.svc(), &session("fix")).expect("the worktree"),
        Removable::Worktree(worktree)
    );
    let cwd = Some(folder.path().to_path_buf());
    w.add_session("fix", SessionStatus::Exited { cwd });
    assert_eq!(plan_for(&w, "fix").expect("plans").0, starts_at(&folder));
    assert_eq!(
        removable(w.svc(), &session("fix")).expect("the folder"),
        Removable::Folder(folder)
    );
}

/// Directories a session of an ordinary agent's name may have been launched in.
const ELSEWHERE: [fn(&World) -> PathBuf; 3] = [
    |w| {
        let standing = w.vcs.root.path().with_file_name("elsewhere");
        std::fs::create_dir(&standing).expect("creates");
        standing
    },
    |w| w.layout.root().join("other/fix"),
    |w| {
        let other = w.layout.root().join("other/fix");
        std::fs::create_dir_all(&other).expect("creates");
        other
    },
];

fn created_in(w: &World) -> Vec<PathBuf> {
    let created = w.host.created.lock().expect("lock");
    created
        .iter()
        .map(|session| session.pane.cwd().to_path_buf())
        .collect()
}

#[test]
fn a_worktree_is_attached_to_in_its_own_directory_wherever_its_session_was_launched() {
    for elsewhere in ELSEWHERE {
        let w = World::new();
        let worktree = w.existing_worktree("fix");
        let cwd = Some(elsewhere(&w));
        w.add_session("fix", SessionStatus::Live { cwd: cwd.clone() });
        let attach = Plan::Attach {
            session: session("fix"),
            presence: Presence::Live,
            cwd: Some(worktree.path().to_path_buf()),
        };
        assert_eq!(plan_for(&w, "fix").expect("plans").0, attach);

        w.host.sessions.lock().expect("lock").clear();
        w.add_session("fix", SessionStatus::Exited { cwd });
        assert_eq!(plan_for(&w, "fix").expect("plans").0, starts_at(&worktree));
    }
}

fn check_out(w: &World, on: &str) -> Result<Launch> {
    checkout_launch(w.svc(), &w.vcs.root, &on_branch(on), None, w.harness())
}

#[test]
fn checking_out_the_branch_of_a_worktree_never_opens_the_folders_agent() {
    for status in LAUNCHED {
        let w = World::new();
        let worktree = w.existing_worktree("fix");
        w.vcs
            .set_head(worktree.path(), Head::Branch(branch("topic")));
        let folder = w.own_folder("fix");
        w.add_session("fix", status(Some(folder.path().into())));
        for refused in [
            check_out(&w, "topic"),
            attach_here(w.svc(), &worktree, w.harness()),
        ] {
            assert!(
                matches!(&refused, Err(Error::InOwnFolder { folder: at, .. }) if *at == folder),
                "{refused:?}"
            );
        }
        assert!(w.host.created.lock().expect("lock").is_empty());

        w.host.sessions.lock().expect("lock").clear();
        check_out(&w, "topic").expect("starts the worktree's");
        let created = w.host.created.lock().expect("lock");
        assert_eq!(created[0].pane.cwd(), worktree.path());
    }
}

#[test]
fn a_checkout_is_opened_whatever_other_checkout_its_session_was_launched_in() {
    for (status, starts) in LAUNCHED.into_iter().zip([0, 1]) {
        for elsewhere in ELSEWHERE {
            let w = World::new();
            w.add_session("topic", status(Some(elsewhere(&w))));
            let topic = w.layout.worktree(&w.vcs.root, agent("topic"));
            let launch = check_out(&w, "topic").expect("makes the worktree");
            assert_eq!(launch.session, session("topic"));
            assert_eq!(topic.state(), WorktreeState::Ready);
            assert_eq!(created_in(&w), vec![topic.path().to_path_buf(); starts]);

            let w = World::new();
            w.add_session("topic", status(Some(elsewhere(&w))));
            let topic = w.existing_worktree("topic");
            let launch = attach_here(w.svc(), &topic, w.harness()).expect("attaches");
            assert_eq!(launch.session, session("topic"));
            assert_eq!(created_in(&w), vec![topic.path().to_path_buf(); starts]);
        }
    }
}

#[test]
fn checking_out_a_branch_whose_name_is_a_folders_session_makes_no_worktree() {
    for status in LAUNCHED {
        let w = World::new();
        let folder = w.own_folder("stats");
        w.add_session("topic", status(Some(folder.path().into())));
        let refused = check_out(&w, "topic");
        assert!(
            matches!(&refused, Err(Error::InOwnFolder { folder: at, .. }) if *at == folder),
            "{refused:?}"
        );
        assert_eq!(w.layout.scan_states().expect("scans"), []);
    }
}

#[test]
fn checking_out_the_branch_of_a_worktree_whose_name_two_repos_have_is_ambiguous() {
    let w = World::new();
    let worktree = w.existing_worktree("fix");
    let on = Head::Branch(branch("topic"));
    w.vcs.set_head(worktree.path(), on);
    worktree_of_web(&w);
    let refused = check_out(&w, "topic");
    assert!(
        matches!(refused, Err(Error::Ambiguous { .. })),
        "{refused:?}"
    );
}

#[test]
fn a_checkout_is_opened_when_the_folder_its_session_was_launched_in_has_gone() {
    let w = World::new();
    let worktree = w.existing_worktree("fix");
    let gone = w.layout.own_folder(agent("fix"));
    let cwd = Some(gone.path().to_path_buf());
    w.add_session("fix", SessionStatus::Exited { cwd });
    attach_here(w.svc(), &worktree, w.harness()).expect("starts");
    assert_eq!(created_in(&w), [worktree.path()]);
}

/// A listed main checkout with a session, and the worktree agent `fix`, which
/// has a record.
fn checkouts_beside() -> World {
    let w = World::new();
    w.store.list_repo(&w.vcs.root).expect("lists");
    let cwd = Some(w.vcs.root.path().to_path_buf());
    w.add_session("api", SessionStatus::Live { cwd });
    w.existing_worktree("fix");
    w.records("fix");
    w
}

/// Every way to reach and list the agents of [`checkouts_beside`], and for whom
/// removing `fix` said what is kept stays.
fn reach_and_remove(w: &World) -> Option<Keeper> {
    assert!(entry(w, "api").is_main());
    assert!(entry(w, "fix").worktree().is_some());
    assert_eq!(plan_for(w, "api").expect("plans").session(), session("api"));
    open_repo(w.svc(), &w.vcs.root, w.harness()).expect("opens");
    attach(w.svc(), &agent("fix"), None, None, w.harness()).expect("attaches");
    let approved = approved_removal(w, "fix");
    let keeper = match approved.plan().deletes() {
        Deletes::Agent {
            session: SessionFate::GoesAlone(keeper),
            ..
        } => Some(keeper.clone()),
        _ => None,
    };
    remove(w.svc(), approved).expect("removes");
    assert_eq!(w.layout.scan().expect("scans"), []);
    keeper
}

#[test]
fn folders_that_cant_be_read_stop_no_checkout_and_keep_what_is_shared() {
    let w = checkouts_beside();
    let stats = w.own_folder("stats");
    let dir = w.layout.own_folders_dir();
    let mode = |mode| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode));
    mode(0o000).expect("changes");
    let refused = || matches!(plan_for(&w, "stats"), Err(Error::Io { .. }));
    assert!(refused(), "it may be a folder's");
    let cwd = Some(stats.path().to_path_buf());
    w.add_session("stats", SessionStatus::Exited { cwd });
    assert!(refused(), "it is a folder's");
    let keeper = reach_and_remove(&w);
    mode(0o755).expect("changes");
    assert!(matches!(keeper, Some(Keeper::Unread(_))), "{keeper:?}");
    assert!(w.store.record(&session("fix")).expect("reads").is_some());
}

fn asked_for_in_the_repo(w: &World, name: &str) -> Result<Plan> {
    plan(w.svc(), &agent(name), MadeIn::Asked(&w.vcs.root)).map(|plan| plan.0)
}

#[test]
fn naming_a_repo_reaches_a_worktree_agent_whatever_is_among_the_folders() {
    let spoils: [Spoiled; 3] = [
        ("a folder of its name", |w| {
            w.own_folder("fix");
        }),
        ("a link", |w| {
            let outside = w.vcs.root.path();
            std::os::unix::fs::symlink(outside, w.layout.own_folders_dir()).expect("links");
        }),
        ("unreadable", |w| {
            let dir = w.layout.own_folders_dir();
            std::fs::create_dir(&dir).expect("creates");
            let none = std::fs::Permissions::from_mode(0o000);
            std::fs::set_permissions(&dir, none).expect("changes");
        }),
    ];
    for (what, spoil) in spoils {
        let w = World::new();
        let worktree = w.existing_worktree("fix");
        spoil(&w);
        let planned = asked_for_in_the_repo(&w, "fix").expect(what);
        let whole = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(w.layout.own_folders_dir(), whole).expect("changes");
        assert_eq!(planned, starts_at(&worktree), "{what}");
    }
}

#[test]
fn naming_a_repo_never_reaches_an_agent_with_no_repo() {
    for status in [None, Some(LAUNCHED[0]), Some(LAUNCHED[1])] {
        let w = World::new();
        let folder = w.own_folder("stats");
        if let Some(status) = status {
            w.add_session("stats", status(Some(folder.path().into())));
        }
        let refused = asked_for_in_the_repo(&w, "stats");
        assert!(
            matches!(&refused, Err(Error::InOwnFolder { folder: at, .. }) if *at == folder),
            "{refused:?}"
        );
    }
}

#[test]
fn naming_a_repo_never_reaches_an_agent_whose_folder_is_gone() {
    for status in LAUNCHED {
        for beside_a_worktree in [false, true] {
            let w = World::new();
            if beside_a_worktree {
                w.existing_worktree("stats");
            }
            let gone = w.layout.own_folder(agent("stats"));
            w.add_session("stats", status(Some(gone.path().into())));
            let refused = asked_for_in_the_repo(&w, "stats");
            assert!(
                matches!(&refused, Err(Error::InOwnFolder { folder: at, .. }) if *at == gone),
                "{refused:?}"
            );
        }
    }
}

#[test]
fn a_file_where_the_folders_would_be_holds_none() {
    let w = checkouts_beside();
    std::fs::write(w.layout.own_folders_dir(), "").expect("writes");
    let (_, warnings) = snapshot(w.svc()).expect("discovers");
    assert!(warnings.is_empty(), "{warnings:?}");
    assert!(
        plan_for(&w, "stats")
            .expect("plans")
            .new_worktree()
            .is_some()
    );
    assert_eq!(reach_and_remove(&w), None);
    assert!(w.store.record(&session("fix")).expect("reads").is_none());
}

#[test]
fn checking_out_a_branch_under_a_folders_name_is_refused_before_a_worktree_is_made() {
    let w = World::new();
    let folder = w.own_folder("stats");
    let refused = checkout(
        w.svc(),
        &w.vcs.root,
        &on_branch("fix"),
        Some(agent("stats")),
        w.harness(),
    );
    assert!(
        matches!(&refused, Err(Error::InOwnFolder { folder: at, .. }) if *at == folder),
        "{refused:?}"
    );
    assert_eq!(w.layout.scan_states().expect("scans"), []);
}

#[test]
fn a_restart_starts_the_agent_in_its_folder_again() {
    let w = World::new();
    let folder = w.own_folder("stats");
    let cwd = Some(folder.path().to_path_buf());
    w.add_session("stats", SessionStatus::Live { cwd });
    w.records("stats");
    let at = entry(&w, "stats").startable().expect("startable");
    let go = plan_restart(w.svc(), at, Asked::ByName)
        .expect("plans")
        .elsewhere()
        .expect("not own")
        .proceed();
    restart(w.svc(), go).expect("restarts");
    let created = w.host.created.lock().expect("lock");
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].pane.cwd(), folder.path());
}

#[test]
fn removing_a_checkouts_agent_leaves_what_is_kept_under_the_name_to_the_folder() {
    let w = World::new();
    w.agent("fix", Doing::Idle);
    w.store.scratch(&session("fix")).expect("makes one");
    let folder = w.own_folder("fix");
    let approved = approved_removal(&w, "fix");
    assert!(matches!(
        approved.plan().deletes(),
        Deletes::Agent { session: SessionFate::GoesAlone(Keeper::Namesake(at)), .. }
            if at == folder.path()
    ));
    remove(w.svc(), approved).expect("removes");
    assert!(folder.path().exists());
    assert!(w.store.record(&session("fix")).expect("reads").is_some());
    assert!(
        w.store
            .existing_scratch(&session("fix"))
            .expect("reads")
            .is_some()
    );
}

fn does(w: &World, name: &str, task: &str) {
    let record = AgentRecord::with_no_repo(w.harness().id().clone(), prompt(task));
    let mut records = w.store.records.lock().expect("lock");
    records.insert(session(name), record);
}

#[test]
fn an_agent_is_called_by_its_task_and_by_its_name_without_a_readable_one() {
    let w = World::new();
    w.own_folder("stats");
    assert_eq!(entry(&w, "stats").called().as_str(), "stats");
    w.records("stats");
    assert_eq!(entry(&w, "stats").called().as_str(), "stats");
    does(&w, "stats", "pull the stats\nand rank them");
    let stats = entry(&w, "stats");
    assert_eq!(stats.called().as_str(), "pull the stats");
    assert_eq!(stats.label(), "pull the stats");
    assert_eq!(stats.name(), &session("stats"));
    w.store.record_fails.store(true, Ordering::SeqCst);
    assert_eq!(entry(&w, "stats").called().as_str(), "stats");
}

#[test]
fn the_task_outlives_every_rewrite_of_the_record() {
    let w = World::new();
    let folder = w.own_folder("fix");
    let task = "pull the stats\nand rank them";
    does(&w, "fix", task);
    let at = Hosting::admit(crate::testing::NAME_LIMIT, folder)
        .startable()
        .expect("admitted");
    let kept = |after: &str| {
        let record = stored(&w);
        assert_eq!(record.task().map(Prompt::as_str), Some(task), "{after}");
        record
    };
    create_fails(&w, true);
    assert!(start_fix(&w, &at, Some("first")).is_err());
    kept("a failed start");
    create_fails(&w, false);
    start_fix(&w, &at, Some("second")).expect("starts");
    let sent = pending_text(&kept("a start")).expect("a prompt");
    assert_eq!(crate::ports::UsersWords::from(&*sent), "second".into());
    assert!(
        sent.starts_with("You are in a folder of your own"),
        "{sent}"
    );
    exec_fix(&w);
    assert!(matches!(kept("a launch").launches(), Launches::Into(_)));
    let mut record = stored(&w);
    record.acknowledge(crate::ports::Seen::at(std::time::SystemTime::now()));
    assert_eq!(record.pending(), None);
    assert_eq!(record.task().map(Prompt::as_str), Some(task));
}

#[test]
fn finding_an_agents_home_by_name_reads_no_record() {
    let w = World::new();
    w.own_folder("stats");
    w.records("stats");
    let home = find_home(w.svc(), &agent("stats"), None).expect("finds");
    assert!(matches!(home, Some(Home::Folder(_))));
    let holder = holder(w.svc(), &session("stats")).expect("finds");
    assert_eq!(holder, None);
    assert_eq!(*w.store.record_reads.lock().expect("lock"), []);
}
