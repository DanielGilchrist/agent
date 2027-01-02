use super::*;

fn errand_box(m: &mut Model, errand: Errand, size: (u16, u16)) -> Vec<String> {
    m.errand = errand;
    m.overlay = Overlay::Talk(Recipient::NoRepo);
    screen(&render(m, size))
}

#[test]
fn the_box_for_an_agent_with_no_repo_fits_its_text_keys_and_why_it_failed_at_every_size() {
    for size in SIZES {
        for text in ["pull stats", &format!("{} the end", "word ".repeat(400))] {
            let mut m = fleet(8);
            let shown = errand_box(&mut m, not_started(text), size).join("\n");
            for part in ["New one-off", NOT_INSTALLED, "⏎ start", "Esc close"] {
                assert!(shown.contains(part), "{size:?} {part}\n{shown}");
            }
            let end = &text[text.len() - 5..];
            assert!(shown.contains(end), "{size:?}\n{shown}");
        }
    }
}

#[test]
fn the_box_for_an_agent_with_no_repo_offers_only_what_its_keys_do() {
    for size in SIZES {
        let mut m = fleet(8);
        let empty = errand_box(&mut m, Errand::default(), size).join("\n");
        assert!(!empty.contains("⏎ start"), "{empty}");
        assert!(empty.contains("alt-⏎ newline"), "{empty}");
        let starting = Errand::Starting {
            text: "pull stats".into(),
            ticket: m.ticket(),
            harness: None,
        };
        let starting = errand_box(&mut m, starting, size).join("\n");
        assert!(starting.contains("Starting one-off…"), "{starting}");
        assert!(starting.contains("pull stats"), "{starting}");
        assert!(!starting.contains("newline"), "{starting}");
    }
}

#[test]
fn with_no_agents_the_screen_says_how_many_repos_there_are_and_what_can_be_done() {
    for size in SIZES {
        let mut m = fleet(0);
        crate::fixtures::catalogued(&mut m, repos(4));
        let rows = screen(&render(&mut m, size));
        let said = ["4 repos", "n  new agent", "N  one-off", "p  add repos"];
        let at = said.map(|said| rows.iter().position(|row| row.contains(said)));
        let first = at[0].unwrap_or_else(|| panic!("{size:?}: {rows:#?}"));
        let below = [0, 2, 3, 4].map(|rows| Some(first + rows));
        assert_eq!(at, below, "{size:?}: {rows:#?}");
    }
}

fn zoo() -> agent_core::paths::RepoRoot {
    agent_core::paths::RepoRoot::new("/found/zoo".into()).expect("absolute")
}

#[test]
fn with_no_repo_known_the_empty_screen_offers_to_add_one() {
    for size in SIZES {
        let rows = screen(&render(&mut fleet(0), size));
        let at = |said: &str| {
            let found = rows.iter().enumerate().find_map(|(at, row)| {
                let column = row.find(said)?;
                Some((at, row[..column].chars().count()))
            });
            found.unwrap_or_else(|| panic!("{said} at {size:?}: {rows:#?}"))
        };
        let (row, column) = at("No repos yet");
        assert_eq!(at("p  add a repo"), (row + 2, column));
        assert_eq!(at("N  one-off"), (row + 3, column));
        assert!(!rows.join("\n").contains("new agent"), "{rows:#?}");
    }
}

#[test]
fn nothing_says_there_are_no_repos_before_the_first_snapshot() {
    let mut m = crate::fixtures::model("/w");
    let shown = screen(&render(&mut m, (80, 24))).join("\n");
    assert!(shown.contains("Loading…"), "{shown}");
    assert!(!shown.contains("No repos yet"), "{shown}");
    press(&mut m, crossterm::event::KeyCode::Char('p'));
    let shown = screen(&render(&mut m, (80, 24))).join("\n");
    assert!(shown.contains("add a path, or search"), "{shown}");
    assert!(!shown.contains("no match"), "{shown}");
}

