//! `M` to a repo the user has.

use super::*;
use crate::fixtures::{fleet_doing, wt};
use crate::model::{Blocked, FormKind, RepoChoice};
use crate::moving::{Enter, To};
use agent_core::ops::Error;
use agent_core::predecessor::Predecessor;

const OLD: &str = "pull-stats";
const TASK: &str = "pull the weekly stats";

fn press(m: &mut Model, code: KeyCode) -> Vec<Effect> {
    update(m, key(code))
}

fn root(path: &str) -> RepoRoot {
    RepoRoot::new(path.into()).expect("absolute")
}

fn selected() -> Model {
    let mut m = fleet_doing(16, &[(OLD, Some(TASK))]);
    m.set_cursor(Cursor::Entry(name(OLD)));
    m
}

fn repos(m: &Model) -> Vec<RepoRoot> {
    crate::model::repo_matches(m.snapshot(), m.catalogue.searched(), "")
}

fn refused(enter: Enter) -> Option<Cause> {
    match enter {
        Enter::Refused(why) => Some(why),
        Enter::Plan { refused, .. } => refused,
        Enter::Continue(_) | Enter::Nothing => None,
    }
}

/// The rows with `typed` in the box, and which is chosen.
fn rows(m: &mut Model, typed: &str) -> (Vec<To>, Option<usize>) {
    m.overlay = Overlay::None;
    press(m, KeyCode::Char('M'));
    type_text(m, typed);
    shown(m)
}

fn shown(m: &Model) -> (Vec<To>, Option<usize>) {
    let Overlay::Move(open) = &m.overlay else {
        panic!("the box is open");
    };
    open.rows(m)
}

fn form(m: &Model) -> &NewAgent {
    match &m.overlay {
        Overlay::New(form) => form,
        _ => panic!("the form is open"),
    }
}

/// Opens the form on the first repo, and gives that.
fn go_on(m: &mut Model) -> RepoRoot {
    let repo = repos(m).swap_remove(0);
    let (found, _) = rows(m, &repo.path().display().to_string());
    assert_eq!(found, [To::Repo(repo.clone())]);
    assert!(press(m, KeyCode::Enter).is_empty());
    repo
}

fn launched(effects: &[Effect]) -> (&Launchable, Ticket) {
    let [Effect::Job(Job::Launch { launch, ticket, .. })] = effects else {
        panic!("one launch: {}", effects.len());
    };
    (launch, *ticket)
}

#[test]
fn repos_that_match_are_listed_after_the_new_one_which_is_chosen_first() {
    let mut m = selected();
    let repo = repos(&m).swap_remove(0);
    let part = &repo.name()[..2].to_string();
    let (found, at) = rows(&mut m, part);
    assert_eq!(found[0], To::NewRepo(format!("/src/{part}").into()));
    assert!(found.contains(&To::Repo(repo.clone())) && at == Some(0));
    for (code, at) in [
        (KeyCode::Up, 0),
        (KeyCode::Down, 1),
        (KeyCode::Down, 2.min(found.len() - 1)),
        (KeyCode::Up, 2.min(found.len() - 1) - 1),
    ] {
        assert!(press(&mut m, code).is_empty());
        assert_eq!(shown(&m).1, Some(at), "{code:?}");
    }
    press(&mut m, KeyCode::Down);
    type_text(&mut m, "x");
    assert_eq!(shown(&m).1, Some(0), "another text starts over");
}

