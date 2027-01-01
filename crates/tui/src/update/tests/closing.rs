//! `-` and `=` in the agents tab.

use super::*;
use crate::fixtures::{ask, fleet_beside, fleet_doing};
use crate::model::{Fold, Tab};
use agent_core::model::{Group, Snapshot};

const ONE_OFFS: [&str; 3] = ["a", "b", "z"];
const REPO: &str = "helpcentre0";
/// The other repo, which is one row.
const ALONE: &str = "agent-tui0";
const OPEN_REPO: [&str; 6] = [
    "▾ helpcentre0",
    "helpcentre0",
    "auth-refresh-2",
    "obs-layout-4",
    "payroll-fix-3",
    "rate-limit-1",
];

fn listing(agents: usize, folders: &[&str]) -> Snapshot {
    let m = fleet_beside(agents, folders);
    m.snapshot().expect("loaded").clone()
}

fn refreshed(m: &mut Model, agents: usize, folders: &[&str]) {
    let snapshot = listing(agents, folders);
    update(m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
}

fn sized(m: &mut Model, height: u16) {
    crate::update::resized(m, ratatui::layout::Rect::new(0, 0, 120, height));
}

/// The agents tab, with room for everything and the cursor on `on`.
fn agents_tab(on: &str) -> Model {
    let mut m = fleet_beside(6, &ONE_OFFS);
    m.show_view(Tab::Overview);
    m.visibility = Visibility::All;
    sized(&mut m, 60);
    m.set_cursor(Cursor::Entry(name(on)));
    m
}

fn press(m: &mut Model, code: char) -> Vec<Effect> {
    update(m, key(KeyCode::Char(code)))
}

fn closed_at(on: &str) -> Model {
    let mut m = agents_tab(on);
    press(&mut m, '-');
    m
}

fn listed(m: &Model) -> Vec<String> {
    let rows = m.rows();
    rows.iter()
        .map(|row| match row {
            Row::Entry { name, .. } => name.to_string(),
            Row::Repo { key, fold } => {
                let called = key.name().unwrap_or("one-offs".into());
                match fold {
                    Fold::Open => format!("▾ {called}"),
                    Fold::Closed => format!("▸ {called}"),
                }
            }
        })
        .collect()
}

/// The one-offs' heading and what is under it.
fn one_offs(m: &Model) -> Vec<String> {
    let listed = listed(m);
    let at = listed.iter().position(|row| row.ends_with(" one-offs"));
    listed[at.expect("a heading")..].to_vec()
}

fn chosen(m: &Model) -> Option<&str> {
    m.selected_entry().map(|entry| entry.name().as_str())
}

fn heading() -> Cursor {
    Cursor::Repo(RepoKey::NoRepo)
}

fn helpcentre() -> Group {
    Group::Repo(RepoRoot::new("/src/helpcentre0".into()).expect("absolute"))
}

#[test]
fn a_closed_group_shows_only_the_row_the_cursor_is_on_until_it_is_opened() {
    let mut m = agents_tab("b");
    let open = listed(&m);
    assert!(press(&mut m, '=').is_empty(), "open already");
    let effects = press(&mut m, '-');
    assert!(matches!(
        effects.as_slice(),
        [Effect::Job(Job::CloseGroup(Group::OneOffs))]
    ));
    assert_eq!(one_offs(&m), ["▸ one-offs", "b"]);
    assert_eq!(m.selected_entry().expect("kept").name(), &name("b"));
    assert!(press(&mut m, '-').is_empty(), "closed already");

    m.set_cursor(Cursor::Entry(name(ALONE)));
    assert_eq!(one_offs(&m), ["▸ one-offs"]);
    assert_eq!(listed(&m)[1..7], OPEN_REPO, "the repo is as it was");
    m.set_cursor(heading());
    assert_eq!(one_offs(&m), ["▸ one-offs"]);

    let effects = press(&mut m, '=');
    assert!(matches!(
        effects.as_slice(),
        [Effect::Job(Job::OpenGroup(Group::OneOffs))]
    ));
    assert_eq!(listed(&m), open);
}

#[test]
fn a_repo_closes_by_itself_from_a_row_or_its_heading() {
    for on in [
        Cursor::Entry(name("payroll-fix-3")),
        Cursor::Entry(name(REPO)),
        Cursor::Repo(RepoKey::Root(
            RepoRoot::new("/src/helpcentre0".into()).expect("absolute"),
        )),
    ] {
        let mut m = agents_tab("a");
        m.set_cursor(on);
        press(&mut m, '-');
        assert_eq!(m.closed, HashSet::from([helpcentre()]));
        m.set_cursor(Cursor::Entry(name("a")));
        assert_eq!(
            listed(&m),
            [ALONE, "▸ helpcentre0", "▾ one-offs", "a", "b", "z"]
        );
    }
}

#[test]
fn moving_steps_over_what_a_closed_group_holds() {
    let mut m = closed_at("b");
    press(&mut m, 'j');
    assert_eq!(chosen(&m), Some(ALONE), "past the end");
    press(&mut m, 'k');
    assert_eq!(m.cursor(), Some(&heading()));
    press(&mut m, 'k');
    assert_eq!(chosen(&m), Some("rate-limit-1"));
    press(&mut m, 'j');
    assert_eq!(m.cursor(), Some(&heading()));

    m.set_cursor(Cursor::Entry(name("b")));
    press(&mut m, 'k');
    assert_eq!(m.cursor(), Some(&heading()), "up from the row that shows");
    press(&mut m, '{');
    assert_eq!(listed(&m)[1..7], OPEN_REPO);
    press(&mut m, '}');
    assert_eq!(m.cursor(), Some(&heading()));
    assert_eq!(one_offs(&m), ["▸ one-offs"]);
}

#[test]
fn enter_on_a_closed_heading_shows_the_group_alone_and_it_is_still_closed_after() {
    let mut m = closed_at("b");
    m.set_cursor(heading());
    update(&mut m, key(KeyCode::Enter));
    assert_eq!(
        (m.view.tab(), listed(&m)),
        (Tab::Focus, ONE_OFFS.map(String::from).to_vec())
    );
    m.set_cursor(Cursor::Entry(name("z")));
    press(&mut m, '[');
    assert_eq!(one_offs(&m), ["▸ one-offs", "z"]);

    m.set_cursor(heading());
    press(&mut m, ']');
    press(&mut m, '[');
    assert_eq!(m.cursor(), Some(&heading()));
}

#[test]
fn an_agent_the_user_goes_to_shows_under_its_closed_heading() {
    type Go = fn(&mut Model);
    let goes: [(&str, Go); 3] = [
        ("the switcher", |m| {
            press(m, ' ');
            type_text(m, "z");
            update(m, key(KeyCode::Enter));
        }),
        ("a finished launch", |m| {
            let ticket = m.ticket();
            m.follow_started(Some(name("z")), ticket);
        }),
        ("a", |m| {
            ask(m, "z");
            m.activities
                .as_mut()
                .expect("some")
                .retain(|agent, _| *agent == name("z"));
            press(m, 'a');
            assert_eq!(m.view.tab(), Tab::NeedsYou);
            press(m, ']');
        }),
    ];
    for (by, go) in goes {
        let mut m = closed_at("a");
        m.set_cursor(Cursor::Entry(name(ALONE)));
        go(&mut m);
        assert_eq!(chosen(&m), Some("z"), "{by}");
        assert_eq!(one_offs(&m), ["▸ one-offs", "z"], "{by}");
        press(&mut m, 'k');
        assert_eq!(one_offs(&m), ["▸ one-offs"], "{by}");
    }
}

#[test]
fn a_click_picks_a_closed_heading_and_opens_nothing() {
    let mut m = closed_at("b");
    sized(&mut m, 40);
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).expect("a backend");
    crate::view::paint(&mut terminal, &mut m, &[]).expect("draws");
    let row_of = |cursor: &Cursor| {
        let rows = m.areas.rows.iter();
        rows.clone().find(|(_, on)| on == cursor).map(|(y, _)| *y)
    };
    let row = row_of(&heading()).expect("drawn");
    let click = MouseEvent {
        kind: MouseEventKind::Down(crossterm::event::MouseButton::Left),
        column: 5,
        row,
        modifiers: KeyModifiers::NONE,
    };
    assert!(update(&mut m, Msg::Mouse(click)).is_empty());
    assert_eq!(m.cursor(), Some(&heading()));
    assert_eq!(one_offs(&m), ["▸ one-offs"]);
}

