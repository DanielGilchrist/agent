use super::*;
use crate::fixtures::{fleet_doing, painted, planned_removal};
use crate::harnesses::Registered;
use crate::in_flight::Underway;
use crate::marks::Mark;
use agent_core::testing::{Doing, World};

const TASK: &str = "pull stats";
const FOLDER: &str = "pull-stats";
const OTHER: &str = "auth-refresh-2";
const REFUSED: &str = "pull stats is being removed";
const ACTING: [char; 11] = ['M', 'd', 'D', 'r', 's', 'x', 'v', 'i', '\n', 'm', 'H'];

/// `FOLDER`, which was started to do `TASK`, is selected beside others.
fn selected() -> Model {
    let mut m = fleet_doing(8, &[(FOLDER, Some(TASK))]);
    m.set_cursor(Cursor::Entry(name(FOLDER)));
    m
}

fn press(m: &mut Model, c: char) -> Vec<Effect> {
    let code = match c {
        '\n' => KeyCode::Enter,
        c => KeyCode::Char(c),
    };
    update(m, key(code))
}

fn said(m: &Model) -> Option<&str> {
    m.status.as_ref().map(|status| status.text.as_str())
}

/// Hands the removal of `FOLDER` over.
fn begin(m: &mut Model) {
    let world = World::new();
    world.own_folder(FOLDER);
    m.overlay = Overlay::Confirm(Confirm::Remove(planned_removal(&world, FOLDER).into()));
    let effects = press(m, 'y');
    assert!(matches!(effects.as_slice(), [Effect::Job(Job::Remove(..))]));
    m.status = None;
}

fn failed(m: &mut Model, agent: &str) {
    update(
        m,
        Msg::Removed {
            name: name(agent),
            result: Err(Cause::message("git broke".into())),
        },
    );
}

fn refuses_every_key(m: &mut Model) {
    m.harnesses.register(
        ["claude", "agy"].map(|id| Registered::named(id.parse().expect("id"), id.into())),
    );
    for c in ACTING {
        m.status = None;
        assert!(press(m, c).is_empty(), "{c:?}");
        assert!(matches!(m.overlay, Overlay::None), "{c:?}");
        assert_eq!(said(m), Some(REFUSED), "{c:?}");
    }
}

#[test]
fn an_agent_being_removed_reads_so_and_takes_no_key_that_acts_on_it() {
    let mut m = selected();
    crate::fixtures::connect(&mut m, FOLDER, Mode::Nav);
    begin(&mut m);
    assert!(matches!(m.pane, Pane::Empty));
    let shown = painted(&mut m, (200, 50));
    assert!(shown.contains("removing pull stats…"), "{shown}");
    assert_eq!(shown.matches("removing").count(), 2, "{shown}");
    for offer in ["m unpin", "D remove", "d kill", "r restart", "M move"] {
        assert!(!shown.contains(offer), "{offer}: {shown}");
    }
    refuses_every_key(&mut m);
    m.schedule_preview();
    let later = m.clock.after(Duration::from_secs(1));
    tick_at(&mut m, later);
    assert!(matches!(m.pane, Pane::Empty), "nothing attaches to it");
}

#[test]
fn the_cursor_moves_off_an_agent_being_removed_and_back() {
    let mut m = selected();
    m.show_view(crate::model::Tab::Overview);
    m.set_cursor(Cursor::Entry(name(FOLDER)));
    begin(&mut m);
    press(&mut m, 'k');
    assert_ne!(m.selected_entry().map(Entry::name), Some(&name(FOLDER)));
    press(&mut m, 'j');
    assert_eq!(m.selected_entry().map(Entry::name), Some(&name(FOLDER)));
}

#[test]
fn s_on_an_exited_agent_being_removed_doesnt_say_it_isnt_running() {
    let mut m = crate::fixtures::exited_with_no_repo(FOLDER, TASK);
    begin(&mut m);
    press(&mut m, 's');
    assert_eq!(said(&m), Some(REFUSED));
}

#[test]
fn an_agent_that_couldnt_be_removed_is_previewed_and_taken_by_keys_again() {
    let mut m = selected();
    press(&mut m, 'V');
    begin(&mut m);
    m.preview_at = None;
    failed(&mut m, OTHER);
    refuses_every_key(&mut m);
    failed(&mut m, FOLDER);
    assert_eq!(m.mark(&name(FOLDER)), Mark::Marked);
    assert!(m.preview_at.is_some());
    m.unmark([&name(FOLDER)]);
    assert_eq!(press(&mut m, 'm').len(), 1);
    assert!(matches!(
        press(&mut m, 'D').as_slice(),
        [Effect::Job(Job::PlanRemoval { .. })]
    ));
}

