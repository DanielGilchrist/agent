use super::*;
use crate::fixtures::{fleet_doing, planned_move};
use crate::in_flight::Underway;
use crate::model::{AgentStatus, Mention};
use crate::moving::{MoveBox, Stage};
use crate::worker::{Move, Moved};
use agent_core::ops::MovePlan;
use agent_core::testing::World;

const TASK: &str = "pull stats";
const OLD: &str = "pull-stats";
const NEW: &str = "stats";
const NOTICE: &str = "it will ask you to trust the folder";

/// `OLD`, which was started to do `TASK`, is selected beside others.
fn selected() -> Model {
    let mut m = fleet_doing(8, &[(OLD, Some(TASK))]);
    m.set_cursor(Cursor::Entry(name(OLD)));
    m
}

fn press(m: &mut Model, code: KeyCode) -> Vec<Effect> {
    update(m, key(code))
}

fn open_box(m: &Model) -> &MoveBox {
    match &m.overlay {
        Overlay::Move(open) => open,
        _ => panic!("the box is open"),
    }
}

fn refusal(m: &Model) -> Option<String> {
    match &open_box(m).stage {
        Stage::Typing { refused } => refused.as_ref().map(|why| why.says(m)),
        Stage::Checking { .. } | Stage::Planned(_) => panic!("the field is shown"),
    }
}

/// Opens the box, types `to` and has it checked.
fn check(m: &mut Model, to: &str) -> (PathBuf, Ticket) {
    press(m, KeyCode::Char('M'));
    type_text(m, to);
    enter_checks(m)
}

fn enter_checks(m: &mut Model) -> (PathBuf, Ticket) {
    let effects = press(m, KeyCode::Enter);
    let [
        Effect::Job(Job::PlanMove {
            name: of,
            to,
            ticket,
        }),
    ] = effects.as_slice()
    else {
        panic!("one check: {}", effects.len());
    };
    assert_eq!(*of, name(OLD));
    (to.clone(), *ticket)
}

fn plan(world: &World) -> MovePlan {
    planned_move(world, OLD, NEW, |cwd| SessionStatus::Live { cwd })
}

fn planned(m: &mut Model, ticket: Ticket) {
    let result = Ok(plan(&World::new()));
    assert!(update(m, Msg::MovePlanned { ticket, result }).is_empty());
}

/// Moves the selected agent as far as handing it over.
fn begin(m: &mut Model) -> Ticket {
    let (_, ticket) = check(m, NEW);
    planned(m, ticket);
    let effects = press(m, KeyCode::Enter);
    let [Effect::Move(Move { ticket, .. })] = effects.as_slice() else {
        panic!("one move: {}", effects.len());
    };
    *ticket
}

fn refreshed(m: &mut Model, folders: &[(&str, Option<&str>)]) {
    let listed = fleet_doing(8, folders).snapshot().expect("loaded").clone();
    update(m, Msg::Snapshot(Ok((listed, Vec::new()))));
}

/// The fixture lists it where it is now as another agent with no repo, since
/// only its name matters.
fn listed_there(m: &mut Model) {
    refreshed(m, &[(NEW, None)]);
}

fn moved(launch: Result<(), Cause>) -> Moved {
    Moved {
        repo: RepoRoot::new("/home/d/repos/stats".into()).expect("absolute"),
        background: BackgroundFate::NoneFound,
        notice: Some(NOTICE),
        launch,
    }
}

fn answer(m: &mut Model, ticket: Ticket, result: Result<Moved, Cause>) {
    assert!(update(m, Msg::Moved { ticket, result }).is_empty());
}

fn started(m: &mut Model, ticket: Ticket, how: Result<Reached, StartFailed>) {
    update(
        m,
        Msg::Started {
            name: name(NEW),
            ticket,
            how,
        },
    );
}

fn chosen(m: &Model) -> Option<&str> {
    m.selected_entry().map(|entry| entry.name().as_str())
}

fn said(m: &Model) -> (String, StatusKind) {
    let status = m.status.as_ref().expect("something is said");
    (status.text.clone(), status.kind)
}

