use super::*;
use crate::discover::SourceKind;
use crate::testing::MemConfigFile;

struct Home {
    _dir: tempfile::TempDir,
    at: PathBuf,
    layout: Layout,
    config: MemConfigFile,
}

impl Home {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("a temp dir");
        let at = dir.path().canonicalize().expect("exists").join("home");
        let layout = Layout::new(at.join("worktrees")).expect("absolute");
        Self {
            _dir: dir,
            at,
            layout,
            config: MemConfigFile::default(),
        }
    }

    fn with(text: &str) -> Self {
        let home = Self::new();
        home.write(text);
        home
    }

    fn write(&self, text: &str) {
        *self.config.text.lock().expect("lock") = Some(text.to_string());
    }

    /// `rel` from the home directory, with a repo in it.
    fn folder(&self, rel: &str) -> Arc<RepoFolder> {
        let path = self.at.join(rel);
        std::fs::create_dir_all(path.join("repo/.git")).expect("creates");
        match SourceKind::of(&path, Some(&self.at), &self.layout) {
            SourceKind::Folder(folder) => Arc::new(folder),
            other => panic!("{other:?}"),
        }
    }

    fn add(&self, folder: &Arc<RepoFolder>) -> Result<Saved, AddError> {
        add_source(&self.config, Some(&self.at), &self.layout, folder)
    }

    fn sources(&self) -> Sources {
        read(&self.config, Some(&self.at)).expect("reads").sources
    }

    fn text(&self) -> String {
        let text = self.config.text().expect("reads");
        text.expect("written")
    }
}

#[test]
fn only_the_entry_is_written_whatever_the_layout() {
    for (before, after) in [
        ("", "[repos]\ndirs = [\"~/new\"]\n"),
        (
            "[keys] # mine\nnav = 'ctrl-g'",
            "[keys] # mine\nnav = 'ctrl-g'\n\n[repos]\ndirs = [\"~/new\"]\n",
        ),
        (
            "[repos] # where\n# none yet\n\n[theme]\naccent = 'red'\n",
            "[repos] # where\ndirs = [\"~/new\"]\n# none yet\n\n[theme]\naccent = 'red'\n",
        ),
        ("[repos]", "[repos]\ndirs = [\"~/new\"]"),
        ("repos = {}\n", "repos = { dirs = [\"~/new\"] }\n"),
        ("repos.dirs = []\n", "repos.dirs = [\"~/new\"]\n"),
        (
            "[repos]\ndirs   = [ '/b',\"/a\" ] # two, sorted\n\n# end\n",
            "[repos]\ndirs   = [ \"~/new\", '/b',\"/a\" ] # two, sorted\n\n# end\n",
        ),
        (
            "[repos]\ndirs = ['/a',]\n",
            "[repos]\ndirs = [\"~/new\", '/a',]\n",
        ),
        (
            "[repos]\ndirs = [\n    # work, mostly\n    '/b',\n    '/a', # last\n]\n[keys]\n",
            "[repos]\ndirs = [\n    \"~/new\",\n    # work, mostly\n    '/b',\n    '/a', # last\n]\n[keys]\n",
        ),
        (
            "[repos]\ndirs = [\n '/a' # c\n , ]\n",
            "[repos]\ndirs = [\n \"~/new\",\n '/a' # c\n , ]\n",
        ),
        (
            "[repos]\ndirs = [ # one, only\n\t'/a'\n]\n",
            "[repos]\ndirs = [ \"~/new\", # one, only\n\t'/a'\n]\n",
        ),
        (
            "[repos]\ndirs = [\n  # none, yet\n]\n",
            "[repos]\ndirs = [\n  \"~/new\",\n  # none, yet\n]\n",
        ),
        (
            "[repos]\r\ndirs = [\r\n  '/a',\r\n]\r\n",
            "[repos]\r\ndirs = [\r\n  \"~/new\",\r\n  '/a',\r\n]\r\n",
        ),
    ] {
        let home = Home::with(before);
        let saved = home.add(&home.folder("new")).expect("adds");
        assert_eq!(home.text(), after, "{before:?}");
        assert_eq!(saved.entry, SavedEntry::Added);
        assert_eq!(saved.sources, home.sources());
        assert_eq!(saved.sources.dirs().first(), Some(&home.at.join("new")));
    }
}

#[test]
fn a_folder_is_added_when_there_is_no_config() {
    let home = Home::new();
    home.add(&home.folder("new")).expect("adds");
    assert_eq!(home.text(), "[repos]\ndirs = [\"~/new\"]\n");
}

#[test]
fn a_folder_outside_the_home_directory_is_written_in_full() {
    let home = Home::with("");
    let folder = home.folder("../srv/it's \"code\"");
    home.add(&folder).expect("adds");
    assert_eq!(home.sources().dirs(), [folder.path()]);
    assert!(!home.text().contains('~'));
}