#[test]
fn the_first_match_is_chosen_when_no_new_repo_can_be_made() {
    let mut m = selected();
    let repo = repos(&m).swap_remove(0);
    let exact = To::Repo(repo.clone());
    for typed in [repo.name().to_string(), repo.path().display().to_string()] {
        let (found, at) = rows(&mut m, &typed);
        assert_eq!((&found[0], at), (&exact, Some(0)), "{typed}");
        assert!(!found.iter().any(|row| matches!(row, To::NewRepo(_))));
        assert_eq!(found.iter().filter(|row| **row == exact).count(), 1);
    }
    let nowhere = m.snapshot().expect("loaded").clone();
    let nowhere = nowhere.with_usual_parent(None);
    update(&mut m, Msg::Snapshot(Ok((nowhere, Vec::new()))));
    let (found, at) = rows(&mut m, &repo.name()[..2]);
    assert!(
        at == Some(0) && matches!(found[0], To::Repo(_)),
        "{found:?}"
    );
}

#[test]
fn the_row_chosen_stays_chosen_when_the_repos_change() {
    let mut m = selected();
    let part = repos(&m)[0].name()[..1].to_string();
    rows(&mut m, &part);
    press(&mut m, KeyCode::Down);
    let (found, at) = shown(&m);
    let chosen = found[at.expect("chosen")].clone();
    crate::fixtures::catalogued(&mut m, [root(&format!("/other/{part}"))]);
    let (found, at) = shown(&m);
    assert_eq!(
        (&found[at.expect("chosen")], at),
        (&chosen, Some(2)),
        "{found:?}"
    );
}

#[test]
fn enter_takes_the_row_that_was_highlighted_whatever_is_found_since() {
    let mut m = selected();
    let nowhere = m.snapshot().expect("loaded").clone();
    let nowhere = nowhere.with_usual_parent(None);
    update(&mut m, Msg::Snapshot(Ok((nowhere, Vec::new()))));
    let found = |m: &mut Model, paths: &[&str]| {
        let searched = vec![crate::fixtures::searched(
            "/srv",
            paths.iter().map(|p| root(p)),
        )];
        let warnings = Vec::new();
        update(m, Msg::Catalogue { searched, warnings });
    };
    let highlighted = |m: &Model| {
        let (rows, at) = shown(m);
        at.map(|at| rows[at].clone())
    };
    assert_eq!(rows(&mut m, "zoo"), (Vec::new(), None));
    let zoology = To::Repo(root("/srv/zoology"));
    found(&mut m, &["/srv/zoology"]);
    assert_eq!(highlighted(&m), Some(zoology.clone()), "once it is known");
    for since in [&["/srv/zoo", "/srv/zoology"][..], &["/srv/zoo"]] {
        found(&mut m, since);
        assert_eq!(highlighted(&m), Some(zoology.clone()), "{since:?}");
    }
    press(&mut m, KeyCode::Enter);
    let chosen = m.derive(form(&m)).repo_input.choice();
    assert_eq!(chosen, Some(RepoChoice::Known(root("/srv/zoology"))));

    let new = To::NewRepo("/srv/new".into());
    rows(&mut m, "/srv/new");
    assert_eq!(highlighted(&m), Some(new.clone()));
    found(&mut m, &["/srv/new"]);
    assert_eq!(highlighted(&m), Some(new));
    let effects = press(&mut m, KeyCode::Enter);
    let [Effect::Job(Job::PlanMove { to, .. })] = effects.as_slice() else {
        panic!("checks");
    };
    assert_eq!(to, std::path::Path::new("/srv/new"));
}

#[test]
fn a_task_that_gives_no_name_asks_for_one_once_the_repo_is_right() {
    let mut m = fleet_doing(16, &[(OLD, Some("???"))]);
    m.set_cursor(Cursor::Entry(name(OLD)));
    go_on(&mut m);
    let no_name = Submission::Blocked(Blocked::NoName);
    assert_eq!(m.derive(form(&m)).submission, no_name);
    press(&mut m, KeyCode::BackTab);
    type_text(&mut m, "~bob/x");
    assert_eq!(
        m.derive(form(&m)).submission,
        Submission::Blocked(Blocked::NoRepo)
    );
    update(&mut m, key_with(KeyCode::Char('u'), KeyModifiers::CONTROL));
    assert!(press(&mut m, KeyCode::Enter).is_empty());
    assert_eq!(form(&m).focus, Field::Name);
    let why = form(&m).error.as_ref().map(|why| why.says(&m));
    assert_eq!(why.as_deref(), Some("type a name"));
}

