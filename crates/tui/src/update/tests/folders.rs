//! Tab in a typed path, in the box `M` opens, the form `n` opens and the repo
//! picker.

use super::*;
use crate::fixtures::fleet_doing;
use crate::folders::{FolderRead, Folders, NoFolders, Open};
use crate::moving::To;

#[derive(Clone, Copy, Debug)]
enum In {
    Move,
    Form,
    Picker,
}

fn typed(at: In, text: &str) -> Model {
    let mut m = fleet_doing(8, &[("stats", Some("pull stats"))]);
    m.home = Some("/home/d".into());
    m.set_cursor(Cursor::Entry(name("stats")));
    match at {
        In::Move => press(&mut m, KeyCode::Char('M')),
        In::Form => {
            press(&mut m, KeyCode::Char('n'));
            type_text(&mut m, "go");
            press(&mut m, KeyCode::BackTab)
        }
        In::Picker => press(&mut m, KeyCode::Char('p')),
    };
    type_text(&mut m, text);
    m
}

fn press(m: &mut Model, code: KeyCode) -> Vec<Effect> {
    update(m, key(code))
}

fn text(m: &Model) -> &str {
    match &m.overlay {
        Overlay::Move(open) => open.text.as_str(),
        Overlay::New(form) => form.repo.text(),
        Overlay::Picker(picker) => picker.field.text(),
        _ => panic!("a field is open"),
    }
}

fn folders(m: &Model) -> &Folders {
    match &m.overlay {
        Overlay::Move(open) => &open.folders,
        Overlay::New(form) => form.repo.folders(),
        Overlay::Picker(picker) => picker.field.folders(),
        _ => panic!("a field is open"),
    }
}

fn is_reading(m: &Model) -> bool {
    matches!(folders(m), Folders::Open(Open::Reading { .. }))
}

fn why(m: &Model) -> NoFolders {
    match folders(m) {
        Folders::Without { why, .. } => *why,
        other => panic!("a reason there are none: {other:?}"),
    }
}

fn names(m: &Model) -> (Vec<&str>, &str) {
    let Folders::Open(Open::Listed(listed)) = folders(m) else {
        panic!("folders to choose from: {:?}", folders(m));
    };
    let (names, at) = listed.rows(text(m));
    let chosen = names[at];
    (names, chosen)
}

fn asks(m: &mut Model) -> FolderRead {
    let mut effects = press(m, KeyCode::Tab);
    match effects.pop() {
        Some(Effect::ReadFolders(read)) if effects.is_empty() => read,
        _ => panic!("one read"),
    }
}

fn answer(m: &mut Model, text: &str, found: Result<&[&str], NoFolders>) {
    let found = found.map(|names| names.iter().map(ToString::to_string).collect());
    let text = text.into();
    assert!(update(m, Msg::FoldersRead { text, found }).is_empty());
}

/// Presses Tab and has `found` read for it.
fn tab(m: &mut Model, found: &[&str]) {
    let read = asks(m);
    answer(m, &read.text, Ok(found));
}

const EVERY: [In; 3] = [In::Move, In::Form, In::Picker];

#[test]
fn tab_goes_as_far_as_the_folders_agree_then_lists_them_and_typing_narrows() {
    for at in EVERY {
        let mut m = typed(at, "~/r");
        let read = asks(&mut m);
        assert_eq!((read.dir, read.text.as_str()), ("/home/d/".into(), "~/r"));
        assert!(press(&mut m, KeyCode::Tab).is_empty(), "asked already");
        answer(&mut m, "~/r", Ok(&["Reports", "Repos", "Repos-old"]));
        assert_eq!(text(&m), "~/Repo", "{at:?}");
        assert_eq!(
            names(&m),
            (vec!["Reports", "Repos", "Repos-old"], "Reports")
        );

        type_text(&mut m, "S");
        assert_eq!(names(&m), (vec!["Repos", "Repos-old"], "Repos"));
        press(&mut m, KeyCode::Down);
        press(&mut m, KeyCode::Down);
        assert_eq!(names(&m).1, "Repos-old");
        press(&mut m, KeyCode::Up);
        assert_eq!(names(&m).1, "Repos");
        assert!(press(&mut m, KeyCode::Tab).is_empty());
        assert_eq!(text(&m), "~/Repos/", "the one moved to");
        assert_eq!(*folders(&m), Folders::Unasked);
    }
}

