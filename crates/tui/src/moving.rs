//! What `M` opens, and the moves it began.

use std::path::{Path, PathBuf};

use agent_core::model::Snapshot;
use agent_core::names::SessionName;
use agent_core::ops::{DestinationError, MovePlan, typed_destination};

use crate::cause::Cause;
use crate::model::{Mention, Model, Ticket};
use crate::typed::Message;

pub struct MoveBox {
    pub name: SessionName,
    pub text: Message,
    /// Where a name alone goes, as of when it opened.
    pub usual: Option<PathBuf>,
    pub stage: Stage,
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
    pub fn new(m: &Model, name: SessionName, refused: Option<Cause>) -> Self {
        Self {
            name,
            text: Message::default(),
            usual: m
                .snapshot()
                .and_then(Snapshot::usual_parent)
                .map(Path::to_path_buf),
            stage: Stage::Typing { refused },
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

    /// Does nothing while the text is being checked or is planned. A change
    /// drops the refusal of what it was.
    pub fn write(&mut self, change: impl FnOnce(&mut Message)) {
        let Stage::Typing { refused } = &mut self.stage else {
            return;
        };
        if self.text.changed_by(change) {
            *refused = None;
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