#[test]
fn it_opens_only_on_an_agent_with_no_repo_while_none_are_marked() {
    let mut m = selected();
    m.set_cursor(Cursor::Entry(name("payroll-fix-3")));
    assert!(press(&mut m, KeyCode::Char('M')).is_empty());
    assert!(matches!(m.overlay, Overlay::None) && m.status.is_none());
    for panel in [Panel::Agents, Panel::activity(), Panel::Changes] {
        let mut m = selected();
        m.panel = panel;
        press(&mut m, KeyCode::Char('M'));
        assert_eq!(open_box(&m).from.name(), name(OLD));
    }
    let mut m = selected();
    m.track(&name("payroll-fix-3")).mark = crate::marks::Mark::Marked;
    press(&mut m, KeyCode::Char('M'));
    assert!(matches!(m.overlay, Overlay::None) && m.status.is_none());
}

#[test]
fn what_is_typed_is_read_against_what_the_box_opened_with() {
    let mut m = selected();
    m.home = Some("/home/d".into());
    for (typed, to) in [
        ("stats", "/src/stats"),
        ("~/x", "/home/d/x"),
        ("../y", "/y"),
        ("/a/b", "/a/b"),
    ] {
        let (asked, _) = check(&mut m, typed);
        assert_eq!(asked, PathBuf::from(to), "{typed}");
        press(&mut m, KeyCode::Esc);
        press(&mut m, KeyCode::Esc);
        assert!(matches!(m.overlay, Overlay::None), "{typed}");
    }
    press(&mut m, KeyCode::Char('M'));
    type_text(&mut m, "~bob/x");
    assert!(press(&mut m, KeyCode::Enter).is_empty());
    assert_eq!(refusal(&m), None);
}

#[test]
fn a_name_alone_goes_nowhere_when_no_repos_are_listed() {
    let mut m = fleet_doing(0, &[(OLD, Some(TASK))]);
    m.set_cursor(Cursor::Entry(name(OLD)));
    press(&mut m, KeyCode::Char('M'));
    type_text(&mut m, "stats");
    assert!(press(&mut m, KeyCode::Enter).is_empty());
    assert!(open_box(&m).usual.is_none());
}

#[test]
fn a_paste_goes_in_the_field_as_one_line() {
    let mut m = selected();
    press(&mut m, KeyCode::Char('M'));
    update(&mut m, Msg::Paste("/a/\x1b[31mb\n".into()));
    let (to, _) = enter_checks(&mut m);
    assert_eq!(to, PathBuf::from("/a/b"));
    update(&mut m, Msg::Paste("/c".into()));
    assert_eq!(open_box(&m).text.as_str(), "/a/b");
}

#[test]
fn a_refusal_shows_with_the_text_kept_until_it_is_edited() {
    let mut m = selected();
    let (_, ticket) = check(&mut m, "stats");
    let result = Err(Cause::message("it exists".into()));
    update(&mut m, Msg::MovePlanned { ticket, result });
    assert_eq!(refusal(&m).as_deref(), Some("it exists"));
    assert_eq!(open_box(&m).text.as_str(), "stats");
    press(&mut m, KeyCode::Left);
    assert!(refusal(&m).is_some());
    type_text(&mut m, "2");
    assert_eq!(refusal(&m), None);
    assert_eq!(open_box(&m).text.as_str(), "stat2s");
}

#[test]
fn escape_goes_back_a_stage_with_the_text_and_a_late_plan_is_dropped() {
    let mut m = selected();
    let (_, cancelled) = check(&mut m, "stats");
    type_text(&mut m, "x");
    press(&mut m, KeyCode::Esc);
    planned(&mut m, cancelled);
    assert_eq!(refusal(&m), None);
    assert_eq!(open_box(&m).text.as_str(), "stats");

    let (_, ticket) = enter_checks(&mut m);
    planned(&mut m, cancelled);
    assert!(matches!(open_box(&m).stage, Stage::Checking { .. }));
    planned(&mut m, ticket);
    type_text(&mut m, "yn");
    assert!(matches!(open_box(&m).stage, Stage::Planned(_)));
    press(&mut m, KeyCode::Esc);
    assert_eq!(open_box(&m).text.as_str(), "stats");
    press(&mut m, KeyCode::Esc);
    assert!(matches!(m.overlay, Overlay::None));
    planned(&mut m, ticket);
    assert!(matches!(m.overlay, Overlay::None) && m.in_flight.moves().all().is_empty());
}