#[test]
fn a_folder_that_is_alone_is_completed_as_the_disk_has_it() {
    for at in EVERY {
        for (start, read_in, found, to) in [
            ("~/doc", "/home/d/", "Documents", "~/Documents/"),
            ("/s", "/", "srv", "/srv/"),
            ("/srv/", "/srv/", "a b", "/srv/a b/"),
            ("~/.c", "/home/d/", ".config", "~/.config/"),
        ] {
            let mut m = typed(at, start);
            let read = asks(&mut m);
            assert_eq!(read.dir, PathBuf::from(read_in), "{start}");
            answer(&mut m, start, Ok(&[found]));
            assert_eq!(text(&m), to, "{at:?}");
        }
        for (start, to) in [("~", "~/"), ("..", "../"), (".", "./"), ("~/..", "~/../")] {
            let mut m = typed(at, start);
            assert!(press(&mut m, KeyCode::Tab).is_empty());
            assert_eq!(text(&m), to, "{at:?}");
        }
    }
}

#[test]
fn enter_starts_nothing_while_folders_are_read_or_listed() {
    for at in EVERY {
        let mut m = typed(at, "~/rep");
        asks(&mut m);
        assert!(press(&mut m, KeyCode::Enter).is_empty(), "{at:?}: reading");
        assert!(is_reading(&m));
        answer(&mut m, "~/rep", Ok(&["reports", "repos"]));
        assert!(press(&mut m, KeyCode::Enter).is_empty(), "{at:?}: listed");
        assert_eq!(text(&m), "~/reports/");
    }
    let mut m = typed(In::Move, "~/reports/");
    assert!(press(&mut m, KeyCode::Enter).is_empty(), "needs a name");
    type_text(&mut m, "new");
    let effects = press(&mut m, KeyCode::Enter);
    assert!(matches!(
        effects.as_slice(),
        [Effect::Job(Job::PlanMove { to, .. })] if to.as_path() == Path::new("/home/d/reports/new")
    ));
}

#[test]
fn escape_puts_the_folders_away_and_the_path_can_be_used_as_it_is() {
    for at in EVERY {
        for found in [None, Some(["reports", "repos"].as_slice())] {
            let mut m = typed(at, "~/rep");
            asks(&mut m);
            if let Some(found) = found {
                answer(&mut m, "~/rep", Ok(found));
            }
            let kept = text(&m).to_owned();
            press(&mut m, KeyCode::Esc);
            assert_eq!(*folders(&m), Folders::Unasked);
            answer(&mut m, &kept, Ok(&["repos"]));
            assert_eq!(text(&m), kept, "a late answer is dropped");
            press(&mut m, KeyCode::Esc);
            assert!(matches!(m.overlay, Overlay::None), "{at:?}");
        }
    }
    let mut m = typed(In::Move, "~/rep");
    tab(&mut m, &["reports", "repos"]);
    press(&mut m, KeyCode::Esc);
    let effects = press(&mut m, KeyCode::Enter);
    assert!(matches!(
        effects.as_slice(),
        [Effect::Job(Job::PlanMove { .. })]
    ));
}

#[test]
fn a_check_says_the_only_reason_a_path_cannot_be_used() {
    let mut m = typed(In::Move, "/no/x");
    asks(&mut m);
    let missing = NoFolders::Unreadable(std::io::ErrorKind::NotFound);
    answer(&mut m, "/no/x", Err(missing));
    assert_eq!(why(&m), missing);
    assert_eq!(press(&mut m, KeyCode::Enter).len(), 1, "it is checked");
    press(&mut m, KeyCode::Esc);
    assert_eq!(*folders(&m), Folders::Unasked);
}

