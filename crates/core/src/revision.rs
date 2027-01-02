//! Commits, and the ranges of them a diff or a log is read over.

use std::fmt;
use std::str::FromStr;

use crate::branches::{LocalBranch, RemoteBranch};
use crate::names::BranchName;

/// A commit's whole object name, SHA-1 or SHA-256, in lowercase hex.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CommitSha(String);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("'{0}' is not a full commit sha")]
pub struct InvalidSha(String);

impl CommitSha {
    const SHORT: usize = 7;

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Enough of it to show. It may name several commits, so it is never
    /// given to git.
    pub fn short(&self) -> &str {
        &self.0[..Self::SHORT]
    }
}

impl FromStr for CommitSha {
    type Err = InvalidSha;

    fn from_str(s: &str) -> Result<Self, InvalidSha> {
        let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
        if matches!(s.len(), 40 | 64) && s.bytes().all(hex) {
            Ok(Self(s.into()))
        } else {
            Err(InvalidSha(s.into()))
        }
    }
}

impl fmt::Display for CommitSha {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    pub sha: CommitSha,
    /// The first line of its message, empty when it has none.
    pub subject: String,
}

/// What a branch's work is read against. Made only from a branch a
/// [`Vcs`](crate::ports::Vcs) found.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BranchBase(BaseRef);

/// The ref a [`BranchBase`] is at.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum BaseRef {
    OnOrigin(BranchName),
    Local(BranchName),
}

impl BranchBase {
    pub fn at(&self) -> &BaseRef {
        &self.0
    }

    pub fn branch(&self) -> &BranchName {
        match &self.0 {
            BaseRef::OnOrigin(branch) | BaseRef::Local(branch) => branch,
        }
    }
}

impl From<&LocalBranch> for BranchBase {
    fn from(branch: &LocalBranch) -> Self {
        Self(BaseRef::Local(branch.name().clone()))
    }
}

impl From<&RemoteBranch> for BranchBase {
    fn from(branch: &RemoteBranch) -> Self {
        Self(BaseRef::OnOrigin(branch.name().clone()))
    }
}

impl fmt::Display for BranchBase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self(BaseRef::OnOrigin(branch)) => write!(f, "origin/{branch}"),
            Self(BaseRef::Local(branch)) => branch.fmt(f),
        }
    }
}

/// What the local branch `head` has on top of `base`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BranchRange {
    pub base: BranchBase,
    pub head: BranchName,
}

impl fmt::Display for BranchRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}..{}", self.base, self.head)
    }
}

/// The committed work a diff shows.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DiffRange {
    /// Since `head` forked from `base`.
    Branch(BranchRange),
    /// Against its first parent, or against nothing for a root commit.
    Commit(CommitSha),
}

/// A range as it was read: the base of a branch is the one that was used.
/// Only [`Vcs`](crate::ports::Vcs) implementations should construct one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadRange(DiffRange);

impl ReadRange {
    pub fn found(range: DiffRange) -> Self {
        Self(range)
    }

    pub fn range(&self) -> &DiffRange {
        &self.0
    }
}

impl fmt::Display for DiffRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Branch(range) => range.fmt(f),
            Self::Commit(sha) => sha.fmt(f),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_whole_lowercase_hex_name_is_a_commit_sha() {
        let whole = "0123456789abcdef0123456789abcdef01234567";
        let sha: CommitSha = whole.parse().expect("parses");
        assert_eq!((sha.as_str(), sha.short()), (whole, "0123456"));
        assert!("a".repeat(64).parse::<CommitSha>().is_ok());
        for bad in [
            "",
            "0123456",
            "HEAD",
            "--output=/tmp/x",
            &"g".repeat(40),
            &"A".repeat(40),
        ] {
            assert!(bad.parse::<CommitSha>().is_err(), "{bad}");
        }
    }
}