#[test]
fn the_empty_picker_says_what_it_takes_by_whether_a_repo_is_known() {
    for size in SIZES {
        for (catalogue, says) in [
            (vec![], "path to a repo, or a folder of them"),
            (vec![zoo()], "add a path, or search"),
        ] {
            let mut m = fleet(0);
            crate::fixtures::catalogued(&mut m, catalogue);
            press(&mut m, crossterm::event::KeyCode::Char('p'));
            let shown = screen(&render(&mut m, size)).join("\n");
            assert!(shown.contains(says), "{size:?}\n{shown}");
            assert!(!shown.contains("no match"), "{size:?}\n{shown}");
        }
    }
}

#[test]
fn the_picker_shows_the_folders_of_a_typed_path_and_their_keys() {
    use crossterm::event::KeyCode;
    for size in SIZES {
        let mut m = fleet(0);
        press(&mut m, KeyCode::Char('p'));
        for c in "/a/re".chars() {
            press(&mut m, KeyCode::Char(c));
        }
        let shown = screen(&render(&mut m, size)).join("\n");
        assert_says(&shown, &["Tab complete", "/a/re"], &shown);
        press(&mut m, KeyCode::Tab);
        let found = Ok(vec!["rep1".into(), "rep2".into()]);
        let read = crate::worker::Msg::FoldersRead {
            text: "/a/re".into(),
            found,
        };
        crate::update::update(&mut m, read);
        let shown = screen(&render(&mut m, size)).join("\n");
        let says = ["▌rep1/", " rep2/", "⏎/Tab complete", "Esc back"];
        assert_says(&shown, &says, &format!("{size:?}"));

        press(&mut m, KeyCode::Esc);
        press(&mut m, KeyCode::Tab);
        let read = crate::worker::Msg::FoldersRead {
            text: "/a/rep".into(),
            found: Err(crate::folders::NoFolders::Unreadable(
                std::io::ErrorKind::NotFound,
            )),
        };
        crate::update::update(&mut m, read);
        let shown = screen(&render(&mut m, size)).join("\n");
        assert_says(&shown, &["/a/ doesn't exist", "Tab complete"], &shown);
        assert!(!shown.contains("⏎ add"), "{shown}");
        assert!(!shown.contains("no match"), "{shown}");
    }
}

/// The picker with the path of a folder typed, and what was found in it.
fn looked_at(at: &std::path::Path, kind: agent_core::discover::SourceKind) -> Model {
    answered(at, Ok(kind))
}

fn answered(
    at: &std::path::Path,
    kind: Result<agent_core::discover::SourceKind, crate::cause::Cause>,
) -> Model {
    let mut m = fleet(0);
    m.home = at.parent().map(Into::into);
    m.config_path = at.with_file_name(".config/agent/config.toml");
    press(&mut m, crossterm::event::KeyCode::Char('p'));
    let text = at.display().to_string();
    crate::update::update(&mut m, crate::worker::Msg::Paste(text));
    let rested = m.clock.after(crate::picker::REST);
    crate::update::tick_at(&mut m, rested);
    let path = at.to_path_buf();
    crate::update::update(&mut m, crate::worker::Msg::LookedAt { path, kind });
    m
}

#[test]
fn the_picker_says_what_is_at_a_typed_path_and_what_adding_it_does() {
    use crate::fixtures::source_at;
    let base = tempfile::tempdir().expect("a temp dir");
    let at = base.path().join("repos");
    let several = source_at(&at, &["org/web", "api"]);
    let neither = source_at(&base.path().join("none"), &[]);
    let mut found = looked_at(&at, several);
    let mut nothing = looked_at(&at, neither);
    for size in SIZES {
        let shown = screen(&render(&mut found, size)).join("\n");
        let says = [
            "▌~/repos  2 repos",
            "Adds the folder to ~/.config/agent/config.toml",
            "⏎ add",
        ];
        assert_says(&shown, &says, &shown);
        let shown = screen(&render(&mut nothing, size)).join("\n");
        assert_says(&shown, &["~/repos  no repo there"], &shown);
        assert!(
            !shown.contains("⏎ add") && !shown.contains("Adds"),
            "{shown}"
        );
    }
}

