use std::collections::BTreeSet;
use std::num::NonZeroUsize;
use std::path::PathBuf;

use crate::names::{BranchName, PullRequest, WebLink};

use crate::process::CommandError;
use crate::revision::CommitSha;

/// `pr/N`: the local name a pull request's head is reviewed under.
pub fn pull_request_branch(number: u64) -> BranchName {
    format!("pr/{number}")
        .parse()
        .unwrap_or_else(|_| unreachable!("pr/<digits> is a valid branch name"))
}

/// The pull request `branch` reviews, when it is a [`pull_request_branch`].
pub fn reviewed_pull_request(branch: &BranchName) -> Option<u64> {
    let digits = branch.as_str().strip_prefix("pr/")?;
    let number: u64 = digits.parse().ok()?;
    (number.to_string() == digits).then_some(number)
}

/// Where a pull request's commits live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequestHead {
    pub branch: BranchName,
    /// Opened from a fork, so `branch` names nothing on origin.
    pub cross_repository: bool,
}

impl PullRequestHead {
    /// What checking out pull request `number` fetches. The branch it fills
    /// is the one an agent reviewing the pull request is on.
    pub fn fetch(&self, number: u64) -> Fetch {
        if self.cross_repository {
            Fetch::PullRequest(number)
        } else {
            Fetch::Branch(self.branch.clone())
        }
    }
}

/// Whether an open pull request is ready for review or still a draft.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Maturity {
    Ready,
    Draft,
}

/// Whether a pull request is still open, and how it stopped being.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullRequestState {
    Open(Maturity),
    Merged(HeadSince),
    Closed(HeadSince),
}

/// What became of a pull request's head branch once it was merged or closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeadSince {
    /// Deleted.
    Gone,
    /// Still at the commit it was at then.
    Unmoved,
    /// Pushed to again, as a long-lived branch is.
    Moved,
}

impl PullRequestState {
    pub fn is_open(self) -> bool {
        matches!(self, Self::Open(_))
    }
}

/// Rolled-up CI check state on a pull request's head commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChecksRollup {
    Passing,
    Failing,
    Pending,
    /// The forge has one the user may not read.
    Forbidden,
}

/// Review decision reported by the forge for a pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewDecision {
    Approved,
    ChangesRequested,
    ReviewRequired,
}

/// Outcome of one individual CI check or status context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckState {
    Passing,
    Failing,
    Pending,
    Neutral,
}

/// One CI check run or commit status context on a pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullCheck {
    pub name: String,
    pub state: CheckState,
    pub url: Option<WebLink>,
    pub summary: Option<String>,
}

/// One review thread on a pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewThread {
    pub path: Option<PathBuf>,
    pub line: Option<usize>,
    pub author: String,
    pub body: String,
    pub url: Option<WebLink>,
    pub resolved: bool,
}

/// What was read of a list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Partial<T> {
    pub read: Vec<T>,
    /// How many were given that made nothing.
    pub malformed: usize,
    pub rest: Rest,
}

/// What wasn't given of a list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rest {
    None,
    /// More than is asked for.
    Capped(NonZeroUsize),
    /// Asking for more failed. `unread` can be 0, since what failed can be a
    /// page past as many as the list said it had.
    Failed {
        unread: usize,
        why: String,
    },
}

impl Rest {
    pub fn capped(unread: usize) -> Self {
        NonZeroUsize::new(unread).map_or(Self::None, Self::Capped)
    }
}

impl<T> Partial<T> {
    pub fn whole(read: Vec<T>) -> Self {
        Self {
            read,
            malformed: 0,
            rest: Rest::None,
        }
    }

    /// How many the list has.
    pub fn total(&self) -> usize {
        let unread = match &self.rest {
            Rest::None => 0,
            Rest::Capped(unread) => unread.get(),
            Rest::Failed { unread, .. } => *unread,
        };
        self.read.len() + self.malformed + unread
    }

    /// Why the rest couldn't be read.
    pub fn failure(&self) -> Option<&str> {
        match &self.rest {
            Rest::Failed { why, .. } => Some(why),
            Rest::None | Rest::Capped(_) => None,
        }
    }
}

impl<T> Default for Partial<T> {
    fn default() -> Self {
        Self::whole(Vec::new())
    }
}

/// The checks on the one page that is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Checks {
    Listed {
        read: Vec<PullCheck>,
        /// How many more the pull request has, those that made no check
        /// included.
        left_out: usize,
    },
    /// The user may not read them.
    Forbidden,
}

impl Checks {
    pub fn read(&self) -> &[PullCheck] {
        match self {
            Self::Listed { read, .. } => read,
            Self::Forbidden => &[],
        }
    }
}

impl Default for Checks {
    fn default() -> Self {
        Self::Listed {
            read: Vec::new(),
            left_out: 0,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PullChecks {
    pub checks: Checks,
    pub threads: Partial<ReviewThread>,
}

/// The pull request opened from a branch an agent is on: its open one if it
/// has one, else its newest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchPullRequest {
    pub pr: PullRequest,
    pub head: PullRequestHead,
    /// The commit the forge has the head at.
    pub head_sha: CommitSha,
    pub base: Option<BranchName>,
    pub state: PullRequestState,
    pub checks: Option<ChecksRollup>,
    pub review: Option<ReviewDecision>,
    pub title: String,
    pub url: WebLink,
    /// The forge's page for the stack it is in.
    pub stack: Option<WebLink>,
}

impl BranchPullRequest {
    /// The branch an agent checked out for it is on.
    pub fn local_branch(&self) -> BranchName {
        self.head.fetch(self.pr.number).branch()
    }
}

/// Why a repo's pull requests couldn't be listed, by what would change it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Unlisted {
    /// The forge's tool isn't installed.
    NoTool,
    /// The repo isn't hosted on the forge.
    NotHosted,
    /// The forge's tool isn't signed in.
    Unauthenticated,
    /// The forge couldn't be asked: offline or slow.
    Unreachable,
    /// The forge was asked too much.
    RateLimited,
    /// The forge has no such repo, or doesn't let the user see it.
    NoAccess,
    /// The forge answered with something that couldn't be read.
    Unreadable,
}

#[derive(Debug, thiserror::Error)]
#[error("{error}")]
pub struct ListError {
    pub kind: Unlisted,
    #[source]
    pub error: CommandError,
}

/// What the forge said of the branches it was asked about.
#[derive(Debug, Default)]
pub struct Heard {
    /// The branches it was answered about.
    pub about: BTreeSet<BranchName>,
    pub found: Vec<BranchPullRequest>,
    /// Why it wasn't about all of them.
    pub failed: Option<ListError>,
}

/// What to fetch from origin, and the remote-tracking branch it lands in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fetch {
    /// The branch itself, into `origin/<branch>`.
    Branch(BranchName),
    /// A pull request's head, by the `refs/pull/N/head` ref GitHub keeps
    /// on the base repo, into `origin/pr/N`. A fork's branch has no name
    /// of its own on origin, and one it shares with a base branch would
    /// be the wrong code.
    PullRequest(u64),
}

impl Fetch {
    /// The remote-tracking branch the fetch fills.
    pub fn branch(&self) -> BranchName {
        match self {
            Self::Branch(branch) => branch.clone(),
            Self::PullRequest(number) => pull_request_branch(*number),
        }
    }
}
