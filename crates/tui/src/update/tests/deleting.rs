use agent_core::branches::{Backing, Unpushed};
use agent_core::ops::{DeletedBranches, ListedBranches};
use agent_core::testing::World;

use super::*;
use crate::cause::Cause;
use crate::fixtures::{branches_in, main_checkout_on_a_feature_branch, planned_removal};
use crate::marks::Mark;
use crate::worker::{BranchesListed, Gone, Outcome};

const FOUND: [(&str, Backing); 3] = [
    ("a", Backing::RemoteGone),
    ("b", Backing::Merged),
    ("c", Backing::Unpushed(Unpushed::Never)),
];

fn listed(world: &World) -> ListedBranches {
    ListedBranches {
        choices: Some(branches_in(world, FOUND)),
        warning: None,
    }
}

fn press(m: &mut Model, c: char) -> Vec<Effect> {
    update(m, key(KeyCode::Char(c)))
}

fn said(m: &Model) -> &str {
    m.status.as_ref().map_or("", |s| &s.text)
}

fn answer(
    m: &mut Model,
    effects: Vec<Effect>,
    found: Result<ListedBranches, Cause>,
) -> Vec<Effect> {
    let job = effects.into_iter().find_map(|effect| match effect {
        Effect::Job(Job::ListBranches(asked)) => Some(asked),
        _ => None,
    });
    let asked = job.expect("branches are listed");
    let listed = BranchesListed {
        ticket: asked.ticket,
        removal: asked.removal,
        result: found,
    };
    update(m, Msg::BranchesListed(listed))
}

fn in_main(world: &World) -> Model {
    let cwd = Some(world.vcs.root.path().to_path_buf());
    world.add_session("api", agent_core::sessions::SessionStatus::Live { cwd });
    let mut m = main_checkout_on_a_feature_branch();
    m.set_cursor(Cursor::Entry(name("api")));
    m
}

fn remove(m: &mut Model, world: &World, agent: &str) -> Vec<Effect> {
    let effects = press(m, 'D');
    let [Effect::Job(Job::PlanRemoval { ticket, .. })] = effects.as_slice() else {
        panic!("a removal is planned");
    };
    let (ticket, result) = (*ticket, Ok(planned_removal(world, agent)));
    update(m, Msg::RemovalPlanned { ticket, result })
}

fn in_branches(m: &mut Model) -> Vec<Effect> {
    m.panel = Panel::Changes;
    m.show_tab(ChangesTab::Branches);
    press(m, 'X')
}

fn deleted_of(world: &World, effects: Vec<Effect>) -> Vec<String> {
    for effect in effects {
        match effect {
            Effect::Job(Job::DeleteBranches(go) | Job::Remove(_, Some(go))) => {
                agent_core::ops::delete_selected(world.svc(), go);
            }
            _ => panic!("only what was selected is deleted"),
        }
    }
    let deleted = world.vcs.deleted.lock().expect("lock");
    deleted.iter().map(ToString::to_string).collect()
}

#[test]
fn those_gone_from_the_remote_or_merged_are_selected_at_first_and_only_selected_ones_are_deleted() {
    for (keys, goes) in [
        ("y", &["a", "b"][..]),
        ("jj Y", &["a", "b", "c"]),
        ("jj yY", &["a", "b", "c"]),
        ("a Y", &["b", "c"]),
        ("aa y", &["a"]),
    ] {
        for beside in [false, true] {
            let world = World::new();
            let mut m = in_main(&world);
            let effects = if beside {
                remove(&mut m, &world, "api")
            } else {
                in_branches(&mut m)
            };
            answer(&mut m, effects, Ok(listed(&world)));
            let mut effects = Vec::new();
            for c in keys.chars() {
                effects = press(&mut m, c);
            }
            assert_eq!(deleted_of(&world, effects), goes, "{keys} {beside}");
        }
    }
}

#[test]
fn with_none_selected_a_removal_only_removes_and_the_list_alone_does_nothing() {
    let world = World::new();
    let mut m = in_main(&world);
    let effects = remove(&mut m, &world, "api");
    answer(&mut m, effects, Ok(listed(&world)));
    press(&mut m, 'a');
    press(&mut m, 'a');
    let effects = press(&mut m, 'y');
    assert!(matches!(effects.as_slice(), [Effect::Job(Job::Remove(..))]));
    assert_eq!(deleted_of(&world, effects), Vec::<String>::new());

    let mut m = in_main(&world);
    let effects = in_branches(&mut m);
    answer(&mut m, effects, Ok(listed(&world)));
    press(&mut m, 'a');
    press(&mut m, 'a');
    assert!(press(&mut m, 'y').is_empty());
    assert!(matches!(m.overlay, Overlay::Confirm(Confirm::Branches(_))));
}