#[test]
fn a_folder_that_was_not_all_searched_says_so_and_can_be_added() {
    use std::os::unix::fs::PermissionsExt;
    let base = tempfile::tempdir().expect("a temp dir");
    let at = base.path().canonicalize().expect("exists").join("repos");
    crate::fixtures::source_at(&at, &["api", "locked/web"]);
    let locked = at.join("locked");
    let set = |mode| {
        let mode = std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(&locked, mode).expect("sets");
    };
    set(0o000);
    let partly = crate::fixtures::source_at(&at, &[]);
    let unread = crate::fixtures::source_at(&locked, &[]);
    set(0o755);
    let why = "can't read ~/repos/locked: permission denied";
    let shown = screen(&render(&mut looked_at(&at, partly), (80, 24))).join("\n");
    assert_says(
        &shown,
        &["~/repos  1 repo ", why, "Adds the", "⏎ add"],
        &shown,
    );
    assert!(!shown.contains("repos.dirs"), "{shown}");

    let mut m = looked_at(&locked, unread);
    m.home = base.path().canonicalize().ok();
    let shown = screen(&render(&mut m, (80, 24))).join("\n");
    assert_says(&shown, &["~/repos/locked  no repo found", why], &shown);
    assert!(!shown.contains("⏎ add"), "{shown}");
}

#[test]
fn a_path_too_wide_to_search_or_that_git_fails_at_offers_nothing() {
    use agent_core::discover::SourceKind;
    let at = std::path::Path::new("/a/repos");
    let failed = || Err(crate::cause::Cause::message("git: not found".into()));
    for size in SIZES {
        for (kind, says) in [
            (Ok(SourceKind::TooWide), "~/repos  type a folder in it"),
            (failed(), "git: not found"),
        ] {
            let shown = screen(&render(&mut answered(at, kind), size)).join("\n");
            assert_says(&shown, &["~/repos", says], &shown);
            assert!(!shown.contains("⏎"), "{shown}");
            assert!(!shown.contains("no repo"), "{shown}");
        }
    }
}

#[test]
fn what_is_said_of_a_folder_never_hides_the_row_enter_acts_on() {
    use crossterm::event::KeyCode;
    let base = tempfile::tempdir().expect("a temp dir");
    let at = base.path().join("repos");
    let mut m = looked_at(&at, crate::fixtures::source_at(&at, &["api"]));
    let mut effects = press(&mut m, KeyCode::Enter);
    let Some(crate::update::Effect::AddSource(new)) = effects.pop() else {
        panic!("the folder is added");
    };
    let why = "the config can't be written ".repeat(40);
    let failed = crate::worker::SourceAdded {
        folder: new.folder,
        ticket: new.ticket,
        result: Err(crate::cause::Cause::message(why)),
    };
    crate::update::update(&mut m, crate::worker::Msg::SourceAdded(failed));
    let shown = screen(&render(&mut m, (80, 12))).join("\n");
    let says = ["▌~/repos  1 repo", "the config can't be written", "⏎ add"];
    assert_says(&shown, &says, &shown);
    let shown = screen(&render(&mut m, (100, 50))).join("\n");
    assert_says(&shown, &["Adds the folder to"], &shown);
}

#[test]
fn a_look_is_said_to_go_on_only_once_it_takes_a_while() {
    let mut m = fleet(0);
    press(&mut m, crossterm::event::KeyCode::Char('p'));
    crate::update::update(&mut m, crate::worker::Msg::Paste("/a/re".into()));
    let rested = m.clock.after(crate::picker::REST);
    crate::update::tick_at(&mut m, rested);
    let shown = screen(&render(&mut m, (80, 24))).join("\n");
    assert!(!shown.contains("reading"), "{shown}");
    m.clock = m.clock.after(crate::picker::QUIET);
    let shown = screen(&render(&mut m, (80, 24))).join("\n");
    assert!(
        shown.contains(" reading") && !shown.contains("⏎"),
        "{shown}"
    );
}