#[test]
fn nothing_an_agent_does_opens_a_closed_group() {
    let mut m = closed_at("b");
    m.set_cursor(Cursor::Entry(name(ALONE)));
    ask(&mut m, "z");
    refreshed(&mut m, 6, &["a", "b", "z", "d"]);
    assert_eq!(one_offs(&m), ["▸ one-offs"]);
    assert!(m.needs_you().contains(&name("z")));
}

#[test]
fn an_agent_that_goes_from_a_closed_group_leaves_the_cursor_on_its_heading() {
    let mut m = closed_at("b");
    refreshed(&mut m, 6, &["a", "z"]);
    assert_eq!(m.cursor(), Some(&heading()));
    assert_eq!(one_offs(&m), ["▸ one-offs"]);

    press(&mut m, '=');
    m.set_cursor(Cursor::Entry(name("z")));
    refreshed(&mut m, 6, &["a"]);
    assert_eq!(
        chosen(&m),
        Some("a"),
        "in an open one it goes to another row"
    );
}

#[test]
fn an_agent_moved_out_of_a_closed_group_is_still_followed() {
    let mut m = closed_at("b");
    let ticket = m.ticket();
    let moving = crate::moving::Moving {
        from: name("b"),
        to: name("payroll-fix-3"),
        called: crate::model::Mention::Title("b".into()),
        ticket,
    };
    m.in_flight.start_move(moving).expect("idle");
    refreshed(&mut m, 6, &["a", "z"]);
    assert_eq!(chosen(&m), Some("payroll-fix-3"));
    assert_eq!(listed(&m)[1..7], OPEN_REPO);
    assert_eq!(one_offs(&m), ["▸ one-offs"]);
}

