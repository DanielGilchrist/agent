//! A path typed in the repo picker, and adding the folder of repos at it.

use super::*;
use crate::fixtures::{fleet, searched, source_at};
use crate::picker::REST;

/// With the path in `text` being looked at.
fn typed(text: &str) -> Model {
    let mut m = fleet(0);
    press(&mut m, KeyCode::Char('p'));
    assert!(update(&mut m, Msg::Paste(text.into())).is_empty());
    looks_after(&mut m, REST);
    m
}

/// What is looked at when `rest` passes with no key pressed.
fn looks_after(m: &mut Model, rest: Duration) -> Vec<PathBuf> {
    let looks = tick_at(m, m.clock.after(rest)).into_iter();
    looks
        .filter_map(|effect| match effect {
            Effect::LookAt(path) => Some(path),
            _ => None,
        })
        .collect()
}

fn press(m: &mut Model, code: KeyCode) -> Vec<Effect> {
    update(m, key(code))
}

fn answer(m: &mut Model, path: &Path, kind: SourceKind) {
    let path = path.to_path_buf();
    let kind = Ok(kind);
    assert!(update(m, Msg::LookedAt { path, kind }).is_empty());
}

fn verb(m: &Model) -> Option<&'static str> {
    let Overlay::Picker(picker) = &m.overlay else {
        panic!("the picker is open");
    };
    picked(picker, &picks(m, picker)).map(|(_, pick)| pick.verb())
}

/// A folder of two repos that was found at the typed path and `⏎` pressed on.
fn adding() -> (tempfile::TempDir, Model, Ticket, Arc<RepoFolder>) {
    let dir = tempfile::tempdir().expect("a temp dir");
    let at = dir.path().canonicalize().expect("exists");
    let mut m = typed(&at.display().to_string());
    answer(&mut m, &at, source_at(&at, &["org/web", "api"]));
    assert_eq!(verb(&m), Some("add"));
    let (ticket, folder) = asked(press(&mut m, KeyCode::Enter));
    assert_eq!(folder.path(), at);
    (dir, m, ticket, folder)
}

fn asked(mut effects: Vec<Effect>) -> (Ticket, Arc<RepoFolder>) {
    match effects.pop() {
        Some(Effect::AddSource(NewSource { ticket, folder })) if effects.is_empty() => {
            (ticket, folder)
        }
        _ => panic!("the folder is added and nothing else"),
    }
}

fn answered(ticket: Ticket, folder: &Arc<RepoFolder>, result: Result<SavedEntry, Cause>) -> Msg {
    let folder = Arc::clone(folder);
    Msg::SourceAdded(SourceAdded {
        folder,
        ticket,
        result,
    })
}

fn status(m: &Model) -> &str {
    m.status.as_ref().map_or("", |status| &status.text)
}

#[test]
fn a_path_is_looked_at_once_and_only_when_typing_rests() {
    let mut m = fleet(0);
    press(&mut m, KeyCode::Char('p'));
    let short = REST.saturating_sub(Duration::from_millis(1));
    for c in "code/shop".chars() {
        assert!(press(&mut m, KeyCode::Char(c)).is_empty());
        assert!(looks_after(&mut m, short).is_empty(), "on the way, at {c}");
    }
    let shop = m.start_dir.join("code/shop");
    assert_eq!(looks_after(&mut m, REST), [shop]);
    press(&mut m, KeyCode::Char('/'));
    assert!(looks_after(&mut m, REST).is_empty(), "the same one");

    let mut m = fleet(0);
    press(&mut m, KeyCode::Char('p'));
    update(&mut m, Msg::Paste("shop".into()));
    assert!(looks_after(&mut m, REST).is_empty(), "a name is no path");
}

#[test]
fn enter_waits_for_the_answer_about_the_text_there_is_now() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let at = dir.path().canonicalize().expect("exists");
    let mut m = typed(&at.display().to_string());
    assert_eq!(verb(&m), None);
    assert!(press(&mut m, KeyCode::Enter).is_empty());

    press(&mut m, KeyCode::Char('x'));
    answer(&mut m, &at, source_at(&at, &["api"]));
    assert_eq!(verb(&m), None, "it is about what was typed before");
    assert!(press(&mut m, KeyCode::Enter).is_empty());
    assert!(matches!(m.overlay, Overlay::Picker(_)));
}

#[test]
fn enter_on_a_repo_lists_it_and_leaves_the_config_alone() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let at = dir.path().canonicalize().expect("exists").join("api");
    let mut m = typed(&at.display().to_string());
    std::fs::create_dir_all(at.join(".git")).expect("creates");
    answer(&mut m, &at, source_at(&at, &[]));
    assert_eq!(verb(&m), Some("add"));
    let effects = press(&mut m, KeyCode::Enter);
    assert!(matches!(effects.as_slice(), [Effect::Job(Job::ListRepo(dir))] if *dir == at));
    assert!(matches!(m.overlay, Overlay::None));
}

#[test]
fn enter_does_nothing_where_no_repo_was_found() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let at = dir.path();
    let mut m = typed(&at.display().to_string());
    answer(&mut m, at, source_at(at, &[]));
    assert_eq!(verb(&m), None);
    assert!(press(&mut m, KeyCode::Enter).is_empty());
    assert!(matches!(m.overlay, Overlay::Picker(_)));
}