#[test]
fn an_answer_about_another_text_changes_nothing() {
    for at in EVERY {
        let mut m = typed(at, "~/r");
        asks(&mut m);
        type_text(&mut m, "x");
        answer(&mut m, "~/r", Ok(&["repos"]));
        assert_eq!((text(&m), folders(&m)), ("~/rx", &Folders::Unasked));
        asks(&mut m);
        answer(&mut m, "~/r", Ok(&["repos"]));
        assert!(text(&m) == "~/rx" && is_reading(&m));
        answer(&mut m, "~/rx", Err(NoFolders::NoMatch));
        assert_eq!(why(&m), NoFolders::NoMatch);
        type_text(&mut m, "y");
        assert_eq!(*folders(&m), Folders::Unasked, "said of what was asked");
    }
}

#[test]
fn folders_read_for_a_longer_start_or_another_directory_are_not_listed() {
    for at in EVERY {
        let mut m = typed(at, "~/re");
        tab(&mut m, &["red", "repos"]);
        press(&mut m, KeyCode::Backspace);
        assert_eq!((text(&m), folders(&m)), ("~/r", &Folders::Unasked));
    }
    let mut m = typed(In::Move, "~/re");
    tab(&mut m, &["red", "repos"]);
    press(&mut m, KeyCode::Left);
    press(&mut m, KeyCode::Left);
    update(&mut m, Msg::Paste("x/".into()));
    assert_eq!((text(&m), folders(&m)), ("~/x/re", &Folders::Unasked));
}

#[test]
fn completing_a_folder_ends_the_list_it_was_chosen_from() {
    for at in EVERY {
        for complete in [KeyCode::Tab, KeyCode::Enter] {
            let mut m = typed(at, "~/r");
            tab(&mut m, &["reports", "repos"]);
            press(&mut m, KeyCode::Down);
            assert!(press(&mut m, complete).is_empty());
            assert_eq!(text(&m), "~/repos/", "{at:?}");
            press(&mut m, KeyCode::Backspace);
            assert_eq!((text(&m), folders(&m)), ("~/repos", &Folders::Unasked));
        }
    }
}

#[test]
fn tab_takes_the_chosen_folder_without_moving_to_it_first() {
    for at in EVERY {
        let mut m = typed(at, "~/r");
        tab(&mut m, &["reports", "repos"]);
        assert!(press(&mut m, KeyCode::Tab).is_empty(), "reads nothing");
        assert_eq!(text(&m), "~/reports/", "{at:?}");
    }
}

#[test]
fn arrows_and_control_n_and_p_choose_in_every_list() {
    let pairs = [
        (KeyCode::Down, KeyCode::Up, KeyModifiers::NONE),
        (
            KeyCode::Char('n'),
            KeyCode::Char('p'),
            KeyModifiers::CONTROL,
        ),
    ];
    for at in EVERY {
        for (down, up, held) in pairs {
            let mut m = typed(at, "~/r");
            tab(&mut m, &["reports", "repos"]);
            for (code, chosen) in [(down, "repos"), (down, "repos"), (up, "reports")] {
                update(&mut m, key_with(code, held));
                assert_eq!(names(&m).1, chosen, "{at:?}");
            }

            let mut m = typed(at, "zo");
            let repo = |path: &str| RepoRoot::new(path.into()).expect("absolute");
            crate::fixtures::catalogued(&mut m, vec![repo("/far/zoo"), repo("/near/zoo")]);
            update(&mut m, Msg::Resize);
            let chosen = |m: &Model| match &m.overlay {
                Overlay::Move(open) => open.rows(m).1.expect("highlighted"),
                Overlay::New(form) => m.derive(form).repos.at.expect("highlighted"),
                Overlay::Picker(picker) => {
                    picked(picker, &picks(m, picker)).expect("highlighted").0
                }
                _ => panic!("a field is open"),
            };
            for (code, to) in [(down, 1), (up, 0)] {
                update(&mut m, key_with(code, held));
                assert_eq!(chosen(&m), to, "{at:?}");
            }
        }
    }
}

#[test]
fn a_path_with_no_dot_or_tilde_is_completed_where_enter_takes_it_for_one() {
    for at in EVERY {
        let mut m = typed(at, "docs/n");
        assert_eq!(asks(&mut m).dir, m.start_dir.join("docs"), "{at:?}");
        let mut m = typed(at, "~bob/x");
        assert!(press(&mut m, KeyCode::Tab).is_empty(), "{at:?}");
        assert_eq!(*folders(&m), Folders::Unasked);
    }
}

