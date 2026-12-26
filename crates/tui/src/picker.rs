//! The repo picker's field, and what is at the path typed in it.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_core::contents::plural;
use agent_core::discover::{RepoFolder, SourceKind, Warning};
use agent_core::paths::{RepoRoot, Typed, typed_path_from};

use crate::cause::Cause;
use crate::folders::PathField;
use crate::model::Ticket;

/// How long typing rests before the path is looked at, so none on the way to it
/// is searched.
pub const REST: Duration = Duration::from_millis(300);

/// How long a look goes on before it is said, so typing doesn't flicker.
pub const QUIET: Duration = Duration::from_millis(200);

#[derive(Debug, Default)]
pub struct RepoPicker {
    pub field: PathField,
    /// Of the field's text, once [`RepoPicker::follow`] was told of a change.
    at: At,
    /// The first row shown when it was last drawn.
    pub offset: usize,
}

/// What the field's text stands for.
#[derive(Debug, Default)]
pub enum At {
    #[default]
    Name,
    Unusable(Unusable),
    Path {
        path: PathBuf,
        is: Is,
    },
}

/// Why a typed path can't be looked at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unusable {
    /// `~user/...`.
    UserHome,
    /// `~` with no home directory set.
    NoHome,
}

#[derive(Debug)]
pub enum Is {
    /// To be looked at then.
    Due(Instant),
    Awaited {
        since: Instant,
    },
    Repo(RepoRoot),
    Folder {
        folder: Arc<RepoFolder>,
        adding: Adding,
    },
    Unsearched(Warning),
    TooWide,
    Neither,
    Failed(Cause),
}

/// How far saving a folder in the config got.
#[derive(Debug)]
pub enum Adding {
    Unasked,
    Asked(Ticket),
    Failed(Cause),
}

impl RepoPicker {
    pub fn at(&self) -> &At {
        &self.at
    }

    /// Takes in what the text has come to be.
    pub fn follow(&mut self, base: &Path, home: Option<&Path>, now: Instant) {
        self.at = match typed_path_from(self.field.text(), base, home) {
            Some(Typed::Path(typed)) => {
                if matches!(&self.at, At::Path { path, .. } if *path == typed) {
                    return;
                }
                At::Path {
                    path: typed,
                    is: Is::Due(now + REST),
                }
            }
            Some(Typed::Unsupported) => At::Unusable(Unusable::UserHome),
            Some(Typed::NoHome) => At::Unusable(Unusable::NoHome),
            None => At::Name,
        };
    }

    /// The path to look at, once typing has rested.
    pub fn due(&mut self, now: Instant) -> Option<PathBuf> {
        if let At::Path { path, is } = &mut self.at
            && let Is::Due(at) = *is
            && at <= now
        {
            *is = Is::Awaited { since: now };
            return Some(path.clone());
        }
        None
    }

    /// Takes in what is at `looked_at`, unless that isn't awaited any more.
    pub fn seen(&mut self, looked_at: &Path, kind: Result<SourceKind, Cause>) {
        if let At::Path { path, is } = &mut self.at
            && path == looked_at
            && matches!(is, Is::Awaited { .. })
        {
            *is = match kind {
                Ok(SourceKind::Repo(root)) => Is::Repo(root),
                Ok(SourceKind::Folder(folder)) => Is::Folder {
                    folder: Arc::new(folder),
                    adding: Adding::Unasked,
                },
                Ok(SourceKind::Unsearched(why)) => Is::Unsearched(why),
                Ok(SourceKind::TooWide) => Is::TooWide,
                Ok(SourceKind::Neither) => Is::Neither,
                Err(why) => Is::Failed(why),
            };
        }
    }

    /// The folder to save under `ticket`, unless it is being saved.
    pub fn ask(&mut self, ticket: Ticket) -> Option<Arc<RepoFolder>> {
        match &mut self.at {
            At::Path {
                is:
                    Is::Folder {
                        folder,
                        adding: adding @ (Adding::Unasked | Adding::Failed(_)),
                    },
                ..
            } => {
                *adding = Adding::Asked(ticket);
                Some(Arc::clone(folder))
            }
            At::Name | At::Unusable(_) | At::Path { .. } => None,
        }
    }

    pub fn adding(&mut self) -> Option<&mut Adding> {
        match &mut self.at {
            At::Path {
                is: Is::Folder { adding, .. },
                ..
            } => Some(adding),
            At::Name | At::Unusable(_) | At::Path { .. } => None,
        }
    }
}

pub fn count_of(folder: &RepoFolder) -> String {
    plural(folder.count(), "repo", "repos")
}