#[test]
fn a_moving_agent_reads_so_lets_go_of_the_pane_and_takes_no_key_that_acts_on_it() {
    let mut m = selected();
    crate::fixtures::connect(&mut m, OLD, Mode::Nav);
    begin(&mut m);
    assert!(matches!(m.overlay, Overlay::None) && matches!(m.pane, Pane::Empty));
    let entry = m.selected_entry().expect("selected").clone();
    assert_eq!(m.status(&entry), AgentStatus::Busy(Underway::Moving));
    for code in ['M', 'd', 'D', 'r', 's', 'x', 'v', 'i', '\n'] {
        m.status = None;
        let code = match code {
            '\n' => KeyCode::Enter,
            c => KeyCode::Char(c),
        };
        assert!(press(&mut m, code).is_empty(), "{code:?}");
        assert!(matches!(m.overlay, Overlay::None), "{code:?}");
        assert!(said(&m).0.starts_with("pull stats is "), "{code:?}");
        assert!(said(&m).0.ends_with("moving"), "{code:?}");
        assert!(!said(&m).0.contains("already"), "{code:?}");
    }
    m.schedule_preview();
    let later = m.clock.after(Duration::from_secs(1));
    tick_at(&mut m, later);
    assert!(matches!(m.pane, Pane::Empty), "nothing attaches to it");
}

#[test]
fn restarting_everything_leaves_a_moving_agent_out_under_both_names() {
    let mut m = selected();
    begin(&mut m);
    let effects = press(&mut m, KeyCode::Char('R'));
    assert!(matches!(
        effects.as_slice(),
        [Effect::Job(Job::PlanRestarts { busy, .. })] if *busy == [name(OLD), name(NEW)]
    ));
}

#[test]
fn a_moving_agent_that_is_marked_is_skipped() {
    let mut m = selected();
    begin(&mut m);
    press(&mut m, KeyCode::Char('V'));
    for (code, why) in [('D', "moving"), ('d', "moving"), ('r', "moving")] {
        assert!(press(&mut m, KeyCode::Char(code)).is_empty());
        assert!(said(&m).0.ends_with(why), "{:?}", said(&m));
        assert!(!said(&m).0.contains("already"), "{:?}", said(&m));
    }
}

#[test]
fn the_selection_follows_it_and_it_is_previewed_and_never_entered() {
    let mut m = selected();
    let ticket = begin(&mut m);
    press(&mut m, KeyCode::Char('+'));
    refreshed(&mut m, &[(OLD, None), (NEW, None)]);
    assert_eq!(chosen(&m), Some(OLD), "until its old row goes");
    m.track(&name(OLD)).compose = Some(Compose::Editing(Content::Written {
        quote: None,
        text: "for it".into(),
    }));
    listed_there(&mut m);
    assert_eq!(chosen(&m), Some(NEW));
    assert_eq!(m.underway(&name(NEW)), Some(Underway::Moving));
    answer(&mut m, ticket, Ok(moved(Ok(()))));
    assert_eq!(m.underway(&name(NEW)), None);
    let kept = m.tracked(&name(NEW)).and_then(|t| t.compose.as_ref());
    assert!(kept.is_some_and(Compose::holds_work));
    let text = format!("pull stats is now in /home/d/repos/stats · {NOTICE}");
    assert_eq!(said(&m), (text.clone(), StatusKind::Info));

    let later = m.clock.after(Duration::from_secs(1));
    tick_at(&mut m, later);
    let previews = matches!(&m.pane, Pane::Checking { name: of, then: Checked::Preview, .. } if *of == name(NEW));
    assert!(previews && !matches!(m.focus(), Focus::Agent(_)));
    crate::fixtures::connect(&mut m, NEW, Mode::Nav);
    started(&mut m, ticket, Ok(Reached::Running));
    assert_eq!(said(&m).0, text, "what to expect stays");
}

#[test]
fn a_row_that_shows_a_refresh_late_is_still_followed() {
    let mut m = selected();
    begin(&mut m);
    refreshed(&mut m, &[]);
    assert_ne!(chosen(&m), Some(OLD));
    listed_there(&mut m);
    assert_eq!(chosen(&m), Some(NEW));
}

