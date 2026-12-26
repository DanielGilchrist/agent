//! What `M` opens, and the moves it began.

use std::path::{Path, PathBuf};

use agent_core::model::Snapshot;
use agent_core::names::SessionName;
use agent_core::ops::{DestinationError, Error, MovePlan, typed_destination};
use agent_core::paths::{RepoRoot, typed_path_from};
use agent_core::predecessor::Predecessor;

use crate::cause::Cause;
use crate::folders::{Completable, Folders, completable};
use crate::model::{Mention, Model, Ticket, repo_matches};
use crate::typed::Message;

pub struct MoveBox {
    pub from: Predecessor,
    pub text: Message,
    /// The row last moved to since the text changed.
    chosen: Option<To>,
    pub folders: Folders,
    /// Where a name alone goes, as of when it opened.
    pub usual: Option<PathBuf>,
    pub stage: Stage,
}

/// A row under the field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum To {
    NewRepo(PathBuf),
    /// A repo the user has, where another agent goes on from this one.
    Repo(RepoRoot),
}

impl To {
    /// What Tab makes of a text that isn't [`MoveBox::completable`] while this
    /// is chosen: the path of the repo, which means that one wherever it is.
    pub fn completion(&self, m: &Model) -> Option<String> {
        match self {
            Self::Repo(repo) => Some(crate::view::shown_path(repo.path(), m.home.as_deref())),
            Self::NewRepo(_) => None,
        }
    }
}

/// What `⏎` does in the box while it is being typed in.
pub enum Enter {
    /// Works out what moving to this new repo would do. `refused` is why that
    /// was refused when last asked.
    Plan {
        to: PathBuf,
        refused: Option<Cause>,
    },
    /// Opens the form for another agent in this repo.
    Continue(RepoRoot),
    Refused(Cause),
    Nothing,
}

pub enum Stage {
    Typing {
        /// Why what is typed was refused, until it is edited.
        refused: Option<Cause>,
    },
    /// Working out what the move would do, which is answered for `ticket`.
    Checking {
        to: PathBuf,
        ticket: Ticket,
    },
    Planned(MovePlan),
}

impl MoveBox {
    pub fn new(m: &Model, from: Predecessor) -> Self {
        Self {
            from,
            text: Message::default(),
            chosen: None,
            folders: Folders::default(),
            usual: m
                .snapshot()
                .and_then(Snapshot::usual_parent)
                .map(Path::to_path_buf),
            stage: Stage::Typing { refused: None },
        }
    }

    pub fn destination(&self, m: &Model) -> Result<PathBuf, DestinationError> {
        typed_destination(
            self.text.as_str(),
            &m.start_dir,
            m.home.as_deref(),
            self.usual.as_deref(),
        )
    }

    /// What the text can mean, the new repo first, and every repo the user has
    /// while it is empty. There is no new one where the user has a repo already,
    /// or while the text ends in a `/`, which still needs a name.
    pub fn rows(&self, m: &Model) -> Vec<To> {
        let typed = self.text.as_str().trim();
        let repos = |query| repo_matches(m.snapshot(), &m.catalogue, query).into_iter();
        let to = self.destination(m).ok();
        let there = repos("").find(|repo| Some(repo.path()) == to.as_deref());
        let new = to.filter(|_| !typed.ends_with('/')).map(To::NewRepo);
        let first = there.clone().map(To::Repo).or(new);
        let others = repos(typed).filter(|repo| Some(repo) != there.as_ref());
        first.into_iter().chain(others.map(To::Repo)).collect()
    }

    /// Why no new repo can be made of this agent, whatever is typed.
    pub fn never_new(&self, m: &Model) -> Option<Cause> {
        let name = self.from.name();
        (m.own_session.as_ref() == Some(&name)).then(|| Cause::of(&Error::OwnSession(name)))
    }

    pub fn enter(&self, m: &Model) -> Enter {
        let rows = self.rows(m);
        let at = self.index(&rows);
        self.enter_on(m, at.and_then(|at| rows.into_iter().nth(at)))
    }

    /// What [`MoveBox::enter`] is with `row` highlighted.
    pub fn enter_on(&self, m: &Model, row: Option<To>) -> Enter {
        match row {
            Some(To::NewRepo(to)) => match (self.never_new(m), &self.stage) {
                (Some(why), _) => Enter::Refused(why),
                (None, Stage::Typing { refused }) => Enter::Plan {
                    to,
                    refused: refused.clone(),
                },
                (None, Stage::Checking { .. } | Stage::Planned(_)) => {
                    Enter::Plan { to, refused: None }
                }
            },
            Some(To::Repo(repo)) => Enter::Continue(repo),
            None => Enter::Nothing,
        }
    }

    /// Which of `rows` is highlighted, and so taken by `⏎`. None of them until
    /// one is moved to or something is typed.
    pub fn index(&self, rows: &[To]) -> Option<usize> {
        let chosen = self.chosen.as_ref();
        let at = rows.iter().position(|row| Some(row) == chosen);
        let typed = !self.text.as_str().trim().is_empty();
        at.or_else(|| (typed && !rows.is_empty()).then_some(0))
    }

    pub fn step(&mut self, m: &Model, by: isize) {
        let mut rows = self.rows(m);
        let last = rows.len().saturating_sub(1);
        let to = match self.index(&rows) {
            Some(at) => at.saturating_add_signed(by).min(last),
            None if by < 0 => last,
            None => 0,
        };
        self.chosen = (!rows.is_empty()).then(|| rows.swap_remove(to));
    }

    pub fn completable(&self, m: &Model) -> Option<Completable> {
        completable(self.text.as_str(), |text| {
            typed_path_from(text, &m.start_dir, m.home.as_deref())
        })
    }

    pub fn replace(&mut self, text: &str) {
        self.write(|old| *old = text.into());
    }

    /// Does nothing while the text is being checked or is planned. A change
    /// drops the refusal of what it was, and the row chosen.
    pub fn write(&mut self, change: impl FnOnce(&mut Message)) {
        let Stage::Typing { refused } = &mut self.stage else {
            return;
        };
        if self.text.changed_by(change) {
            *refused = None;
            self.chosen = None;
            self.folders.follow(self.text.as_str());
        }
    }

    pub fn paste(&mut self, text: &str) {
        let line: String = text.chars().filter(|c| !c.is_control()).collect();
        self.write(|text| text.insert_str(&line));
    }
}

pub struct Moving {
    pub from: SessionName,
    pub to: SessionName,
    /// Kept, since its title goes with its folder.
    pub called: Mention,
    pub ticket: Ticket,
}

/// The moves that haven't been answered, in the order they run.
#[derive(Default)]
pub struct Moves(Vec<Moving>);

impl Moves {
    pub fn add(&mut self, moving: Moving) {
        self.0.push(moving);
    }

    pub fn all(&self) -> &[Moving] {
        &self.0
    }

    /// What the agents go by, where they were and where they will be.
    pub fn names(&self) -> impl Iterator<Item = &SessionName> {
        self.0.iter().flat_map(|moving| [&moving.from, &moving.to])
    }

    pub fn answer(&mut self, ticket: Ticket) -> Option<Moving> {
        let at = self.0.iter().position(|moving| moving.ticket == ticket)?;
        Some(self.0.remove(at))
    }

    /// What to say while quitting waits for them.
    pub fn finishing(&self) -> Option<String> {
        match self.0.as_slice() {
            [] => None,
            [only] => Some(format!("finishing move of {}", only.called.ongoing())),
            [_, _, ..] => Some(format!("finishing {} moves…", self.0.len())),
        }
    }
}
