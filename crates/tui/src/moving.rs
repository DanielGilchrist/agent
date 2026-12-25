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

    /// What the text can mean, the new repo first. There is none where the user
    /// has a repo already, or while the text ends in a `/`, which still needs
    /// a name.
    pub fn rows(&self, m: &Model) -> Vec<To> {
        let typed = self.text.as_str().trim();
        if typed.is_empty() {
            return Vec::new();
        }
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

    /// Why the chosen `row` was or would be refused. Only a new repo is.
    pub fn refusal(&self, m: &Model, row: Option<&To>) -> Option<Cause> {
        match row {
            Some(To::NewRepo(_)) => self.never_new(m).or_else(|| match &self.stage {
                Stage::Typing { refused } => refused.clone(),
                Stage::Checking { .. } | Stage::Planned(_) => None,
            }),
            Some(To::Repo(_)) | None => None,
        }
    }

    /// Which of `rows` `⏎` takes.
    pub fn index(&self, rows: &[To]) -> usize {
        let chosen = self.chosen.as_ref();
        let at = rows.iter().position(|row| Some(row) == chosen);
        at.unwrap_or(0)
    }

    pub fn step(&mut self, m: &Model, by: isize) {
        let mut rows = self.rows(m);
        let last = rows.len().saturating_sub(1);
        let to = self.index(&rows).saturating_add_signed(by).min(last);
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
