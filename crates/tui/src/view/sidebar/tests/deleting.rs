use super::*;
use agent_core::branches::{Backing, Unpushed};

use crate::model::{BranchesAsk, Confirm, Proposal};

const LONG: &str =
    "feat/a-branch-whose-name-is-much-longer-than-any-box-on-a-small-screen-has-room-for-at-all";

const STATES: [(Backing, &str); 6] = [
    (Backing::RemoteGone, "remote gone"),
    (Backing::Merged, "merged"),
    (Backing::New, "new"),
    (Backing::Unpushed(Unpushed::Never), "never pushed"),
    (
        Backing::Unpushed(Unpushed::Commits(NonZeroUsize::MIN)),
        "1 unpushed",
    ),
    (Backing::Pushed, "pushed"),
];

type Listing = (fn(usize) -> Overlay, &'static [&'static str]);

fn listed(world: &agent_core::testing::World, n: usize, removal: Option<Proposal>) -> Overlay {
    let mut names: Vec<String> = (1..n).map(|n| format!("fix/number-{n}")).collect();
    names.push(LONG.into());
    let states = (0..n).map(|at| STATES[at * STATES.len() / n].0);
    let found = names.iter().map(String::as_str).zip(states);
    let branches = crate::fixtures::branches_in(world, found);
    Overlay::Confirm(Confirm::Branches(Box::new(BranchesAsk {
        removal,
        branches,
        at: 0,
    })))
}

pub(super) fn alone(n: usize) -> Overlay {
    listed(&agent_core::testing::World::new(), n, None)
}

pub(super) fn beside_a_removal(n: usize) -> Overlay {
    let world = agent_core::testing::World::new();
    let cwd = Some(world.vcs.root.path().to_path_buf());
    world.add_session("api", agent_core::sessions::SessionStatus::Live { cwd });
    let removal = crate::fixtures::planned_removal(&world, "api").into();
    listed(&world, n, Some(removal))
}

#[test]
fn sixty_branches_scroll_under_a_box_that_keeps_its_width_states_and_keys_at_every_size() {
    let boxes: [Listing; 2] = [
        (alone, &["Delete branches", "y delete 20  space select"]),
        (
            beside_a_removal,
            &[
                "Remove api",
                "Deletes the session. No files are touched.",
                "Also deletes the selected branches:",
                "y remove and 20 branches  d kill only  space select",
            ],
        ),
    ];
    for size in SIZES {
        for (overlay, own) in &boxes {
            let mut m = crate::fixtures::main_checkout_on_a_feature_branch();
            m.overlay = overlay(60);
            let (mut widths, mut columns) = (HashSet::new(), HashSet::new());
            for at in 1..=60 {
                let screen = screen(&render(&mut m, size)).join("\n");
                let context = format!("{size:?} at {at}");
                let on = match at {
                    60 => "▌[ ] feat/a-branch".to_string(),
                    1..=20 => format!("▌[x] fix/number-{at} "),
                    _ => format!("▌[ ] fix/number-{at} "),
                };
                let state = STATES[(at - 1) / 10].1;
                let row = screen.lines().find_map(|row| row.split_once(&on));
                let column = row.and_then(|(_, rest)| {
                    let (name, _) = rest.split_once(state)?;
                    Some((on.clone() + name).width())
                });
                columns.insert(column.expect("its state"));
                let count = format!("{at} of 60");
                let always = [&on, &count, "a all  n/Esc cancel"];
                assert_says(&screen, &always, &context);
                assert_says(&screen, own, &context);
                let top = screen.lines().find(|row| row.contains(own[0]));
                widths.extend(top.map(|row| row.matches('─').count()));
                let down = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
                crate::update::update(&mut m, crate::worker::Msg::Key(down));
            }
            assert_eq!((widths.len(), columns.len()), (1, 1), "{size:?}");
        }
    }
}

#[test]
fn the_box_says_when_there_are_none_and_how_many_are_being_deleted() {
    let mut m = crate::fixtures::main_checkout_on_a_feature_branch();
    for size in SIZES {
        m.overlay = Overlay::Confirm(Confirm::NoBranches);
        let none = screen(&render(&mut m, size)).join("\n");
        let says = ["Delete branches", "No branches to delete.", "Esc close"];
        assert_says(&none, &says, &format!("{size:?}"));

        m.deleting = NonZeroUsize::new(10);
        m.overlay = Overlay::Deleting;
        let deleting = screen(&render(&mut m, size)).join("\n");
        let says = ["Delete branches", "deleting 10 branches…", "Esc hide"];
        assert_says(&deleting, &says, &format!("{size:?}"));
    }
}