#[test]
fn an_agent_started_since_is_followed_instead() {
    let mut m = selected();
    begin(&mut m);
    let ticket = m.ticket();
    m.follow = Some(Follow::Started {
        name: Some(name("brand-new")),
        ticket,
    });
    listed_there(&mut m);
    refreshed(&mut m, &[(NEW, None), ("brand-new", None)]);
    assert_eq!(chosen(&m), Some("brand-new"));
}

#[test]
fn a_switcher_pick_since_keeps_the_selection() {
    let mut m = selected();
    begin(&mut m);
    press(&mut m, KeyCode::Char(' '));
    refreshed(&mut m, &[]);
    for c in "payroll-fix-3".chars() {
        press(&mut m, KeyCode::Char(c));
    }
    press(&mut m, KeyCode::Enter);
    assert_eq!(chosen(&m), Some("payroll-fix-3"));
    listed_there(&mut m);
    assert_eq!(chosen(&m), Some("payroll-fix-3"));
}

#[test]
fn a_selection_that_left_the_agent_stays_where_it_is() {
    let mut m = selected();
    let ticket = begin(&mut m);
    m.set_cursor(Cursor::Entry(name("payroll-fix-3")));
    listed_there(&mut m);
    answer(&mut m, ticket, Ok(moved(Ok(()))));
    assert_eq!(chosen(&m), Some("payroll-fix-3"));
}

#[test]
fn a_failed_move_says_why_and_leaves_the_row_as_it_was() {
    let mut m = selected();
    let ticket = begin(&mut m);
    refreshed(&mut m, &[(OLD, Some(TASK))]);
    let why = Cause::of(&agent_core::ops::Error::Changed(name(OLD)));
    answer(&mut m, ticket, Err(why));
    let (text, kind) = said(&m);
    assert!(text.starts_with("pull stats ") && kind == StatusKind::Error);
    assert_eq!((chosen(&m), m.underway(&name(OLD))), (Some(OLD), None));
    assert!(m.preview_at.is_some());

    let ticket = begin(&mut m);
    m.preview_at = None;
    answer(&mut m, ticket, Err(Cause::message("disk full".into())));
    assert!(m.preview_at.is_some());

    m.status = None;
    answer(&mut m, ticket, Ok(moved(Ok(()))));
    assert!(m.status.is_none(), "it was answered");
}

#[test]
fn one_that_moved_and_did_not_start_says_both_whenever_that_is_known() {
    let mut m = selected();
    let ticket = begin(&mut m);
    listed_there(&mut m);
    let why = Cause::message("no such program".into());
    answer(&mut m, ticket, Ok(moved(Err(why))));
    let text = "pull stats is now in /home/d/repos/stats, but didn't start: no such program";
    assert_eq!(said(&m), (text.into(), StatusKind::Error));

    let mut m = selected();
    let ticket = begin(&mut m);
    listed_there(&mut m);
    answer(&mut m, ticket, Ok(moved(Ok(()))));
    started(&mut m, ticket, Err(entering::no_program()));
    let text = "pull stats is now in /home/d/repos/stats, but auth-refresh-2 didn't start: no such program";
    assert_eq!(said(&m), (text.into(), StatusKind::Error));
}

#[test]
fn two_moves_are_answered_apart_and_quitting_says_what_it_waits_for() {
    let mut m = fleet_doing(8, &[(OLD, Some(TASK)), ("ical", Some("parse ical"))]);
    m.set_cursor(Cursor::Entry(name(OLD)));
    let first = begin(&mut m);
    assert_eq!(
        m.in_flight.finishing(&m).as_deref(),
        Some("finishing move of pull stats…")
    );
    let second = m.ticket();
    let moving = crate::moving::Moving {
        from: name("ical"),
        to: name("parser"),
        called: Mention::Title("parse ical".into()),
        ticket: second,
    };
    m.in_flight.start_move(moving).expect("idle");
    assert_eq!(
        m.in_flight.finishing(&m).as_deref(),
        Some("finishing 2 moves…")
    );
    answer(&mut m, first, Err(Cause::message("disk full".into())));
    assert_eq!(said(&m).0, "pull stats: disk full");
    assert_eq!(m.underway(&name("ical")), Some(Underway::Moving));
    assert_eq!(m.underway(&name(OLD)), None);
}