#[test]
fn the_form_has_the_repo_a_name_from_the_task_and_no_prompt() {
    let mut m = selected();
    m.own_session = Some(name(OLD));
    let repo = go_on(&mut m);
    let form = form(&m);
    let from = Predecessor {
        title: agent_core::names::Title::of(&TASK.parse().expect("a prompt")),
        ..crate::fixtures::before(OLD)
    };
    assert_eq!(form.kind, FormKind::Continue { from, made: None });
    assert_eq!((form.task.as_str(), form.name.as_str()), ("", ""));
    let derived = m.derive(form);
    assert_eq!(derived.name, "pull-weekly-stats");
    assert!(matches!(
        derived.submission,
        Submission::Ready(Launchable::Continue { repo: RepoChoice::Known(to), task: None, .. })
            if to == repo
    ));
}

#[test]
fn the_name_comes_from_the_task_whatever_is_typed_and_the_model_is_asked_about_it() {
    let mut m = selected();
    go_on(&mut m);
    type_text(&mut m, "turn it into a rake task please");
    let later = m.clock.after(Duration::from_secs(2));
    let effects = tick_at(&mut m, later);
    let asked = effects.iter().find_map(|effect| match effect {
        Effect::SuggestName { prompt, edit, .. } => Some((prompt.as_str(), *edit)),
        _ => None,
    });
    let Some((TASK, edit)) = asked else {
        panic!("asks about the task: {asked:?}");
    };
    type_text(&mut m, "!");
    assert_eq!(m.derive(form(&m)).name, "pull-weekly-stats");
    let named = "weekly-stats".parse().ok();
    update(&mut m, Msg::NameSuggested { edit, name: named });
    type_text(&mut m, "!");
    assert_eq!(m.derive(form(&m)).name, "weekly-stats");
}

#[test]
fn submitting_continues_the_agent_the_form_was_opened_on_and_does_nothing_to_it() {
    let mut m = selected();
    let repo = go_on(&mut m);
    m.set_cursor(Cursor::Entry(name("payroll-fix-3")));
    let gone = fleet_doing(16, &[]).snapshot().expect("loaded").clone();
    update(&mut m, Msg::Snapshot(Ok((gone, Vec::new()))));
    type_text(&mut m, "as a rake task");
    let effects = press(&mut m, KeyCode::Enter);
    let (launch, ticket) = launched(&effects);
    let Launchable::Continue {
        repo: RepoChoice::Known(to),
        task: Some(task),
        from,
        ..
    } = launch
    else {
        panic!("{launch:?}");
    };
    assert_eq!((to, task.as_str()), (&repo, "as a rake task"));
    assert_eq!(from.name(), name(OLD));

    let why = Cause::of(&Error::NotFound(name(OLD)));
    let result = Err(why);
    update(&mut m, Msg::Launched { ticket, result });
    assert_eq!(form(&m).task, "as a rake task");
    assert!(form(&m).error.is_some());
    let again = press(&mut m, KeyCode::Enter);
    let (again, _) = launched(&again);
    assert!(matches!(again, Launchable::Continue { from: f, .. } if f == from));
}

#[test]
fn a_name_that_is_an_agents_is_refused_and_a_suggested_one_never_is() {
    let mut m = fleet_doing(16, &[(OLD, Some(TASK)), ("pull-weekly-stats", None)]);
    m.set_cursor(Cursor::Entry(name(OLD)));
    go_on(&mut m);
    assert_eq!(m.derive(form(&m)).name, "pull-weekly-stats-2");
    press(&mut m, KeyCode::Tab);
    type_text(&mut m, OLD);
    let blocked = Submission::Blocked(Blocked::NotNew);
    assert_eq!(m.derive(form(&m)).submission, blocked);
    assert!(press(&mut m, KeyCode::Enter).is_empty());
}