#[test]
fn with_no_repo_known_the_new_agent_form_asks_for_a_path() {
    use crossterm::event::KeyCode;
    for size in SIZES {
        let mut m = fleet(0);
        press(&mut m, KeyCode::Char('n'));
        press(&mut m, KeyCode::Char('g'));
        let shown = screen(&render(&mut m, size)).join("\n");
        assert!(
            shown.contains("path to a repo, like ~/code/shop"),
            "{shown}"
        );
        assert!(shown.contains("⏎ choose repo"), "{shown}");
    }
}

/// The form with `prompt` in it and the keys in the repo field, over `n`
/// repos.
fn choosing_among(n: usize, prompt: &str) -> Model {
    let mut m = fleet(0);
    crate::fixtures::catalogued(&mut m, repos(n));
    press(&mut m, crossterm::event::KeyCode::Char('n'));
    crate::update::update(&mut m, crate::worker::Msg::Paste(prompt.into()));
    press(&mut m, crossterm::event::KeyCode::BackTab);
    m
}

#[test]
fn the_form_says_how_many_repos_there_are_and_lists_them_under_the_field() {
    use crossterm::event::KeyCode;
    for size in SIZES {
        let context = format!("{size:?}");
        let mut m = fleet(0);
        crate::fixtures::catalogued(&mut m, repos(4));
        press(&mut m, KeyCode::Char('n'));
        let shown = screen(&render(&mut m, size)).join("\n");
        assert_says(&shown, &["repo    choose one of 4"], &context);
        assert!(!shown.contains("zoo0"), "{shown}");

        let mut m = choosing_among(4, "go");
        let shown = screen(&render(&mut m, size)).join("\n");
        let rows = [0, 1, 2, 3].map(|n| format!(" zoo{n}  /found/zoo{n}"));
        assert_says(&shown, &rows.each_ref().map(String::as_str), &context);
        assert_says(&shown, &["↑↓ choose"], &context);
        assert!(!shown.contains('▌') && !shown.contains("⏎"), "{shown}");

        for _ in 0..3 {
            press(&mut m, KeyCode::Down);
        }
        let shown = screen(&render(&mut m, size)).join("\n");
        assert_says(&shown, &["▌zoo2  /found/zoo2", "⏎ create"], &context);
        press(&mut m, KeyCode::Tab);
        let shown = screen(&render(&mut m, size)).join("\n");
        assert_says(&shown, &["repo    zoo2 "], &context);
        assert!(!shown.contains("zoo1"), "{shown}");
    }
}

#[test]
fn with_a_prompt_and_no_repo_the_form_says_to_choose_one() {
    use crossterm::event::KeyCode;
    for size in SIZES {
        for (n, says) in [(4, "choose one of 4"), (1, "choose the repo")] {
            let context = format!("{size:?}");
            let mut m = fleet(0);
            crate::fixtures::catalogued(&mut m, repos(n));
            press(&mut m, KeyCode::Char('n'));
            press(&mut m, KeyCode::Char('g'));
            let shown = screen(&render(&mut m, size)).join("\n");
            assert_says(&shown, &["⏎ choose repo", says], &context);
            press(&mut m, KeyCode::Enter);
            let shown = screen(&render(&mut m, size)).join("\n");
            assert_says(&shown, &["↑↓ choose", " zoo0  /found/zoo0", says], &context);
            assert!(!shown.contains("⏎") && !shown.contains("pick"), "{shown}");
        }
    }
}

#[test]
fn two_clones_of_one_name_read_apart_once_the_repo_field_is_left() {
    use crossterm::event::KeyCode;
    let long = "/found/a/long/way/down/to/where/all/of/the/clones/are/kept";
    for (down, end) in [(1, "/far/zoo"), (2, "/near/zoo")] {
        let mut m = fleet(0);
        let paths = ["far", "near"].map(|at| format!("{long}/{at}/zoo"));
        let found = paths.map(|path| agent_core::paths::RepoRoot::new(path.into()));
        crate::fixtures::catalogued(&mut m, found.map(|repo| repo.expect("absolute")));
        press(&mut m, KeyCode::Char('n'));
        press(&mut m, KeyCode::BackTab);
        for _ in 0..down {
            press(&mut m, KeyCode::Down);
        }
        press(&mut m, KeyCode::Tab);
        let rows = screen(&render(&mut m, (80, 24)));
        let row = rows.iter().find(|row| row.contains("repo    zoo  …"));
        assert!(row.is_some_and(|row| row.contains(end)), "{rows:#?}");
    }
}