#[test]
fn no_branches_or_a_failed_list_leaves_the_removal_as_it_was_and_x_says_which() {
    let none = |warning: Option<&str>| ListedBranches {
        choices: None,
        warning: warning.map(str::to_string),
    };
    let failed = || Err(Cause::message("git broke".into()));
    let offline = || Ok(none(Some("couldn't ask origin")));
    for (found, again, warned, listed) in [
        (Ok(none(None)), Ok(none(None)), "", true),
        (failed(), failed(), "git broke", false),
        (offline(), offline(), "couldn't ask origin", true),
    ] {
        let world = World::new();
        let mut m = in_main(&world);
        let effects = remove(&mut m, &world, "api");
        answer(&mut m, effects, found);
        assert!(matches!(m.overlay, Overlay::Confirm(Confirm::Remove(_))));
        assert_eq!(said(&m), warned);

        let mut m = in_main(&world);
        let effects = in_branches(&mut m);
        answer(&mut m, effects, again);
        let says_none = matches!(m.overlay, Overlay::Confirm(Confirm::NoBranches));
        assert_eq!(says_none, listed);
        assert_eq!(said(&m), warned);
        press(&mut m, 'j');
        let stays = matches!(m.overlay, Overlay::Confirm(Confirm::NoBranches));
        assert_eq!(stays, listed);
        update(&mut m, key(KeyCode::Esc));
        assert!(matches!(m.overlay, Overlay::None));
    }
}

#[test]
fn the_box_says_branches_are_being_deleted_until_they_are() {
    for hidden in [false, true] {
        let world = World::new();
        let mut m = in_main(&world);
        let effects = in_branches(&mut m);
        answer(&mut m, effects, Ok(listed(&world)));
        assert_eq!(press(&mut m, 'y').len(), 1);
        assert!(matches!(m.overlay, Overlay::Deleting));
        assert!(press(&mut m, 'y').is_empty());
        assert!(matches!(m.overlay, Overlay::Deleting));

        update(&mut m, key(KeyCode::Esc));
        assert!(matches!(m.overlay, Overlay::None));
        assert!(press(&mut m, 'X').is_empty(), "nothing is listed meanwhile");
        assert!(matches!(m.overlay, Overlay::Deleting));
        if hidden {
            update(&mut m, key(KeyCode::Esc));
            press(&mut m, '?');
        }

        let deleted = DeletedBranches {
            count: std::num::NonZeroUsize::new(2),
            warnings: Vec::new(),
        };
        update(&mut m, Msg::Done(Ok(Outcome::BranchesDeleted(deleted))));
        assert_eq!(matches!(m.overlay, Overlay::Help(_)), hidden);
        if hidden {
            update(&mut m, key(KeyCode::Esc));
        }
        assert!(matches!(m.overlay, Overlay::None));
        assert_eq!(said(&m), "deleted 2 branches");
        assert_eq!(press(&mut m, 'X').len(), 1);
    }
}

#[test]
fn branches_are_listed_when_origin_couldnt_be_asked_and_the_status_says_why() {
    let world = World::new();
    let mut m = in_main(&world);
    let effects = in_branches(&mut m);
    let mut found = listed(&world);
    found.warning = Some("couldn't ask origin".into());
    answer(&mut m, effects, Ok(found));
    assert!(matches!(m.overlay, Overlay::Confirm(Confirm::Branches(_))));
    assert_eq!(said(&m), "couldn't ask origin");
}

#[test]
fn an_agent_in_a_worktree_is_removed_without_listing_branches() {
    let world = World::new();
    let mut m = in_main(&world);
    m.set_cursor(Cursor::Entry(name("auth")));
    world.agent("auth", agent_core::testing::Doing::Idle);
    assert!(remove(&mut m, &world, "auth").is_empty());
    assert!(matches!(m.overlay, Overlay::Confirm(Confirm::Remove(_))));
}

#[test]
fn one_line_says_how_many_went_and_what_stayed() {
    let kept = "kept b, changed since";
    for (count, kept, removed, deleted) in [
        (2, None, "removed api and 2 branches", "deleted 2 branches"),
        (
            1,
            Some(kept),
            "removed api and 1 branch, but kept b, changed since",
            "deleted 1 branch, but kept b, changed since",
        ),
        (
            0,
            Some(kept),
            "removed api, but kept b, changed since",
            kept,
        ),
    ] {
        let branches = std::num::NonZeroUsize::new(count);
        let mut m = main_checkout_on_a_feature_branch();
        let called = m.called(&name("api"));
        let begun = m.in_flight.remove(name("api"), called, Mark::Unmarked);
        begun.expect("idle");
        let gone = Gone {
            background: agent_core::ops::BackgroundFate::NoneFound,
            branches,
            warnings: kept.map(|k| Cause::message(k.into())).into_iter().collect(),
        };
        let (name, result) = (name("api"), Ok(gone));
        update(&mut m, Msg::Removed { name, result });
        assert_eq!(said(&m), removed);
        let outcome = Outcome::BranchesDeleted(DeletedBranches {
            count: branches,
            warnings: kept.map(str::to_string).into_iter().collect(),
        });
        update(&mut m, Msg::Done(Ok(outcome)));
        assert_eq!(said(&m), deleted);
    }
}