#[test]
fn a_covered_folder_writes_nothing_however_its_entry_reaches_it() {
    let home = Home::new();
    let folder = home.folder("src/work");
    std::fs::create_dir_all(home.at.join("links")).expect("creates");
    for link in ["link", "links/src"] {
        std::os::unix::fs::symlink(home.at.join("src"), home.at.join(link)).expect("links");
    }
    let full = home.at.join("src/work").display().to_string();
    for entry in [
        "~/src/work",
        "~/src/work/",
        &full,
        "~/link/work",
        "~/src",
        "~/links",
    ] {
        let text = format!("[repos]\ndirs = ['{entry}']\n");
        home.write(&text);
        let saved = home.add(&folder).expect("reads");
        let entry = home.sources().dirs()[0].clone();
        assert_eq!(saved.entry, SavedEntry::Covered(entry));
        assert_eq!(home.text(), text);
    }
}

#[test]
fn a_listed_folder_is_covered_whatever_a_search_of_it_finds() {
    let home = Home::new();
    let folder = home.folder("src");
    let text = "[repos]\ndirs = ['~/src']\n";
    home.write(text);
    std::fs::remove_dir_all(home.at.join("src")).expect("removes");
    std::fs::create_dir(home.at.join("src")).expect("creates");
    let saved = home.add(&folder).expect("reads");
    assert_eq!(saved.entry, SavedEntry::Covered(home.at.join("src")));
    assert_eq!(home.text(), text);
}

#[test]
fn a_folder_an_entry_doesnt_search_is_added() {
    for (entry, folder) in [
        ("~/src", "src/.hidden"),
        ("~/src", "src/a/b/c/d"),
        ("~/src/repo", "src"),
        ("~/sr", "src"),
    ] {
        let home = Home::with(&format!("[repos]\ndirs = ['{entry}']\n"));
        let saved = home.add(&home.folder(folder)).expect("adds");
        assert_eq!(saved.entry, SavedEntry::Added, "{folder} under {entry}");
    }
}

#[test]
fn a_config_that_doesnt_parse_is_left_alone() {
    for text in ["[repos\n", "[repos]\ndirs = 'src'\n", "[theme]\nnope = 1\n"] {
        let home = Home::with(text);
        let err = home.add(&home.folder("new")).expect_err("refuses");
        assert!(
            matches!(err, AddError::Read(ReadError::Parse { .. })),
            "{err}"
        );
        assert_eq!(home.text(), text);
    }
}

#[test]
fn a_folder_the_config_would_read_back_as_another_is_refused() {
    let home = Home::with("# mine\n");
    let err = home.add(&home.folder("new ")).expect_err("refuses");
    assert!(matches!(err, AddError::Unwritable { .. }), "{err}");
    assert_eq!(home.text(), "# mine\n");
}

#[test]
fn a_folder_that_went_since_it_was_looked_at_is_refused() {
    let home = Home::with("# mine\n");
    let folder = home.folder("new");
    std::fs::remove_dir_all(folder.path()).expect("removes");
    let err = home.add(&folder).expect_err("refuses");
    assert!(matches!(err, AddError::Gone(_)), "{err}");
    assert_eq!(home.text(), "# mine\n");
}

#[test]
fn setting_default_harness_splices_every_table_shape_and_preserves_other_bytes() {
    let id = |s: &str| s.parse::<crate::ports::HarnessId>().expect("id");
    for (before, target, expected) in [
        ("", "agy", "[harness]\ndefault = \"agy\"\n"),
        (
            "[theme]\naccent = \"red\"\n",
            "agy",
            "[theme]\naccent = \"red\"\n\n[harness]\ndefault = \"agy\"\n",
        ),
        (
            "[harness]\ndefault = \"claude\"\n",
            "agy",
            "[harness]\ndefault = \"agy\"\n",
        ),
        (
            "[harness.claude]\npermission_mode = \"auto\"\n",
            "agy",
            "[harness]\ndefault = \"agy\"\n\n[harness.claude]\npermission_mode = \"auto\"\n",
        ),
        (
            "[repos]\ndirs = [\"~/repos\"]\n\n[harness.claude]\npermission_mode = \"auto\"\n",
            "agy",
            "[repos]\ndirs = [\"~/repos\"]\n\n[harness]\ndefault = \"agy\"\n\n[harness.claude]\npermission_mode = \"auto\"\n",
        ),
        ("[harness]\n", "agy", "[harness]\ndefault = \"agy\"\n"),
        (
            "harness.claude.permission_mode = \"auto\"\n",
            "agy",
            "harness.default = \"agy\"\nharness.claude.permission_mode = \"auto\"\n",
        ),
    ] {
        let out = with_default_harness(before, &format!("\"{target}\"")).expect("splices");
        assert_eq!(out, expected, "before={before:?}");
        let parsed = Config::parse(&out, Some(Path::new("/home/u"))).expect("parses");
        assert_eq!(parsed.harnesses.default_harness(), Some(&id(target)));
    }
    let inline = with_default_harness("harness = { claude = {} }\n", "\"agy\"").expect("inline");
    let parsed = Config::parse(&inline, None).expect("parses");
    assert_eq!(parsed.harnesses.default_harness(), Some(&id("agy")));
}