#[test]
fn closed_groups_take_no_room_from_the_repos_that_are_open() {
    const EIGHT: [&str; 8] = ["a", "b", "c", "d", "e", "f", "g", "h"];
    let mut m = fleet_beside(11, &EIGHT);
    m.show_view(Tab::Overview);
    m.visibility = Visibility::All;
    sized(&mut m, 60);
    m.set_cursor(Cursor::Entry(name("a")));
    press(&mut m, '-');
    m.areas.sidebar.height = 12;
    m.set_cursor(heading());
    let mut headings = listed(&m);
    headings.retain(|row| row.contains(' '));
    assert_eq!(headings, ["▸ agent-tui0", "▾ helpcentre0", "▸ one-offs"]);
}

#[test]
fn what_dot_would_leave_in_a_closed_group_is_not_counted() {
    let mut m = beside_hidden_checkouts();
    assert_eq!(m.hidden(), 2, "api's main checkout and web's idle worktree");
    closes(&mut m, "/src/api");
    assert_eq!(m.hidden(), 1);
    closes(&mut m, "/src/web");
    assert_eq!(m.hidden(), 1, "web is one row until . gives it a heading");
    press(&mut m, '.');
    assert_eq!(listed(&m), ["▸ api", "▸ web", "web"]);
}

#[test]
fn a_closed_group_with_nothing_listed_is_counted_as_hidden() {
    let mut m = web_and_api(vec![crate::fixtures::live("web", "/src/web")]);
    assert_eq!(listed(&m), ["web"]);
    assert_eq!(m.hidden(), 3);
    closes(&mut m, "/src/api");
    assert_eq!(m.hidden(), 3);
    press(&mut m, '.');
    assert_eq!(listed(&m)[0], "▸ api");
}

fn closes(m: &mut Model, repo: &str) {
    let root = RepoRoot::new(repo.into()).expect("absolute");
    m.closed.insert(Group::Repo(root));
}

#[test]
fn a_key_that_can_close_nothing_says_why() {
    let said = |m: &Model| m.status.as_ref().map(|status| status.text.clone());
    let mut m = agents_tab(ALONE);
    for code in ['-', '='] {
        press(&mut m, code);
        assert_eq!(said(&m).as_deref(), Some("one row has nothing to collapse"));
        m.status = None;
    }
    for tab in [Tab::NeedsYou, Tab::Focus, Tab::Pinned] {
        for code in ['-', '='] {
            m.show_view(tab);
            press(&mut m, code);
            let why = "only the agents tab collapses";
            assert_eq!(said(&m).as_deref(), Some(why), "{tab:?}");
            m.status = None;
        }
    }
    let mut m = agents_tab("b");
    press(&mut m, '=');
    press(&mut m, '-');
    press(&mut m, '-');
    assert_eq!(said(&m), None);
}