/// What is listed once `agent`'s worktree was made and it didn't start.
fn lists_idle(m: &mut Model, agent: &str) {
    let observation = agent_core::discover::Observation {
        repos: vec![(
            root("/src/api"),
            agent_core::branches::RepoWorktrees {
                main: wt("/src/api"),
                linked: vec![wt(&format!("/w/api/{agent}"))],
            },
        )],
        ..Default::default()
    };
    let layout = agent_core::paths::Layout::new("/w".into()).expect("absolute");
    let limit = agent_core::testing::NAME_LIMIT;
    let snapshot = agent_core::discover::assemble(&observation, &layout, &[], limit).0;
    update(m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
}

/// Submits the form, which makes its agent without starting it.
fn fails_once_made(m: &mut Model) -> String {
    let effects = press(m, KeyCode::Enter);
    let (launch, ticket) = launched(&effects);
    let made = launch.session().to_string();
    let layout = agent_core::paths::Layout::new("/w".into()).expect("absolute");
    let worktree = layout.worktree(&root("/src/api"), made.parse().expect("parses"));
    let why = Cause::message("no host".into());
    update(
        m,
        Msg::MadeNotStarted {
            ticket,
            worktree,
            why,
        },
    );
    lists_idle(m, &made);
    assert!(form(m).error.is_some());
    made
}

fn retries(m: &mut Model, made: &str) {
    assert_eq!(m.derive(form(m)).name, made);
    let effects = press(m, KeyCode::Enter);
    let (launch, _) = launched(&effects);
    assert!(
        matches!(launch, Launchable::Start { at, task: Some(task) }
            if at.name() == name(made) && task.as_str() == "as a rake task"),
        "{launch:?}"
    );
}

#[test]
fn a_start_that_failed_is_tried_again_under_the_name_that_was_typed() {
    let mut m = selected();
    go_on(&mut m);
    type_text(&mut m, "as a rake task");
    press(&mut m, KeyCode::Tab);
    type_text(&mut m, "fix-it");
    let made = fails_once_made(&mut m);
    assert_eq!(made, "fix-it");
    retries(&mut m, &made);
}

#[test]
fn a_start_that_failed_is_tried_again_under_the_name_that_was_suggested() {
    let mut m = selected();
    go_on(&mut m);
    type_text(&mut m, "as a rake task");
    let made = fails_once_made(&mut m);
    assert_eq!(made, "pull-weekly-stats");
    retries(&mut m, &made);
}

#[test]
fn another_agent_with_the_name_of_the_one_that_was_made_is_left_alone() {
    let mut m = selected();
    go_on(&mut m);
    type_text(&mut m, "as a rake task");
    let made = fails_once_made(&mut m);
    let source = m.derive(form(&m)).suggestion.map(|of| of.source);
    assert_eq!(source, Some(crate::model::NameSource::Made));
    let other = fleet_doing(16, &[(&made, Some("something else"))]);
    let snapshot = other.snapshot().expect("listed").clone();
    update(&mut m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
    let blocked = Submission::Blocked(Blocked::NotNew);
    assert_eq!(m.derive(form(&m)).submission, blocked);
}

#[test]
fn a_failure_that_made_no_agent_leaves_its_name_to_whoever_has_it() {
    let mut m = selected();
    go_on(&mut m);
    press(&mut m, KeyCode::Tab);
    type_text(&mut m, "fix-it");
    let effects = press(&mut m, KeyCode::Enter);
    let (_, ticket) = launched(&effects);
    let result = Err(Cause::message("it appeared".into()));
    update(&mut m, Msg::Launched { ticket, result });
    lists_idle(&mut m, "fix-it");
    let blocked = Submission::Blocked(Blocked::NotNew);
    assert_eq!(m.derive(form(&m)).submission, blocked);
}

#[test]
fn the_agent_this_runs_in_can_be_continued_and_only_its_new_repo_is_refused() {
    let mut m = selected();
    m.own_session = Some(name(OLD));
    let part = repos(&m)[0].name()[..2].to_string();
    let (found, at) = rows(&mut m, &part);
    let why = "pull the weekly stats is the session this runs in. Do it from somewhere else";
    let refusal = |m: &Model| {
        let Overlay::Move(open) = &m.overlay else {
            panic!("the box is open");
        };
        refused(open.enter(m)).map(|why| why.says(m))
    };
    assert!(at == Some(0) && matches!(found[0], To::NewRepo(_)));
    assert_eq!(refusal(&m).as_deref(), Some(why));
    assert!(press(&mut m, KeyCode::Enter).is_empty());
    press(&mut m, KeyCode::Down);
    assert_eq!(refusal(&m), None);
    assert!(press(&mut m, KeyCode::Enter).is_empty());
    assert!(matches!(form(&m).kind, FormKind::Continue { .. }));
}

#[test]
fn a_refused_check_is_said_only_while_the_new_repo_is_chosen() {
    let mut m = selected();
    let part = repos(&m)[0].name()[..2].to_string();
    rows(&mut m, &part);
    let effects = press(&mut m, KeyCode::Enter);
    let [Effect::Job(Job::PlanMove { ticket, .. })] = effects.as_slice() else {
        panic!("checks");
    };
    let result = Err(Cause::message("it exists".into()));
    let ticket = *ticket;
    update(&mut m, Msg::MovePlanned { ticket, result });
    let is_refused = |m: &Model| {
        let Overlay::Move(open) = &m.overlay else {
            panic!("the box is open");
        };
        refused(open.enter(m)).is_some()
    };
    assert!(is_refused(&m));
    press(&mut m, KeyCode::Down);
    assert!(!is_refused(&m));
    press(&mut m, KeyCode::Up);
    assert!(is_refused(&m));
}

#[test]
fn escape_closes_the_form_and_n_opens_one_with_nothing_of_it() {
    let mut m = selected();
    go_on(&mut m);
    type_text(&mut m, "as a rake task");
    assert!(press(&mut m, KeyCode::Esc).is_empty());
    assert!(matches!(m.overlay, Overlay::None));
    press(&mut m, KeyCode::Char('n'));
    let form = form(&m);
    assert_eq!(form.kind, FormKind::New);
    assert_eq!((form.task.as_str(), &form.default_repo), ("", &None));
    assert_eq!(m.derive(form).name, "");
}

#[test]
fn nothing_is_highlighted_in_the_untouched_box_until_a_row_is_chosen() {
    let mut m = selected();
    let every = repos(&m);
    assert!(every.len() > 1);
    let listed: Vec<_> = every.iter().cloned().map(To::Repo).collect();
    for typed in ["", "  "] {
        assert_eq!(rows(&mut m, typed), (listed.clone(), None), "{typed:?}");
        for code in [KeyCode::Enter, KeyCode::Tab] {
            assert!(press(&mut m, code).is_empty(), "{code:?}");
            assert_eq!(shown(&m).1, None, "{code:?}");
        }
    }
    for (code, at) in [(KeyCode::Down, 0), (KeyCode::Up, every.len() - 1)] {
        rows(&mut m, "");
        press(&mut m, code);
        assert_eq!(shown(&m), (listed.clone(), Some(at)), "{code:?}");
    }
    assert!(
        press(&mut m, KeyCode::Enter).is_empty(),
        "only a form opens"
    );
    assert!(matches!(form(&m).kind, FormKind::Continue { .. }));
    let chosen = m.derive(form(&m)).repo_input.choice();
    assert_eq!(chosen, every.last().cloned().map(RepoChoice::Known));
}