#[test]
fn an_agent_listed_again_under_a_name_being_removed_waits_for_the_answer() {
    let mut m = selected();
    begin(&mut m);
    for folders in [&[][..], &[(FOLDER, Some(TASK))]] {
        let listed = fleet_doing(8, folders).snapshot().expect("loaded").clone();
        update(&mut m, Msg::Snapshot(Ok((listed, Vec::new()))));
    }
    m.set_cursor(Cursor::Entry(name(FOLDER)));
    refuses_every_key(&mut m);
    failed(&mut m, FOLDER);
    assert_eq!(press(&mut m, 'm').len(), 1);
}

#[test]
fn restarting_everything_leaves_out_an_agent_being_removed() {
    let mut m = selected();
    begin(&mut m);
    assert!(matches!(
        press(&mut m, 'R').as_slice(),
        [Effect::Job(Job::PlanRestarts { busy, .. })] if *busy == [name(FOLDER)]
    ));
}

#[test]
fn a_marked_agent_being_removed_is_left_out_with_why() {
    let mut m = selected();
    begin(&mut m);
    press(&mut m, 'V');
    for (c, verb) in [('D', "remove"), ('d', "kill"), ('r', "restart")] {
        assert!(press(&mut m, c).is_empty());
        let wanted = format!("can't {verb} pull stats: being removed");
        assert_eq!(said(&m), Some(wanted.as_str()));
    }
}

#[test]
fn a_removal_and_a_restart_at_once_are_each_refused_until_their_own_answer() {
    let mut m = selected();
    begin(&mut m);
    let restart = crate::fixtures::restart_approval(&World::new(), OTHER, Doing::Idle).proceed();
    assert_eq!(
        crate::update::restart::begin(&mut m, vec![restart]).len(),
        1
    );
    let restarting = "restarting auth-refresh-2…";
    assert_eq!(
        m.shown_status().map(|(text, _)| text).as_deref(),
        Some(restarting)
    );
    assert_eq!(
        m.in_flight.finishing(&m).as_deref(),
        Some("finishing restart of auth-refresh-2… · finishing removal of pull stats…")
    );
    failed(&mut m, OTHER);
    m.set_cursor(Cursor::Entry(name(OTHER)));
    press(&mut m, 'm');
    m.status = None;
    press(&mut m, 'D');
    assert_eq!(said(&m), Some("auth-refresh-2 is restarting"));
    failed(&mut m, FOLDER);
    m.status = None;
    press(&mut m, 'D');
    assert_eq!(said(&m), Some("auth-refresh-2 is restarting"));
    m.set_cursor(Cursor::Entry(name(FOLDER)));
    assert_eq!(press(&mut m, 'D').len(), 1);
}

#[test]
fn an_agent_being_removed_isnt_restarted_or_removed_again_by_what_was_approved_before() {
    let mut m = selected();
    begin(&mut m);
    let world = World::new();
    let restart = crate::fixtures::restart_approval(&world, FOLDER, Doing::Idle).proceed();
    assert!(crate::update::restart::begin(&mut m, vec![restart]).is_empty());
    let world = World::new();
    world.own_folder(FOLDER);
    m.overlay = Overlay::Confirm(Confirm::Remove(planned_removal(&world, FOLDER).into()));
    assert!(press(&mut m, 'y').is_empty());
    assert_eq!(said(&m), Some(REFUSED));
}

#[test]
fn quitting_says_which_removals_it_waits_for() {
    let mut m = selected();
    begin(&mut m);
    assert!(matches!(press(&mut m, 'q').as_slice(), [Effect::Quit]));
    let finishing = |m: &Model| m.in_flight.finishing(m);
    let one = "finishing removal of pull stats…";
    assert_eq!(finishing(&m).as_deref(), Some(one));
    let other = m.called(&name(OTHER));
    m.in_flight
        .remove(name(OTHER), other, Mark::Unmarked)
        .expect("idle");
    assert_eq!(finishing(&m).as_deref(), Some("finishing 2 removals…"));
}