#[test]
fn an_answer_that_changes_nothing_leaves_the_caret() {
    let mut m = typed(In::Move, "~/rep");
    press(&mut m, KeyCode::Left);
    tab(&mut m, &["rep-old", "reports"]);
    let Overlay::Move(open) = &m.overlay else {
        panic!("the box is open");
    };
    assert_eq!((open.text.as_str(), open.text.caret()), ("~/rep", 4));
}

#[test]
fn tab_on_a_name_writes_the_path_of_the_repo_that_is_chosen_and_nothing_for_a_new_one() {
    let mut m = typed(In::Move, "zo");
    let far = RepoRoot::new("/home/d/far/zoo".into()).expect("absolute");
    crate::fixtures::catalogued(&mut m, vec![far.clone()]);
    assert!(press(&mut m, KeyCode::Tab).is_empty());
    assert_eq!(text(&m), "zo", "a new repo is chosen");
    press(&mut m, KeyCode::Down);
    assert!(press(&mut m, KeyCode::Tab).is_empty());
    assert_eq!(text(&m), "~/far/zoo");
    let Overlay::Move(open) = &m.overlay else {
        panic!("the box is open");
    };
    assert_eq!(open.rows(&m), (vec![To::Repo(far)], Some(0)));
}

#[test]
fn leaving_the_forms_repo_field_drops_its_folders_and_what_was_asked() {
    let leave = [
        (KeyCode::BackTab, KeyModifiers::NONE),
        (KeyCode::Char('e'), KeyModifiers::CONTROL),
    ];
    for (code, held) in leave {
        for found in [None, Some(["reports", "repos"].as_slice())] {
            let mut m = typed(In::Form, "~/r");
            asks(&mut m);
            if let Some(found) = found {
                answer(&mut m, "~/r", Ok(found));
            }
            let kept = text(&m).to_owned();
            update(&mut m, key_with(code, held));
            assert_eq!(*folders(&m), Folders::Unasked);
            answer(&mut m, "~/r", Ok(&["repos"]));
            assert_eq!((text(&m), folders(&m)), (&*kept, &Folders::Unasked));
        }
    }
}

#[test]
fn tab_drops_the_error_of_the_text_it_completes() {
    let mut m = typed(In::Form, "~/r");
    if let Overlay::New(form) = &mut m.overlay {
        form.error = Some(Cause::message("nothing there".into()));
    }
    asks(&mut m);
    let Overlay::New(form) = &m.overlay else {
        panic!("the form is open");
    };
    assert!(form.error.is_none());
}

#[test]
fn tab_leaves_the_picker_open_when_there_is_no_path_to_complete() {
    let mut m = typed(In::Picker, "zo");
    assert!(press(&mut m, KeyCode::Tab).is_empty());
    assert_eq!((text(&m), folders(&m)), ("zo", &Folders::Unasked));
}

#[test]
fn a_relative_path_is_what_enter_uses_in_the_form() {
    let m = typed(In::Form, "code/shop");
    let shop = m.start_dir.join("code/shop");
    let Overlay::New(form) = &m.overlay else {
        panic!("the form is open");
    };
    assert_eq!(m.derive(form).repo_input, RepoInput::Checking(shop));
}

#[test]
fn a_path_pasted_into_the_picker_is_typed_on_one_line_and_ends_its_folders() {
    let mut m = typed(In::Picker, "");
    update(&mut m, Msg::Paste("~/code/\tshop\n".into()));
    assert_eq!(text(&m), "~/code/shop");

    for found in [None, Some(["reports", "repos"].as_slice())] {
        let mut m = typed(In::Picker, "~/rep");
        asks(&mut m);
        if let Some(found) = found {
            answer(&mut m, "~/rep", Ok(found));
        }
        let pasted = format!("{}s", text(&m));
        update(&mut m, Msg::Paste("s".into()));
        assert_eq!((text(&m), folders(&m)), (&*pasted, &Folders::Unasked));
    }
}