#[test]
fn with_nothing_to_name_an_agent_after_the_repo_field_says_enter_goes_on() {
    for size in SIZES {
        let mut m = choosing_among(4, "");
        press(&mut m, crossterm::event::KeyCode::Down);
        let shown = screen(&render(&mut m, size)).join("\n");
        assert_says(&shown, &["⏎/Tab next", "↑↓ choose"], &format!("{size:?}"));
    }
}

#[test]
fn the_chosen_repo_shows_however_little_room_a_long_prompt_leaves() {
    for size in [24, 20, 16, 12, 10, 9, 8].map(|height| (80, height)) {
        let mut m = choosing_among(30, &["line"; 12].join("\n"));
        for _ in 0..10 {
            press(&mut m, crossterm::event::KeyCode::Down);
        }
        let shown = screen(&render(&mut m, size)).join("\n");
        assert_says(&shown, &["▌zoo17", " 10 of 30"], &format!("{size:?}"));
    }
}

#[test]
fn the_picker_shows_repos_under_the_folder_they_come_from() {
    use agent_core::discover::{Searched, SearchedFolder};
    let root = |path: &str| agent_core::paths::RepoRoot::new(path.into()).expect("absolute");
    for size in SIZES {
        let mut m = fleet(2);
        m.home = Some("/home/d".into());
        let searched = vec![
            Searched::Folder(SearchedFolder::new(
                "/home/d/repos".into(),
                "/disk/repos".into(),
                [root("/disk/repos/api"), root("/disk/repos/org/web")],
            )),
            Searched::Repo(root("/disk/dots")),
        ];
        m.catalogue.replace(searched, Vec::new());
        press(&mut m, crossterm::event::KeyCode::Char('p'));
        let rows = screen(&render(&mut m, size));
        let row = |said: &str| {
            let at = rows.iter().position(|row| row.contains(said));
            at.unwrap_or_else(|| panic!("{said} at {size:?}: {rows:#?}"))
        };
        let folder = row("~/repos  2 repos");
        assert_eq!(row("▌api "), folder + 1);
        assert!(!rows[folder + 1].contains("/disk/repos"), "{rows:#?}");
        assert_eq!(row(" web "), folder + 2);
        assert!(rows[folder + 2].contains("/disk/repos/org"), "{rows:#?}");
        assert_eq!(row("elsewhere  "), folder + 3);
        assert!(row(" dots ") > folder + 3);

        press(&mut m, crossterm::event::KeyCode::Char('w'));
        let shown = screen(&render(&mut m, size)).join("\n");
        assert_says(&shown, &["▌web ", "/disk/repos/org"], &format!("{size:?}"));
        assert!(!shown.contains("2 repos"), "{shown}");
    }
}

#[test]
fn a_switcher_with_nothing_to_switch_to_says_so() {
    for size in SIZES {
        for (agents, said) in [(0, true), (2, false)] {
            let mut m = fleet(agents);
            press(&mut m, crossterm::event::KeyCode::Char(' '));
            let shown = screen(&render(&mut m, size)).join("\n");
            assert_eq!(shown.contains("no agents yet"), said, "{size:?}\n{shown}");
        }
    }
}

#[test]
fn no_repo_pushes_no_hint_but_the_repo_pickers_out_of_a_full_footer() {
    for panel in [Focused::Agents, Focused::activity(), Focused::Changes] {
        let footer = |width| {
            let mut m = fleet(10);
            m.set_cursor(Cursor::Entry(name("obs-layout-4")));
            m.panel = panel.clone();
            footer_of(&mut m, (width, 24))
        };
        let wide = footer(400);
        assert!(wide.contains("N one-off"), "{wide}");
        let every = hint_words(&wide).len();
        for width in 80..400 {
            let shown = footer(width);
            if shown.contains("N one-off") {
                assert!(hint_words(&shown).len() + 1 >= every, "{width}: {shown}");
            }
        }
    }
}