#[test]
fn a_group_that_empties_or_goes_from_the_list_is_still_closed_when_it_is_back() {
    let mut m = closed_at("b");
    m.set_cursor(Cursor::Entry(name(REPO)));
    press(&mut m, '-');
    refreshed(&mut m, 0, &["a"]);
    refreshed(&mut m, 6, &[]);
    m.set_cursor(Cursor::Entry(name(ALONE)));
    assert_eq!(listed(&m), [ALONE, "▸ helpcentre0"]);
    refreshed(&mut m, 6, &["d"]);
    assert_eq!(listed(&m), [ALONE, "▸ helpcentre0", "▸ one-offs"]);
}

#[test]
fn a_repo_that_is_one_row_has_nothing_to_close_and_keeps_that_it_was() {
    let mut m = agents_tab(ALONE);
    assert!(press(&mut m, '-').is_empty());
    assert_eq!(m.closed, HashSet::new());

    let mut m = closed_at("payroll-fix-3");
    refreshed(&mut m, 1, &ONE_OFFS);
    m.set_cursor(Cursor::Entry(name(REPO)));
    assert_eq!(listed(&m)[0], REPO);
    assert!(press(&mut m, '=').is_empty());
    refreshed(&mut m, 6, &ONE_OFFS);
    assert_eq!(listed(&m)[1..3], ["▸ helpcentre0", REPO]);
}

#[test]
fn the_other_tabs_close_and_open_nothing_and_list_what_is_closed() {
    for tab in [Tab::NeedsYou, Tab::Focus, Tab::Pinned] {
        let mut m = fleet_doing(6, &[("a", Some("one")), ("b", Some("two"))]);
        ask(&mut m, "a");
        m.show_view(Tab::Overview);
        m.set_cursor(Cursor::Entry(name("a")));
        press(&mut m, '-');
        m.show_view(tab);
        let rows = m.rows();
        assert_eq!(chosen(&m), Some("a"), "{tab:?}");
        for code in ['=', '-'] {
            assert!(press(&mut m, code).is_empty(), "{tab:?}");
        }
        assert_eq!(m.closed, HashSet::from([Group::OneOffs]), "{tab:?}");
        assert_eq!(m.rows(), rows, "{tab:?}");
    }
}

#[test]
fn dot_and_marks_are_as_they_are_in_an_open_group() {
    let mut m = agents_tab("b");
    press(&mut m, 'V');
    press(&mut m, '.');
    let open = (m.hidden(), m.marks().map(|marks| marks.count()));
    press(&mut m, '-');
    m.set_cursor(Cursor::Entry(name(ALONE)));
    assert_eq!((m.hidden(), m.marks().map(|marks| marks.count())), open);
    assert_eq!(one_offs(&m), ["▸ one-offs"]);
    press(&mut m, '.');
    assert_eq!(one_offs(&m), ["▸ one-offs"]);
}

#[test]
fn a_group_shut_for_room_opens_under_the_cursor_and_is_never_closed_for_good() {
    let mut m = agents_tab(ALONE);
    sized(&mut m, 18);
    let headings = |m: &Model| {
        let mut rows = listed(m);
        rows.retain(|row| row.contains(' '));
        rows
    };
    assert_eq!(headings(&m), ["▸ helpcentre0", "▸ one-offs"]);
    m.set_cursor(heading());
    assert_eq!(headings(&m), ["▸ helpcentre0", "▾ one-offs"]);
    assert_eq!(m.closed, HashSet::new());

    press(&mut m, '-');
    m.set_cursor(Cursor::Entry(name(REPO)));
    assert_eq!(headings(&m), ["▾ helpcentre0", "▸ one-offs"]);
    m.set_cursor(heading());
    assert_eq!(headings(&m), ["▸ helpcentre0", "▸ one-offs"]);
}

#[test]
fn closed_groups_take_one_row_between_them_so_the_others_fit() {
    let mut m = agents_tab("b");
    press(&mut m, '-');
    let extent = m.extent().rows;
    assert_eq!(extent, 1 + OPEN_REPO.len() + 2);
    m.set_cursor(Cursor::Entry(name(ALONE)));
    assert_eq!(m.extent().rows, extent, "wherever the cursor is");
    m.set_cursor(Cursor::Entry(name(REPO)));
    press(&mut m, '-');
    assert_eq!(m.extent().rows, 4);
}