#[test]
fn an_agent_that_was_removed_isnt_attached_to_while_it_is_still_listed() {
    let mut m = selected();
    begin(&mut m);
    m.preview_at = None;
    let gone = Gone {
        background: BackgroundFate::NoneFound,
        branches: None,
        warnings: Vec::new(),
    };
    let name = name(FOLDER);
    let result = Ok(gone);
    update(&mut m, Msg::Removed { name, result });
    let later = m.clock.after(crate::model::PREVIEW_DEBOUNCE * 2);
    let effects = tick_at(&mut m, later);
    let looks = |e: &Effect| matches!(e, Effect::CheckElsewhere(_));
    assert!(!effects.iter().any(looks));
    assert!(matches!(m.pane, Pane::Empty));
    assert_eq!(said(&m), Some("removed pull stats"));
}

fn refused_by_the_form(m: &mut Model, agent: &str, underway: Underway, says: &str) {
    assert_eq!(derived(m).check, NameCheck::Busy(name(agent), underway));
    let shown = painted(m, (200, 50));
    assert!(shown.contains(says), "{shown}");
    assert!(update(m, key(KeyCode::Enter)).is_empty());
    assert!(matches!(form(m).phase, Phase::Editing));
}

fn fill(m: &mut Model, agent: &str) {
    open_form(m);
    type_text(m, "rerun ci");
    update(m, key(KeyCode::Tab));
    type_text(m, agent);
}

#[test]
fn the_form_refuses_the_name_of_an_agent_that_is_removed_restarted_or_moved() {
    let mut m = selected();
    begin(&mut m);
    m.in_flight.restart(name(OTHER)).expect("idle");
    let moving = crate::moving::Moving {
        from: name("payroll-fix-3"),
        to: name("payroll"),
        called: m.called(&name("payroll-fix-3")),
        ticket: m.ticket(),
    };
    m.in_flight.start_move(moving).expect("idle");
    for (agent, underway, says) in [
        (FOLDER, Underway::Removing, REFUSED),
        (OTHER, Underway::Restarting, "auth-refresh-2 is restarting"),
        ("payroll", Underway::Moving, "payroll is moving"),
    ] {
        fill(&mut m, agent);
        refused_by_the_form(&mut m, agent, underway, says);
        update(&mut m, key(KeyCode::Esc));
    }
    fill(&mut m, "Payroll");
    refused_by_the_form(&mut m, "payroll", Underway::Moving, "payroll is moving");
    update(&mut m, key(KeyCode::Esc));
    open_form(&mut m);
    type_text(&mut m, "payroll");
    assert_eq!(derived(&m).name, "payroll-2", "a suggestion is never busy");
}

#[test]
fn the_checkout_form_refuses_a_branch_whose_agent_is_busy_under_any_name() {
    let observation = Observation {
        repos: vec![(
            root("/src/api"),
            RepoWorktrees {
                main: crate::fixtures::wt("/src/api"),
                linked: vec![crate::fixtures::on_branch("/w/api/fix", "feature/x")],
            },
        )],
        ..Observation::default()
    };
    let layout = Layout::new("/w".into()).expect("absolute");
    let limit = agent_core::testing::NAME_LIMIT;
    let listed = assemble(&observation, &layout, &[], limit).0;
    let mut m = crate::fixtures::model("/src/api");
    update(&mut m, Msg::Snapshot(Ok((listed, Vec::new()))));
    m.in_flight.restart(name("fix")).expect("idle");
    let says = "fix is restarting";
    update(&mut m, key(KeyCode::Char('c')));
    type_text(&mut m, "feature/x");
    refused_by_the_form(&mut m, "fix", Underway::Restarting, says);
    update(&mut m, key(KeyCode::Esc));

    update(&mut m, key(KeyCode::Char('c')));
    let link = "https://github.com/acme/api/pull/9";
    update(&mut m, Msg::Paste(link.into()));
    let Some((_, ticket)) = branch_lookup(&tick(&mut m)) else {
        panic!("GitHub is asked for the branch");
    };
    assert!(matches!(derived(&m).check, NameCheck::Free(_)));
    let result = Ok(own_head("feature/x"));
    update(&mut m, Msg::PullRequestBranch { ticket, result });
    refused_by_the_form(&mut m, "fix", Underway::Restarting, says);
}

#[test]
fn an_answer_nothing_waits_on_says_nothing() {
    let mut m = selected();
    failed(&mut m, FOLDER);
    let finish = crate::model::Finish::Failed(Cause::message("still running".into()));
    let name = name(FOLDER);
    update(&mut m, Msg::Restarted { name, finish });
    assert_eq!(said(&m), None);
}
