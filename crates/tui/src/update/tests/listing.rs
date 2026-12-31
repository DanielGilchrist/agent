use super::*;

fn filtered(pins: &[&str]) -> Model {
    let mut m = model(pins);
    m.visibility = Visibility::Active;
    m.revalidate();
    m
}

#[test]
fn only_checkouts_with_a_session_are_listed_until_dot_shows_the_rest() {
    let mut m = filtered(&[]);
    assert_eq!(
        listed(&m),
        ["fix"],
        "the exited main and the idle worktree are hidden"
    );
    assert_eq!(m.hidden(), 2, "api and idle: what `.` adds to this tab");
    update(&mut m, key(KeyCode::Char('j')));
    assert_eq!(
        selected(&m).as_deref(),
        Some("fix"),
        "nothing else to move to"
    );

    update(&mut m, key(KeyCode::Char('.')));
    assert_eq!(listed(&m), ["api", "fix", "idle"]);
    assert_eq!(m.hidden(), 0);
    update(&mut m, key(KeyCode::Char('.')));
    assert_eq!(listed(&m), ["fix"]);
}

#[test]
fn the_selection_stays_listed_until_it_moves_on() {
    let mut m = filtered(&[]);
    m.set_cursor(Cursor::Entry(name("idle")));
    assert_eq!(listed(&m), ["fix", "idle"]);
    assert_eq!(m.hidden(), 1, "api; the selected idle is listed");
    update(&mut m, key(KeyCode::Char('j')));
    assert_eq!(selected(&m).as_deref(), Some("fix"));
    assert_eq!(
        listed(&m),
        ["fix"],
        "it goes once something else is selected"
    );
}

#[test]
fn overview_drops_repos_with_nothing_listed_and_the_pinned_tab_keeps_every_pin() {
    let mut m = filtered(&["web"]);
    update(&mut m, key(KeyCode::Char('[')));
    assert_eq!(m.view, View::Overview);
    assert_eq!(listed(&m), ["repo /src/api", "fix"], "web has no session");
    m.show_view(crate::model::Tab::Pinned);
    assert_eq!(listed(&m), ["web"], "pins show whatever their state");
    assert_eq!(m.hidden(), 0, "the filter doesn't apply here");
}

#[test]
fn a_main_checkout_listed_alone_has_no_repo_row_until_dot_lists_the_rest() {
    let mut m = beside_hidden_checkouts();
    let folded = ["repo /src/api", "fix", "web"];
    assert_eq!(listed(&m), folded, "an agent alone keeps its repo row");
    assert_eq!(m.extent().rows, folded.len());
    update(&mut m, key(KeyCode::Char('.')));
    assert_eq!(
        listed(&m),
        [
            "repo /src/api",
            "api",
            "fix",
            "repo /src/web",
            "web",
            "demo"
        ]
    );
    update(&mut m, key(KeyCode::Char('.')));
    assert_eq!(listed(&m), folded);
}

#[test]
fn a_repo_row_stays_while_the_cursor_is_on_it() {
    let mut m = beside_hidden_checkouts();
    update(&mut m, key(KeyCode::Char('.')));
    update(&mut m, key(KeyCode::Char('k')));
    let on = m.cursor().cloned();
    assert!(matches!(on, Some(Cursor::Repo(_))), "{on:?}");
    update(&mut m, key(KeyCode::Char('.')));
    assert_eq!(m.cursor(), on.as_ref());
    assert_eq!(listed(&m), ["repo /src/api", "fix", "repo /src/web", "web"]);
    update(&mut m, key(KeyCode::Char('j')));
    assert_eq!(selected(&m).as_deref(), Some("web"));
    assert_eq!(listed(&m), ["repo /src/api", "fix", "web"]);
}

#[test]
fn repo_jumps_skip_repos_with_nothing_running() {
    let mut m = filtered(&[]);
    update(&mut m, key(KeyCode::Char('}')));
    assert_eq!(selected(&m).as_deref(), Some("fix"));
    update(&mut m, key(KeyCode::Char('.')));
    update(&mut m, key(KeyCode::Char('}')));
    assert_eq!(selected(&m).as_deref(), Some("web"));
}

#[test]
fn switching_to_an_agent_the_pinned_tab_doesnt_list_goes_to_agents() {
    let mut m = filtered(&["web"]);
    m.view = View::Pinned;
    m.set_cursor(Cursor::Entry(name("web")));
    update(&mut m, key(KeyCode::Char(' ')));
    for c in "fix".chars() {
        update(&mut m, key(KeyCode::Char(c)));
    }
    update(&mut m, key(KeyCode::Enter));
    assert_ne!(m.view, View::Pinned);
}

#[test]
fn the_switcher_still_finds_hidden_checkouts_and_selecting_one_lists_it() {
    let mut m = filtered(&[]);
    let found = switcher_names(&m, "web");
    assert_eq!(found, [name("web")]);
    assert!(switcher_names(&m, "idle").contains(&name("idle")));
    m.set_cursor(Cursor::Entry(name("web")));
    assert_eq!(selected(&m).as_deref(), Some("web"));
    assert_eq!(listed(&m), ["web"]);
}