#[test]
fn a_move_that_keeps_the_name_keeps_the_selection_and_previews_it() {
    let mut m = selected();
    check(&mut m, OLD);
    let world = World::new();
    let ticket = match &open_box(&m).stage {
        Stage::Checking { ticket, .. } => *ticket,
        _ => panic!("checking"),
    };
    let result = Ok(planned_move(&world, OLD, OLD, |cwd| SessionStatus::Live {
        cwd,
    }));
    update(&mut m, Msg::MovePlanned { ticket, result });
    let effects = press(&mut m, KeyCode::Enter);
    let [Effect::Move(Move { ticket, .. })] = effects.as_slice() else {
        panic!("one move: {}", effects.len());
    };
    let ticket = *ticket;
    refreshed(&mut m, &[(OLD, Some(TASK))]);
    assert_eq!(
        (chosen(&m), m.underway(&name(OLD))),
        (Some(OLD), Some(Underway::Moving))
    );
    m.preview_at = None;
    answer(&mut m, ticket, Ok(moved(Ok(()))));
    assert_eq!(chosen(&m), Some(OLD));
    assert!(m.preview_at.is_some());
}

fn comment(text: &str) -> crate::review::Comment {
    crate::review::Comment {
        path: "a".into(),
        rev: None,
        at: (Some(1), None),
        spot: ":1".into(),
        quoted: Vec::new(),
        text: text.into(),
    }
}

fn write_on(m: &mut Model, agent: &str, text: &str) {
    let tracked = m.track(&name(agent));
    tracked.compose = Some(Compose::Editing(Content::Written {
        quote: None,
        text: text.into(),
    }));
    tracked.draft.push(comment(text));
}

fn written_on(m: &Model, agent: &str) -> (String, Vec<String>) {
    let tracked = m.tracked(&name(agent)).expect("tracked");
    let message = match &tracked.compose {
        Some(Compose::Editing(content)) => content.text().as_str().to_string(),
        _ => String::new(),
    };
    let comments = tracked.draft.iter().map(|c| c.text.clone()).collect();
    (message, comments)
}

#[test]
fn what_was_written_on_the_old_row_wins_when_the_new_one_is_kept_already() {
    let mut m = selected();
    begin(&mut m);
    refreshed(&mut m, &[(OLD, None), (NEW, None)]);
    write_on(&mut m, NEW, "new");
    write_on(&mut m, OLD, "old");
    m.track(&name(OLD)).mark = crate::marks::Mark::Marked;
    listed_there(&mut m);
    let (message, comments) = written_on(&m, NEW);
    assert_eq!(
        (message.as_str(), comments),
        ("old", vec!["old".into(), "new".into()])
    );
    assert_eq!(m.mark(&name(NEW)), crate::marks::Mark::Marked);
}

#[test]
fn what_was_written_on_it_is_kept_until_its_new_row_shows() {
    let mut m = selected();
    begin(&mut m);
    write_on(&mut m, OLD, "old");
    m.track(&name(OLD)).mark = crate::marks::Mark::Marked;
    refreshed(&mut m, &[]);
    listed_there(&mut m);
    assert_eq!(written_on(&m, NEW), ("old".into(), vec!["old".into()]));
    assert_eq!(m.mark(&name(NEW)), crate::marks::Mark::Marked);
}

#[test]
fn a_title_still_asked_for_under_the_old_name_isnt_waited_for_under_the_new_one() {
    let mut m = selected();
    m.track(&name(OLD)).titled = Some(crate::track::Titled {
        at: TranscriptRef::new("/t/a.jsonl"),
        title: None,
        reading: crate::track::TitleReading::Asked(None),
    });
    begin(&mut m);
    listed_there(&mut m);
    assert!(m.tracked(&name(NEW)).is_some_and(|t| t.titled.is_none()));
}

fn show_tab(m: &mut Model, view: View) {
    m.view = view;
    m.set_cursor(Cursor::Entry(name(OLD)));
}

