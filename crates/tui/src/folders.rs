//! Completing the folders of a typed path with Tab.

use std::io;
use std::path::{Path, PathBuf};

use agent_core::paths::{RepoRoot, Typed, typed_path_from};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::model::{Model, same_letter, starting};

pub const MOST: usize = 1000;

/// What is known of the folders a field's text could go on to. The field tells
/// [`Folders::follow`] of every change of its text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Folders {
    #[default]
    Unasked,
    Open(Open),
    Without {
        asked: String,
        why: NoFolders,
    },
}

/// What has the field's keys until it is answered or put away.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Open {
    Reading { asked: String },
    Listed(Listed),
}

/// Two or more folders, of which those the text could still go on to are shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    asked: String,
    names: Vec<String>,
    /// Into `names`, of one that is shown.
    chosen: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoFolders {
    NoMatch,
    /// More than [`MOST`] match.
    TooMany,
    Slow,
    /// An earlier read of the directory never came back.
    StillReading,
    Unreadable(io::ErrorKind),
}

/// A read of the folders in `dir` whose name starts as `text` ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderRead {
    pub text: String,
    pub dir: PathBuf,
}

/// What Tab can add to a typed path.
#[derive(Debug, PartialEq, Eq)]
pub enum Completable {
    /// The rest of a name in this directory.
    NameIn(PathBuf),
    /// Only a `/`, after `~`, `.` or `..`.
    Slash,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Pressed {
    /// Nothing, so it is the field's own.
    Passed,
    Taken,
    /// The field's text is this now.
    Wrote(String),
    Asks(FolderRead),
}

/// The directory `text` ends in, as it is typed, and the start of a name in it.
pub fn split(text: &str) -> (&str, &str) {
    let text = text.trim();
    text.split_at(text.rfind('/').map_or(0, |at| at + 1))
}

pub fn completable(text: &str, base: &Path, home: Option<&Path>) -> Option<Completable> {
    let (dir, start) = split(text);
    let whole = dir.is_empty() || start == "..";
    match typed_path_from(if whole { text } else { dir }, base, home)? {
        Typed::Path(_) if whole => Some(Completable::Slash),
        Typed::Path(dir) => Some(Completable::NameIn(dir)),
        Typed::Unsupported | Typed::NoHome => None,
    }
}

/// How far `key` moves in a list under a field.
pub fn choosing(key: &KeyEvent) -> Option<isize> {
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Down => Some(1),
        KeyCode::Up => Some(-1),
        KeyCode::Char('n') if control => Some(1),
        KeyCode::Char('p') if control => Some(-1),
        _ => None,
    }
}

/// Where moving `by` in a list of `len` rows leads, from the ends when none is
/// highlighted.
pub fn stepped(at: Option<usize>, by: isize, len: usize) -> Option<usize> {
    let last = len.checked_sub(1)?;
    Some(match at {
        Some(at) => at.saturating_add_signed(by).min(last),
        None if by < 0 => last,
        None => 0,
    })
}

/// Where `chosen` is in `rows`, first if it was no longer one of them.
pub fn place_of<T: Clone + PartialEq>(rows: &mut Vec<T>, chosen: &T) -> usize {
    rows.iter()
        .position(|row| row == chosen)
        .unwrap_or_else(|| {
            rows.insert(0, chosen.clone());
            0
        })
}

impl Listed {
    /// The names shown under `text`, and which of them is chosen.
    pub fn rows(&self, text: &str) -> (Vec<&str>, usize) {
        let fits = |name: &&String| starting(name, split(text).1).is_some();
        let before = self.names[..self.chosen].iter().filter(fits).count();
        let shown = self.names.iter().filter(fits).map(String::as_str);
        (shown.collect(), before)
    }

    fn step(&mut self, by: isize, text: &str) {
        let fits = |name: &String| starting(name, split(text).1).is_some();
        let to = if by < 0 {
            self.names[..self.chosen].iter().rposition(fits)
        } else {
            let after = self.chosen + 1;
            let next = self.names[after..].iter().position(fits);
            next.map(|at| after + at)
        };
        self.chosen = to.unwrap_or(self.chosen);
    }

    /// Whether any is left to show.
    fn follow(&mut self, text: &str) -> bool {
        let ((dir, start), (read, from)) = (split(text), split(&self.asked));
        let fits = |name: &String| starting(name, start).is_some();
        if dir != read || starting(start, from).is_none() {
            return false;
        }
        if fits(&self.names[self.chosen]) {
            return true;
        }
        let first = self.names.iter().position(fits);
        self.chosen = first.unwrap_or(self.chosen);
        first.is_some()
    }
}

impl Folders {
    pub fn open(&self) -> Option<&Open> {
        match self {
            Self::Open(open) => Some(open),
            Self::Unasked | Self::Without { .. } => None,
        }
    }

    /// Ends what isn't about `text`, which the field has now.
    pub fn follow(&mut self, text: &str) {
        let kept = match self {
            Self::Unasked => true,
            Self::Open(Open::Reading { asked }) | Self::Without { asked, .. } => {
                asked == text.trim()
            }
            Self::Open(Open::Listed(listed)) => listed.follow(text),
        };
        if !kept {
            *self = Self::Unasked;
        }
    }