#[test]
fn a_folder_that_was_added_shows_in_the_box_on_its_first_repo() {
    let (_dir, mut m, ticket, folder) = adding();
    assert!(matches!(m.overlay, Overlay::Picker(_)), "until it is saved");
    assert_eq!(verb(&m), None);
    assert!(press(&mut m, KeyCode::Enter).is_empty(), "it is asked once");
    m.home = folder.path().parent().map(Path::to_path_buf);
    let name = folder.path().file_name().expect("a name").display();
    let old = RepoRoot::new("/old/aa".into()).expect("absolute");
    let searched = vec![searched("/old", [old]), Searched::Folder(folder.searched())];
    let warnings = Vec::new();
    update(&mut m, Msg::Catalogue { searched, warnings });
    update(&mut m, answered(ticket, &folder, Ok(SavedEntry::Added)));
    let Overlay::Picker(picker) = &m.overlay else {
        panic!("the box stays");
    };
    assert_eq!(picker.field.text(), "");
    let rows = picks(&m, picker);
    let chosen = picked(picker, &rows).and_then(|(_, pick)| pick.repo());
    assert_eq!(chosen, folder.repos().next());
    assert_eq!(status(&m), format!("added ~/{name}, 2 repos"));
}

#[test]
fn a_covered_folder_leaves_the_box_open_and_says_which_entry_has_it() {
    let (_dir, mut m, ticket, folder) = adding();
    let around = folder.path().parent().expect("a parent").to_path_buf();
    let covered = |by: &Path| Ok(SavedEntry::Covered(by.into()));
    update(&mut m, answered(ticket, &folder, covered(&around)));
    assert!(matches!(&m.overlay, Overlay::Picker(p) if p.field.text().is_empty()));
    let (path, around) = (folder.path().display(), around.display());
    assert_eq!(status(&m), format!("{around} already includes {path}"));
    update(&mut m, answered(ticket, &folder, covered(folder.path())));
    assert_eq!(status(&m), format!("{path} is already listed"));
}

#[test]
fn a_folder_that_was_not_added_keeps_the_box_and_can_be_tried_again() {
    let (_dir, mut m, ticket, folder) = adding();
    let failed = |ticket| answered(ticket, &folder, Err(Cause::message("no".into())));
    assert!(update(&mut m, failed(ticket)).is_empty());
    assert_eq!((verb(&m), status(&m)), (Some("add"), ""));

    let (again, _) = asked(press(&mut m, KeyCode::Enter));
    update(&mut m, failed(ticket));
    assert_eq!(verb(&m), None, "that is about the first try");
    press(&mut m, KeyCode::Esc);
    update(&mut m, failed(again));
    assert_eq!(status(&m), "no", "said without the box");
}

#[test]
fn a_box_with_another_text_stays_when_the_folder_was_added() {
    let (_dir, mut m, ticket, folder) = adding();
    press(&mut m, KeyCode::Char('x'));
    update(&mut m, answered(ticket, &folder, Ok(SavedEntry::Added)));
    assert!(matches!(m.overlay, Overlay::Picker(_)));
    assert!(status(&m).starts_with("added "));
}

#[test]
fn no_repo_is_known_to_be_missing_until_the_catalogue_was_read() {
    let mut m = fleet(0);
    m.catalogue = crate::catalogue::Catalogue::default();
    assert!(!m.no_repo_known());
    let (searched, warnings) = (Vec::new(), Vec::new());
    update(&mut m, Msg::Catalogue { searched, warnings });
    assert!(m.no_repo_known());
}

#[test]
fn a_second_answer_about_a_path_leaves_a_folder_being_added_as_it_is() {
    let (dir, mut m, ticket, folder) = adding();
    let nothing = source_at(&dir.path().join("none"), &[]);
    answer(&mut m, folder.path(), nothing);
    let failed = answered(ticket, &folder, Err(Cause::message("no".into())));
    update(&mut m, failed);
    assert_eq!(verb(&m), Some("add"), "the try is still the box's");
}

fn repo(path: &str) -> RepoRoot {
    RepoRoot::new(path.into()).expect("absolute")
}

#[test]
fn a_catalogue_that_arrives_leaves_the_repo_that_was_chosen_in_the_box() {
    for (down, to) in [(0, "/found/m"), (1, "/found/n")] {
        let mut m = fleet(0);
        press(&mut m, KeyCode::Char('p'));
        crate::fixtures::catalogued(&mut m, [repo("/found/m"), repo("/found/n")]);
        update(&mut m, Msg::Resize);
        for _ in 0..down {
            press(&mut m, KeyCode::Down);
        }
        let found = ["/found/a", "/found/m", "/found/n"].map(repo);
        let searched = vec![searched("/found", found)];
        let warnings = Vec::new();
        update(&mut m, Msg::Catalogue { searched, warnings });
        let effects = press(&mut m, KeyCode::Enter);
        let listed = |effects: &[Effect]| match effects {
            [Effect::Job(Job::ListRepo(dir))] => dir.clone(),
            _ => panic!("a repo is listed"),
        };
        assert_eq!(listed(&effects), Path::new(to));
    }
}

#[test]
fn enter_focuses_a_repo_of_a_config_folder_also_by_its_path() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let at = dir.path().canonicalize().expect("exists").join("api");
    std::fs::create_dir_all(at.join(".git")).expect("creates");
    let mut m = fleet(0);
    let known = RepoRoot::new(at.clone()).expect("absolute");
    crate::fixtures::catalogued(&mut m, [known]);
    press(&mut m, KeyCode::Char('p'));
    assert_eq!(verb(&m), Some("focus"));
    update(&mut m, Msg::Paste(at.display().to_string()));
    looks_after(&mut m, REST);
    answer(&mut m, &at, source_at(&at, &[]));
    assert_eq!(verb(&m), Some("focus"));
    let effects = press(&mut m, KeyCode::Enter);
    assert!(matches!(effects.as_slice(), [Effect::Job(Job::ListRepo(dir))] if *dir == at));
}
