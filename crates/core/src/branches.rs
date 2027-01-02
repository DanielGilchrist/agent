use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroUsize;

use crate::model::Worktree;
use crate::names::BranchName;
use crate::revision::CommitSha;

/// A repository's worktrees: the main checkout and the linked ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoWorktrees {
    pub main: Worktree,
    pub linked: Vec<Worktree>,
}

/// What a worktree has checked out.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Checkout {
    Branch(BranchName),
    /// A detached HEAD, as its short sha.
    Detached(String),
}

impl Checkout {
    /// The branch or short sha.
    pub fn head(&self) -> &str {
        match self {
            Self::Branch(branch) => branch.as_str(),
            Self::Detached(sha) => sha,
        }
    }
}

/// The branch a repo's others are made from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trunk {
    /// Origin's default branch.
    OnOrigin(RemoteBranch),
    /// Origin's isn't known, so `main` and `master` are both taken for it.
    Assumed,
}

impl Trunk {
    pub fn is(&self, branch: &BranchName) -> bool {
        match self {
            Self::OnOrigin(default) => default.name() == branch,
            Self::Assumed => matches!(branch.as_str(), "main" | "master"),
        }
    }
}

impl From<Option<RemoteBranch>> for Trunk {
    fn from(default: Option<RemoteBranch>) -> Self {
        default.map_or(Self::Assumed, Self::OnOrigin)
    }
}

/// A branch a [`Vcs`](crate::ports::Vcs) found in the repo's local refs, and the commit it was
/// at. Only `Vcs` implementations should construct one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalBranch {
    name: BranchName,
    tip: CommitSha,
}

impl LocalBranch {
    pub fn found(name: BranchName, tip: CommitSha) -> Self {
        Self { name, tip }
    }

    pub fn name(&self) -> &BranchName {
        &self.name
    }

    pub fn tip(&self) -> &CommitSha {
        &self.tip
    }
}

/// Where a local branch's commits also are. The first that fits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backing {
    RemoteGone,
    Merged,
    /// Nothing was done on it since it was created.
    New,
    Unpushed(Unpushed),
    Pushed,
}

/// Commits of a branch that only this machine has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unpushed {
    Never,
    Commits(NonZeroUsize),
}

/// A repo's branches and which is its trunk, read together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoRefs {
    trunk: Trunk,
    branches: Branches,
}

impl RepoRefs {
    /// `default` is origin's default branch, which isn't known when
    /// `branches` don't have it.
    pub fn new(branches: Branches, default: Option<&BranchName>) -> Self {
        let mut on_origin = branches.on_origin.iter();
        let default = on_origin.find(|b| Some(b.name()) == default).cloned();
        Self {
            trunk: default.into(),
            branches,
        }
    }

    pub fn trunk(&self) -> &Trunk {
        &self.trunk
    }

    pub fn branches(&self) -> &Branches {
        &self.branches
    }
}

/// The branches a repo's refs name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Branches {
    pub local: Vec<LocalBranch>,
    pub on_origin: Vec<RemoteBranch>,
    /// The local ones with commits that neither a remote nor the trunk has. In
    /// a repo with nothing on origin, none is [`Unpushed::Never`].
    pub unpushed: BTreeMap<BranchName, Unpushed>,
    /// The local ones checked out in any worktree.
    pub in_worktrees: BTreeSet<BranchName>,
}

/// A branch a [`Vcs`](crate::ports::Vcs) found on origin, and the commit it was at when last
/// fetched. Only `Vcs` implementations should construct one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteBranch {
    name: BranchName,
    tip: CommitSha,
}

impl RemoteBranch {
    pub fn found(name: BranchName, tip: CommitSha) -> Self {
        Self { name, tip }
    }

    pub fn name(&self) -> &BranchName {
        &self.name
    }

    pub fn tip(&self) -> &CommitSha {
        &self.tip
    }
}

/// What a new agent starts from, which has a commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Base {
    /// Origin's.
    DefaultBranch(RemoteBranch),
    /// The main checkout's.
    Head,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorktreeStart {
    /// Detached.
    DefaultBase(Base),
    Branch(LocalBranch),
    /// A new local branch tracking origin's.
    TrackRemote(RemoteBranch),
    /// A local branch at origin's, tracking nothing: the remote-tracking
    /// branch is a fetched pull request head, which no push could update.
    /// An old local branch of that name is reset to it.
    AtRemote(RemoteBranch),
}

/// Whether a branch is known to have existed before a worktree was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchAge {
    /// Its reflog has an entry from before the worktree's own first one.
    PredatesWorktree,
    /// Nothing proves it: the reflogs that would were never written or have
    /// expired, or say it came later.
    Unproven,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchState {
    Missing,
    /// No commits ahead of the default base, or pushed to its own remote
    /// branch which has since been deleted (merged with auto-delete).
    Safe,
    Unmerged {
        ahead: NonZeroUsize,
    },
    /// Its upstream branch was deleted (often: merged with auto-delete), but
    /// commits after the last push can't be ruled out.
    UpstreamGone {
        ahead: NonZeroUsize,
    },
    /// There's no default base to compare against.
    Unknown,
}