    pub fn press(&mut self, key: &KeyEvent, text: &str, next: Option<Completable>) -> Pressed {
        let asked = text.trim().to_owned();
        match (&mut *self, key.code) {
            (Self::Open(_), KeyCode::Esc) => {
                *self = Self::Unasked;
                Pressed::Taken
            }
            (Self::Open(Open::Reading { .. }), KeyCode::Tab | KeyCode::Enter) => Pressed::Taken,
            (Self::Open(Open::Listed(listed)), KeyCode::Tab | KeyCode::Enter) => {
                Pressed::Wrote(inside(text, &listed.names[listed.chosen]))
            }
            (Self::Open(open), _) => {
                let Some(by) = choosing(key) else {
                    return Pressed::Passed;
                };
                if let Open::Listed(listed) = open {
                    listed.step(by, text);
                }
                Pressed::Taken
            }
            (Self::Unasked | Self::Without { .. }, KeyCode::Tab) => match next {
                Some(Completable::NameIn(dir)) => {
                    let text = asked.clone();
                    *self = Self::Open(Open::Reading { asked });
                    Pressed::Asks(FolderRead { text, dir })
                }
                Some(Completable::Slash) => Pressed::Wrote(asked + "/"),
                None => Pressed::Passed,
            },
            (Self::Unasked | Self::Without { .. }, _) => Pressed::Passed,
        }
    }

    /// Takes in what was `found` for `asked`, unless that isn't awaited any
    /// more. Gives what the text is to be, if that is another.
    pub fn read(&mut self, asked: String, found: Result<Vec<String>, NoFolders>) -> Option<String> {
        if !matches!(self, Self::Open(Open::Reading { asked: awaited }) if *awaited == asked) {
            return None;
        }
        let why = match found {
            Err(why) => why,
            Ok(names) => match names.as_slice() {
                [] => NoFolders::NoMatch,
                [only] => {
                    *self = Self::Unasked;
                    return Some(inside(&asked, only));
                }
                [first, rest @ ..] => {
                    let common = rest.iter().fold(first.as_str(), |a, b| in_common(a, b));
                    let text = format!("{}{common}", split(&asked).0);
                    let completed = (text != asked).then_some(text);
                    *self = Self::Open(Open::Listed(Listed {
                        asked,
                        names,
                        chosen: 0,
                    }));
                    return completed;
                }
            },
        };
        *self = Self::Without { asked, why };
        None
    }
}

/// A field that takes a repo's name or a path.
#[derive(Debug, Default, Clone)]
pub struct PathField {
    text: String,
    /// The repo taken for what the text says, until that is edited.
    chosen: Option<RepoRoot>,
    folders: Folders,
}

#[derive(Debug, PartialEq, Eq)]
pub enum FieldPress {
    /// Nothing, so it is for whoever has the field.
    Passed,
    Taken,
    Asks(FolderRead),
}

impl PathField {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn chosen(&self) -> Option<&RepoRoot> {
        self.chosen.as_ref()
    }

    pub fn choose(&mut self, repo: RepoRoot) {
        self.chosen = Some(repo);
    }

    pub fn folders(&self) -> &Folders {
        &self.folders
    }

    pub fn completable(&self, m: &Model) -> Option<Completable> {
        completable(self.text(), &m.start_dir, m.home.as_deref())
    }

    pub fn edit(&mut self, change: impl FnOnce(&mut String)) {
        let before = self.text.clone();
        change(&mut self.text);
        if self.text != before {
            self.chosen = None;
            self.folders.follow(&self.text);
        }
    }

    pub fn paste(&mut self, text: &str) {
        self.put_away();
        let typed = text.chars().filter(|c| !c.is_control());
        self.edit(|text| text.extend(typed));
    }

    pub fn put_away(&mut self) {
        self.folders = Folders::Unasked;
    }

    pub fn press(&mut self, key: &KeyEvent, base: &Path, home: Option<&Path>) -> FieldPress {
        let next = completable(self.text(), base, home);
        match self.folders.press(key, &self.text, next) {
            Pressed::Passed => FieldPress::Passed,
            Pressed::Taken => FieldPress::Taken,
            Pressed::Wrote(new) => {
                self.edit(|text| *text = new);
                FieldPress::Taken
            }
            Pressed::Asks(read) => FieldPress::Asks(read),
        }
    }

    pub fn read(&mut self, asked: String, found: Result<Vec<String>, NoFolders>) {
        if let Some(new) = self.folders.read(asked, found) {
            self.edit(|text| *text = new);
        }
    }
}

/// `text` with the name it ends in as `folder`, ready for one in that.
fn inside(text: &str, folder: &str) -> String {
    format!("{}{folder}/", split(text).0)
}

/// The start of `a` that `b` has too, ignoring case.
fn in_common<'a>(a: &'a str, b: &str) -> &'a str {
    let same = a
        .chars()
        .zip(b.chars())
        .take_while(|(a, b)| same_letter(*a, *b));
    &a[..same.map(|(a, _)| a.len_utf8()).sum()]
}