#[test]
fn the_inbox_stays_and_its_row_is_followed_where_it_was() {
    for gap in [false, true] {
        let mut m = selected();
        m.activities
            .get_or_insert_default()
            .insert(name(OLD), crate::fixtures::asking("Bash: ls", 60));
        m.show_needs_you();
        m.set_cursor(Cursor::Entry(name(OLD)));
        let View::NeedsYou(inbox) = &m.view else {
            panic!("the inbox");
        };
        let at = inbox.rows().iter().position(|row| *row == name(OLD));
        let mut rows = inbox.rows().to_vec();
        rows[at.expect("listed")] = name(NEW);
        begin(&mut m);
        if gap {
            refreshed(&mut m, &[]);
        }
        listed_there(&mut m);
        let View::NeedsYou(inbox) = &m.view else {
            panic!("the inbox stays: {gap}");
        };
        assert_eq!((inbox.rows(), chosen(&m)), (rows.as_slice(), Some(NEW)));
    }
}

#[test]
fn the_pinned_tab_stays_until_its_new_row_is_pinned_there() {
    let mut m = selected();
    show_tab(&mut m, View::Pinned);
    assert!(matches!(m.view, View::Pinned));
    begin(&mut m);
    refreshed(&mut m, &[(NEW, None)]);
    assert!(matches!(m.view, View::Pinned));
    refreshed(&mut m, &[(NEW, Some(TASK))]);
    assert!(matches!(m.view, View::Pinned));
    assert_eq!(chosen(&m), Some(NEW));
}

#[test]
fn a_key_ends_the_wait_for_its_new_row() {
    let mut m = selected();
    show_tab(&mut m, View::Pinned);
    begin(&mut m);
    refreshed(&mut m, &[(NEW, None)]);
    press(&mut m, KeyCode::Char('j'));
    let at = chosen(&m).map(str::to_string);
    refreshed(&mut m, &[(NEW, Some(TASK))]);
    assert_eq!(chosen(&m).map(str::to_string), at);
}

#[test]
fn a_move_to_a_name_that_became_busy_is_refused_in_the_box_with_that_name() {
    let mut m = selected();
    let (_, ticket) = check(&mut m, NEW);
    planned(&mut m, ticket);
    m.in_flight.restart(name(NEW)).expect("idle");
    assert!(press(&mut m, KeyCode::Enter).is_empty());
    assert_eq!(refusal(&m).as_deref(), Some("stats is restarting"));
    assert_eq!(open_box(&m).text.as_str(), NEW);
    assert_eq!(m.underway(&name(OLD)), None);
}

#[test]
fn a_moving_agent_is_not_pinned() {
    let mut m = selected();
    begin(&mut m);
    m.status = None;
    assert!(press(&mut m, KeyCode::Char('m')).is_empty());
    assert_eq!(said(&m).0, "pull stats is moving");
}

#[test]
fn a_move_left_unfinished_names_the_agent_and_says_what_to_do_before_why() {
    let mut m = selected();
    let ticket = begin(&mut m);
    listed_there(&mut m);
    let why = agent_core::ops::MoveError::Unfinished {
        name: name(OLD),
        to: "/src/stats".into(),
        why: Box::new(agent_core::ops::Error::Changed(name(NEW))),
    };
    let why = Cause::of(&agent_core::ops::Error::Move(why));
    answer(&mut m, ticket, Err(why));
    let text = said(&m).0;
    let start = "pull stats's move isn't finished. Start it in \"/src/stats\" to finish it: ";
    assert!(text.starts_with(start), "{text}");
}

#[test]
fn a_name_alone_goes_where_the_listed_repos_are_not_where_sessions_run() {
    let mut m = selected();
    let listed = m.snapshot().expect("loaded").clone();
    let elsewhere = listed.with_usual_parent(Some("/listed".into()));
    update(&mut m, Msg::Snapshot(Ok((elsewhere, Vec::new()))));
    let (to, _) = check(&mut m, "stats");
    assert_eq!(to, PathBuf::from("/listed/stats"));
}

#[test]
fn quitting_names_a_restart_and_a_move_that_are_both_in_flight() {
    let mut m = selected();
    begin(&mut m);
    m.in_flight.restart(name("payroll-fix-3")).expect("idle");
    assert_eq!(
        m.in_flight.finishing(&m).as_deref(),
        Some("finishing restart of payroll-fix-3… · finishing move of pull stats…")
    );
}
