use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::activity::{
    Activity, AgentId, Current, InConversation, Launched, MainEvent, Move, Reported, Run, Standing,
    TaskId, ToolId, TranscriptRef,
};
use crate::command;
use crate::contents::own_repo::Stage;
use crate::contents::{FileNumber, NestedRepo, Unsaved};
use crate::conversation::OwnConversation;
use crate::model::{self, Group, Head, Presence, Running, Worktree};
use crate::names::{
    BranchName, GivenTitle, HostName, NameLimit, Prompt, PullRequest, SessionName, WebLink,
};
use crate::paths::{AgentWorktree, RepoRoot, Searchable};
use crate::predecessor::Inheritance;
use crate::process::{CommandError, LaunchSpec};
use crate::revision::{BranchBase, BranchRange, Commit, CommitSha, DiffRange, ReadRange};
use crate::sentence::Sentence;
use crate::size::TermSize;
use crate::tenancy::{Deletable, DeletableSession, OwnName};

/// A repository's worktrees: the main checkout and the linked ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoWorktrees {
    pub main: Worktree,
    pub linked: Vec<Worktree>,
}

/// A worktree's work since it forked from what it is compared with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeFacts {
    /// Commits on top of the fork point.
    pub ahead: usize,
    /// Commits on the base since the fork point.
    pub behind: usize,
    /// Committed, uncommitted and untracked changes since the fork point.
    pub changed: Vec<Change>,
    /// The files with uncommitted state, counted against the last commit.
    pub pending: Vec<Change>,
    /// What the fork point is measured against, and from where.
    pub compared: Compared,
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

/// What a checkout's work was read against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Compared {
    /// The local branch the base is a remote copy of: `main` on `origin/main`.
    Trunk {
        branch: BranchName,
        base: BranchBase,
    },
    Branch {
        branch: BranchName,
        base: BranchBase,
    },
    Detached {
        sha: String,
        base: BranchBase,
    },
    /// Nothing to compare with.
    NoBase {
        checkout: Checkout,
    },
}

impl Compared {
    pub fn of(checkout: Checkout, base: Option<BranchBase>) -> Self {
        let Some(base) = base else {
            return Self::NoBase { checkout };
        };
        match checkout {
            Checkout::Detached(sha) => Self::Detached { sha, base },
            Checkout::Branch(branch) if branch == *base.branch() => Self::Trunk { branch, base },
            Checkout::Branch(branch) => Self::Branch { branch, base },
        }
    }

    pub fn checkout(&self) -> Checkout {
        self.branch().map_or_else(
            || Checkout::Detached(self.head().to_string()),
            |branch| Checkout::Branch(branch.clone()),
        )
    }

    /// The branch or short sha the checkout is at.
    pub fn head(&self) -> &str {
        match self {
            Self::Trunk { branch, .. } | Self::Branch { branch, .. } => branch.as_str(),
            Self::Detached { sha, .. } => sha,
            Self::NoBase { checkout } => checkout.head(),
        }
    }

    pub fn branch(&self) -> Option<&BranchName> {
        match self {
            Self::Trunk { branch, .. }
            | Self::Branch { branch, .. }
            | Self::NoBase {
                checkout: Checkout::Branch(branch),
            } => Some(branch),
            Self::Detached { .. }
            | Self::NoBase {
                checkout: Checkout::Detached(_),
            } => None,
        }
    }

    pub fn base(&self) -> Option<&BranchBase> {
        match self {
            Self::Trunk { base, .. } | Self::Branch { base, .. } | Self::Detached { base, .. } => {
                Some(base)
            }
            Self::NoBase { .. } => None,
        }
    }
}

/// A file changed since the fork point.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub path: PathBuf,
    pub kind: ChangeKind,
}

/// A file git tracks has line counts and a state. One it doesn't has no
/// diff, so all its lines are additions, counted from the file itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Untracked { added: Added },
    Tracked { lines: Lines, state: TrackedState },
}

/// What reading an untracked file gave.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Added {
    Counted(usize),
    Binary,
    /// Not read: too big for what was left of the budget, or not a plain
    /// file.
    Unread,
}

impl ChangeKind {
    pub fn lines(self) -> Lines {
        match self {
            Self::Tracked { lines, .. } => lines,
            Self::Untracked {
                added: Added::Counted(added),
            } => Lines::Counted { added, removed: 0 },
            Self::Untracked {
                added: Added::Binary,
            } => Lines::Binary,
            Self::Untracked {
                added: Added::Unread,
            } => Lines::Unknown,
        }
    }
}

/// What a changed file's row says about its lines. Every surface that shows
/// or sums them reads this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Count {
    Edited {
        added: usize,
        removed: usize,
    },
    Binary,
    /// A tracked file with nothing to count.
    Nothing,
    New(Added),
}

impl Change {
    pub fn tracked(path: impl Into<PathBuf>, lines: Lines, state: TrackedState) -> Self {
        Self {
            path: path.into(),
            kind: ChangeKind::Tracked { lines, state },
        }
    }

    pub fn untracked(path: impl Into<PathBuf>, added: Added) -> Self {
        Self {
            path: path.into(),
            kind: ChangeKind::Untracked { added },
        }
    }

    /// A file that `git status` lists, before any diff was counted.
    pub fn listed(file: &Uncommitted) -> Self {
        match file.state.tracked() {
            Some(state) => Self::tracked(file.path.clone(), Lines::Unknown, state),
            None => Self::untracked(file.path.clone(), Added::Unread),
        }
    }

    pub fn state(&self) -> FileState {
        match self.kind {
            ChangeKind::Untracked { .. } => FileState::Untracked,
            ChangeKind::Tracked { state, .. } => state.into(),
        }
    }

    pub fn lines(&self) -> Lines {
        self.kind.lines()
    }

    pub fn count(&self) -> Count {
        match (self.kind, self.lines()) {
            (ChangeKind::Untracked { added }, _) => Count::New(added),
            (ChangeKind::Tracked { .. }, Lines::Counted { added, removed }) => {
                Count::Edited { added, removed }
            }
            (ChangeKind::Tracked { .. }, Lines::Binary) => Count::Binary,
            (ChangeKind::Tracked { .. }, Lines::Unknown) => Count::Nothing,
        }
    }
}

/// What was done to a file in the index or the working tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edit {
    Modified,
    Added,
    Deleted,
}

/// Where a file git tracks stands against the last commit. A file only in
/// the fork diff and clean now is `Committed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackedState {
    Committed,
    Staged(Edit),
    Unstaged(Edit),
    Both {
        staged: Edit,
        unstaged: Edit,
    },
    /// Unmerged: both sides changed it, or one deleted what the other kept.
    Conflicted,
}

/// Where a changed file stands against the last commit, as `git status`
/// reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileState {
    Committed,
    Untracked,
    Staged(Edit),
    Unstaged(Edit),
    Both { staged: Edit, unstaged: Edit },
    Conflicted,
}

impl From<TrackedState> for FileState {
    fn from(state: TrackedState) -> Self {
        match state {
            TrackedState::Committed => Self::Committed,
            TrackedState::Staged(edit) => Self::Staged(edit),
            TrackedState::Unstaged(edit) => Self::Unstaged(edit),
            TrackedState::Both { staged, unstaged } => Self::Both { staged, unstaged },
            TrackedState::Conflicted => Self::Conflicted,
        }
    }
}

impl FileState {
    /// `None` for a file git doesn't track.
    pub fn tracked(self) -> Option<TrackedState> {
        match self {
            Self::Committed => Some(TrackedState::Committed),
            Self::Untracked => None,
            Self::Staged(edit) => Some(TrackedState::Staged(edit)),
            Self::Unstaged(edit) => Some(TrackedState::Unstaged(edit)),
            Self::Both { staged, unstaged } => Some(TrackedState::Both { staged, unstaged }),
            Self::Conflicted => Some(TrackedState::Conflicted),
        }
    }

    pub fn is_committed(self) -> bool {
        self == Self::Committed
    }

    pub fn staged(self) -> Option<Edit> {
        match self {
            Self::Staged(edit) | Self::Both { staged: edit, .. } => Some(edit),
            Self::Committed | Self::Untracked | Self::Unstaged(_) | Self::Conflicted => None,
        }
    }

    pub fn unstaged(self) -> Option<Edit> {
        match self {
            Self::Unstaged(edit) | Self::Both { unstaged: edit, .. } => Some(edit),
            Self::Committed | Self::Untracked | Self::Staged(_) | Self::Conflicted => None,
        }
    }
}

/// A changed file as a diff, for reading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileDiff {
    /// The hunks, one entry per line, without git's header. `more` lines
    /// beyond what's kept were left out.
    Text { lines: Vec<String>, more: usize },
    /// Not text: its size on disk now, when it still exists.
    Binary { bytes: Option<u64> },
}

/// What a worktree or a branch has done since it forked from `base`, for
/// reading: its commits and its uncommitted files.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BranchLog {
    /// None when there is nothing to compare with.
    pub base: Option<BranchBase>,
    /// The commits on top of the fork point, newest first.
    pub commits: Vec<Commit>,
    /// Modified, staged and untracked files.
    pub uncommitted: Vec<Uncommitted>,
}

/// A file with uncommitted state, as `git status` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Uncommitted {
    pub path: PathBuf,
    pub state: FileState,
}

/// How a changed file's lines changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lines {
    Counted {
        added: usize,
        removed: usize,
    },
    Binary,
    /// Listed by git status with nothing to count against `HEAD`, such as a
    /// conflict or a staged edit reverted in the worktree.
    Unknown,
}

impl WorktreeFacts {
    /// A worktree with no commits of its own and nothing uncommitted.
    pub fn unchanged(compared: Compared) -> Self {
        Self {
            ahead: 0,
            behind: 0,
            changed: Vec::new(),
            pending: Vec::new(),
            compared,
        }
    }

    /// Modified, staged and untracked files.
    pub fn dirty(&self) -> usize {
        self.pending.len()
    }

    /// Totals since the fork point.
    pub fn diff(&self) -> DiffStat {
        DiffStat::of(&self.changed)
    }

    /// Totals of the uncommitted files, against the last commit.
    pub fn pending_diff(&self) -> DiffStat {
        DiffStat::of(&self.pending)
    }
}

/// Lines changed across a worktree's files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DiffStat {
    pub files: usize,
    pub added: usize,
    pub removed: usize,
}

impl DiffStat {
    pub fn of(changes: &[Change]) -> Self {
        let counted = || {
            changes.iter().filter_map(|c| match c.lines() {
                Lines::Counted { added, removed } => Some((added, removed)),
                Lines::Binary | Lines::Unknown => None,
            })
        };
        Self {
            files: changes.len(),
            added: counted().map(|(added, _)| added).sum(),
            removed: counted().map(|(_, removed)| removed).sum(),
        }
    }

    pub fn count(self) -> Count {
        let Self { added, removed, .. } = self;
        Count::Edited { added, removed }
    }
}

/// The files of a range, and what they and their diffs are read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RangeFiles {
    pub read: ReadRange,
    pub files: Vec<Change>,
}

/// What a file's diff is read against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffBase {
    /// The last commit: what is uncommitted.
    Head,
    /// The fork point from this: committed and uncommitted together.
    Fork(BranchBase),
}

impl From<&Compared> for DiffBase {
    /// The last commit when nothing was compared with, as in
    /// [`WorktreeFacts::changed`].
    fn from(compared: &Compared) -> Self {
        compared.base().cloned().map_or(Self::Head, Self::Fork)
    }
}

/// A branch a [`Vcs`] found in the repo's local refs, and the commit it was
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

/// A branch a [`Vcs`] found on origin, and the commit it was at when last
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

pub trait Vcs: Send + Sync {
    /// The repo containing `dir`, or `None` when it isn't in one.
    fn repo_of(&self, dir: Searchable<'_>) -> Result<Option<RepoRoot>, CommandError>;
    fn worktrees(&self, repo: &RepoRoot) -> Result<RepoWorktrees, CommandError>;
    fn head(&self, checkout: &model::Checkout) -> Result<Head, CommandError>;
    /// `None` when the repo has no commit to start from.
    fn base(&self, repo: &RepoRoot) -> Result<Option<Base>, CommandError>;
    fn add_worktree(
        &self,
        repo: &RepoRoot,
        at: &AgentWorktree,
        start: &WorktreeStart,
    ) -> Result<(), CommandError>;
    fn prune_worktrees(&self, repo: &RepoRoot) -> Result<(), CommandError>;
    /// The repo's local branches and the branches on origin it knows of,
    /// from its refs alone: nothing is fetched. The trunk is as
    /// [`Vcs::trunk`] gives it.
    fn refs(&self, repo: &RepoRoot) -> Result<RepoRefs, CommandError>;
    fn local_branch(
        &self,
        repo: &RepoRoot,
        branch: &BranchName,
    ) -> Result<Option<LocalBranch>, CommandError>;
    fn remote_branch(
        &self,
        repo: &RepoRoot,
        branch: &BranchName,
    ) -> Result<Option<RemoteBranch>, CommandError>;
    /// Fetches one ref from origin into its remote-tracking branch, so a
    /// branch pushed since the last fetch, or a pull request's head, can
    /// be found. A ref origin lacks is nothing fetched, not a failure.
    fn fetch(&self, repo: &RepoRoot, what: &Fetch) -> Result<(), CommandError>;
    fn branch_state(
        &self,
        repo: &RepoRoot,
        branch: &BranchName,
    ) -> Result<BranchState, CommandError>;
    /// Modified, staged and untracked files in a worktree.
    fn dirty_files(&self, checkout: &model::Checkout) -> Result<usize, CommandError>;
    /// Commits reachable from the worktree's HEAD but from no branch or
    /// remote ref (work on a detached HEAD).
    fn unreachable_commits(&self, checkout: &model::Checkout) -> Result<usize, CommandError>;
    fn delete_branch(&self, repo: &RepoRoot, branch: LocalBranch) -> Result<(), CommandError>;
    /// Drops the tracking refs of branches origin no longer has. Does nothing
    /// without an origin.
    fn prune(&self, repo: &RepoRoot) -> Result<(), CommandError>;
    /// The local branches by name, but for the trunk and those checked out in
    /// any worktree.
    fn deletable(&self, repo: &RepoRoot) -> Result<Vec<(LocalBranch, Backing)>, CommandError>;
    /// What deleting the directory `repo` is in would lose of it. Commits and
    /// stashes kept in a git directory outside that one aren't lost. Commits
    /// only a remote on this machine has are, since that can go too.
    fn unsaved(&self, repo: &NestedRepo) -> Result<Option<Unsaved>, CommandError>;
    /// Fails unless git takes the directory of `repo` for a main worktree that
    /// keeps its commits in its own `.git`.
    fn check_whole(&self, repo: &NestedRepo) -> Result<(), CommandError>;
    /// Makes a repo in the directory `at`, as the user's own config says to
    /// there. What it says of where the repo goes next (`includeIf "gitdir:"`)
    /// isn't followed.
    fn init(&self, at: &Stage) -> Result<(), CommandError>;
    /// The local branches created in `worktree` while it existed, read from
    /// reflogs, which `git worktree prune` deletes with the worktree's
    /// admin dir: call it before. A branch counts when its own reflog
    /// starts with its creation and the worktree's HEAD reflog shows HEAD
    /// arriving on it at the same commit within a second of that (`git
    /// checkout -b`, `git switch -c`, `git worktree add -b`). Renames of the
    /// checked-out branch are followed. Missing or expired reflogs leave a
    /// branch out, never in.
    fn created_branches(&self, worktree: &AgentWorktree) -> Result<Vec<LocalBranch>, CommandError>;
    /// Whether `branch` existed before `worktree` was made, read from the
    /// same reflogs as [`Vcs::created_branches`], so call it before pruning
    /// too. Only a complete record of the worktree's first entry and an
    /// older entry in the branch's own log prove it.
    fn branch_age(
        &self,
        worktree: &AgentWorktree,
        branch: &BranchName,
    ) -> Result<BranchAge, CommandError>;
    fn trunk(&self, repo: &RepoRoot) -> Result<Trunk, CommandError>;
    /// What a worktree has done since it forked, without taking locks the
    /// agent working in it might need. The base is what `stacked` has for the
    /// branch that is checked out, or origin's default branch when it has
    /// none, that is gone, or the default is nearer, as in
    /// [`Vcs::range_log`]. [`WorktreeFacts::compared`] says which, and is
    /// what the log and the diffs of the same page are read against.
    fn facts(
        &self,
        checkout: &model::Checkout,
        stacked: &BTreeMap<BranchName, BranchBase>,
    ) -> Result<WorktreeFacts, CommandError>;
    /// The commits `compared` has on top of its base, and the worktree's
    /// uncommitted files. Slow on a big repo: call it off the UI thread.
    fn branch_log(
        &self,
        checkout: &model::Checkout,
        compared: &Compared,
    ) -> Result<BranchLog, CommandError>;
    /// The files commit `sha` changed, each with its diff against its
    /// first parent. Slow on big commits: call it off the UI thread.
    fn commit_diff(
        &self,
        checkout: &model::Checkout,
        sha: &CommitSha,
    ) -> Result<Vec<(Change, FileDiff)>, CommandError>;
    /// `change`'s file against `base`. A new untracked file is shown whole.
    /// Slow on big diffs: call it off the UI thread.
    fn file_diff(
        &self,
        checkout: &model::Checkout,
        change: &Change,
        base: &DiffBase,
    ) -> Result<FileDiff, CommandError>;
    /// Slow on a big range: call it off the UI thread.
    fn range_changes(&self, repo: &RepoRoot, range: &DiffRange)
    -> Result<RangeFiles, CommandError>;
    fn range_file_diff(
        &self,
        repo: &RepoRoot,
        range: &ReadRange,
        change: &Change,
    ) -> Result<FileDiff, CommandError>;
    /// The commits of `range`, newest first. They and the files of the range
    /// are read against origin's default branch when the head was moved onto
    /// it off the range's own base, or shares nothing with that.
    /// [`BranchLog::base`] and [`RangeFiles::read`] say which.
    fn range_log(&self, repo: &RepoRoot, range: &BranchRange) -> Result<BranchLog, CommandError>;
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

/// The code host, for what git alone can't answer.
pub trait Forge: Send + Sync {
    /// The branch a pull request was opened from, and whether from a fork.
    fn pull_request_head(&self, pr: &PullRequest) -> Result<PullRequestHead, CommandError>;
    /// The pull request of each of `branches` that has one, by
    /// [`BranchPullRequest::local_branch`]: a `pr/N` branch is pull
    /// request N from a fork, any other the one opened from it in `repo`.
    fn branch_pull_requests(&self, repo: &RepoRoot, branches: &[BranchName]) -> Heard;
    /// The CI checks on `pr`'s head commit and its review threads.
    fn pull_request_checks(
        &self,
        repo: &RepoRoot,
        pr: &PullRequest,
    ) -> Result<PullChecks, CommandError>;
}

/// Whether a session is running or only resurrectable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Liveness {
    Live,
    Exited,
}

/// Where a live session's terminal is, when the host could tell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionStatus {
    Live {
        cwd: Option<PathBuf>,
    },
    /// Dead but resurrectable. `cwd` is where it last ran, when the host
    /// remembers.
    Exited {
        cwd: Option<PathBuf>,
    },
}

/// Tells one start of a session from every other, so one made again under the
/// same name in the same directory isn't taken for it. Only the session host
/// knows what is in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LaunchId(String);

impl LaunchId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Which start a session is from, or was when it ran, as its host recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Identity {
    Start(LaunchId),
    /// A host too old to say started it, so it is told from others only by
    /// its name and directory.
    Unidentified,
    /// The record can't be read. A running session is never taken for one.
    Unreadable,
}

/// A session as the host listed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    pub name: SessionName,
    pub status: SessionStatus,
    pub identity: Identity,
}

impl SessionInfo {
    pub fn cwd(&self) -> Option<&Path> {
        match &self.status {
            SessionStatus::Live { cwd } | SessionStatus::Exited { cwd } => cwd.as_deref(),
        }
    }
}

impl SessionStatus {
    pub fn presence(&self) -> Presence {
        match self {
            Self::Live { .. } => Presence::Live,
            Self::Exited { .. } => Presence::Exited,
        }
    }
}

/// A terminal client attached to a session, by its process id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ClientId(u32);

impl ClientId {
    pub fn new(raw: u32) -> Self {
        Self(raw)
    }

    pub fn get(self) -> u32 {
        self.0
    }
}

impl fmt::Display for ClientId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    #[error("{context}: {source}")]
    Io {
        context: Sentence,
        #[source]
        source: io::Error,
    },
    #[error("couldn't detach client {client}: {reason}")]
    Detach { client: ClientId, reason: String },
    /// Starting a session failed and it is live: another start won, or its
    /// host came up late.
    #[error("{}", self.told())]
    Live(SessionName),
    /// The session that was to be stopped or deleted is gone, or was started
    /// again since.
    #[error("{}", self.told())]
    Replaced(SessionName),
}

impl HostError {
    /// What it says, with the agent it is about kept apart.
    pub fn told(&self) -> Sentence {
        match self {
            Self::Io { context, source } => context.clone().then(&format!(": {source}")),
            Self::Detach { .. } => self.to_string().into(),
            Self::Live(name) => Sentence::opening(name, " is already running"),
            Self::Replaced(name) => Sentence::opening(name, " is gone or was started again since"),
        }
    }
}

/// A terminal application, by the short name it goes by (`wezterm`, `iTerm`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TerminalApp(String);

impl TerminalApp {
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }
}

impl fmt::Display for TerminalApp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Where another window showing a session lives, as far as its process
/// ancestry tells.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Place {
    Nvim,
    Ssh,
    Tmux,
    Terminal(TerminalApp),
    /// A client with no shell or terminal above it, left behind by one that
    /// went away.
    Detached,
    Unknown,
}

/// One client showing a session in a window of someone's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    pub client: ClientId,
    pub session: SessionName,
    pub place: Place,
    pub handle: WindowHandle,
}

/// Names a window to the host that listed it, so closing it goes to that
/// client and never to whoever has the same pid. Only the adapter that
/// builds one reads its key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WindowHandle(u32);

impl WindowHandle {
    pub fn new(key: u32) -> Self {
        Self(key)
    }

    pub fn key(self) -> u32 {
        self.0
    }
}

/// What a look found of one running session.
#[derive(Debug)]
pub struct Sighting {
    pub session: SessionName,
    /// Its windows, or why it couldn't be asked. A session that couldn't be
    /// asked may be open elsewhere.
    pub windows: Result<Vec<Window>, HostError>,
}

/// Hosts whose sessions accept several clients can report and detach them.
pub trait ClientControl: Send + Sync {
    /// The windows of every running session. Clients of `own` and of
    /// anything it spawned are not windows, nor are the previews of any TUI.
    /// Closing them (`detach`) is what moving the session here does. A
    /// session that ends during the look is left out.
    fn windows(&self, own: Option<ClientId>) -> Result<Vec<Sighting>, HostError>;
    /// Closes the windows.
    fn detach(&self, windows: &[Window]) -> Result<(), HostError>;
}

/// The command a new session's pane runs. Hosts store it to re-run when a
/// session is resurrected, so it carries no environment of its own. Only
/// `core` builds one, so a host is never handed an `agent exec` whose agent
/// has no record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneCommand {
    program: OsString,
    args: Vec<String>,
    cwd: PathBuf,
}

impl PaneCommand {
    pub(crate) fn new(
        program: impl Into<OsString>,
        args: Vec<String>,
        cwd: impl Into<PathBuf>,
    ) -> Self {
        Self {
            program: program.into(),
            args,
            cwd: cwd.into(),
        }
    }

    pub fn program(&self) -> &OsStr {
        &self.program
    }

    pub fn args(&self) -> &[String] {
        &self.args
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }
}

/// A read-only view of a live session. It isn't a client, so it resizes
/// nothing, and it draws the session at the session's own size, so its
/// terminal must be `cols` by `rows`.
#[derive(Debug, Clone)]
pub struct Observation {
    pub spec: LaunchSpec,
    pub size: TermSize,
}

/// How the program in a session a host started got on. It hands over by being
/// replaced by the agent's harness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Began {
    HandedOver,
    /// It ended, or its session did, without handing over.
    Failed(Reason),
    /// It did neither while it was waited for, so it may still do either.
    Unknown,
}

/// Why a program couldn't hand over, to tell the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reason(String);

impl Reason {
    /// `said` is the program's own words, blank when it had none.
    pub fn said(said: &str) -> Self {
        Self(match said.trim() {
            "" => "it ended without saying why".to_owned(),
            said => said.to_owned(),
        })
    }
}

impl std::fmt::Display for Reason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// The word of the program in a session that was just started. Dropping it
/// leaves the program to carry on unheard.
pub trait Handover: std::fmt::Debug + Send + Sync {
    /// Blocks until the program hands over, or fails and its session is over,
    /// `within` at the longest.
    fn wait(self: Box<Self>, within: Duration) -> Began;
}

/// What will be heard of the program in a session.
#[derive(Debug)]
#[must_use = "a started program may still fail"]
pub enum Word {
    Awaited(Box<dyn Handover>),
    /// The session was already live, another binary recorded it, or there was
    /// no way to listen.
    Never,
}

/// What attaching does when nothing runs the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhenDown {
    Fail,
    /// Start it as its last `create` set it up. Nobody hears how that goes.
    Start,
}

/// A session no host can start while this is held.
pub trait Reserved {
    fn delete(self: Box<Self>) -> Result<(), HostError>;
}

pub trait SessionHost: Send + Sync {
    /// What the host accepts as a session name.
    fn name_limit(&self) -> NameLimit;
    fn sessions(&self) -> Result<Vec<SessionInfo>, HostError>;
    /// Which sessions are alive, from the host's own listing alone: no
    /// session is asked where its terminal is. A host that doesn't answer
    /// within `within` is an error, so a prompt never waits on it.
    fn liveness(&self, within: Duration) -> Result<Vec<(SessionName, Liveness)>, HostError>;
    /// Attach to an existing session in the foreground.
    fn attach(&self, name: &SessionName, how: Attachment, when_down: WhenDown) -> LaunchSpec;
    /// Observe a live session without joining it.
    fn observe(&self, name: &SessionName) -> Result<Observation, HostError>;
    /// Create `name` running `pane`, replacing a dead session of the same
    /// name. Over a live one it fails with [`HostError::Live`].
    fn create(&self, name: &HostName, pane: &PaneCommand) -> Result<Word, HostError>;
    /// Run `name` with no client attached. A live session is left alone.
    /// Otherwise it starts with the pane its last `create` set up.
    fn start_detached(&self, name: &SessionName) -> Result<Word, HostError>;
    /// Stop a session. It can be resurrected later. Another start of its
    /// name that is running is left, and is [`HostError::Replaced`].
    fn kill(&self, session: &Running) -> Result<(), HostError>;
    /// Keeps a session that isn't running from being started until what this
    /// returns is dropped. It stays listed as exited, and starting it fails.
    /// One that is running, gone or another start is left, and is
    /// [`HostError::Replaced`].
    fn reserve(&self, session: &DeletableSession) -> Result<Box<dyn Reserved + '_>, HostError>;
    /// Raw input for the session's focused pane.
    fn write(&self, name: &SessionName, bytes: &[u8]) -> Result<(), HostError>;
    fn screen(
        &self,
        name: &SessionName,
        extent: Extent,
        rendering: Rendering,
    ) -> Result<String, HostError>;
    fn clients(&self) -> Option<&dyn ClientControl>;
    /// The session this host runs the caller in, read from the environment
    /// variable the host sets for its programs. `var` reads one variable.
    fn own_session(&self, var: &dyn Fn(&str) -> Option<String>) -> Option<SessionName>;
    /// Environment variables to drop so a client can run inside the host.
    fn nesting_env(&self) -> Vec<String>;
}

/// What an attach is for, which decides who owns the session's size and
/// whether the program's own keys are ever taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attachment {
    /// A person's terminal: takes the session over and can leave with the
    /// configured detach key.
    Window,
    /// This process's own pane. It owns the session only while no window
    /// does, and passes every key through.
    Preview,
}

/// How much of a session's terminal a read returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Extent {
    Visible,
    /// What has scrolled off, then the visible screen.
    Scrollback,
}

/// Whether a read of a session's terminal carries styling. Plain text keeps
/// the gaps between words that a program drew with cursor moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rendering {
    Styled,
    Plain,
}

/// Names a harness in the registry and in agent records.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct HarnessId(String);

#[derive(Debug, Clone, thiserror::Error)]
#[error("'{0}' is not a harness id (lowercase letters, digits and '-')")]
pub struct InvalidHarnessId(String);

impl FromStr for HarnessId {
    type Err = InvalidHarnessId;

    fn from_str(s: &str) -> Result<Self, InvalidHarnessId> {
        let valid = !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if valid {
            Ok(Self(s.into()))
        } else {
            Err(InvalidHarnessId(s.into()))
        }
    }
}

impl TryFrom<String> for HarnessId {
    type Error = InvalidHarnessId;

    fn try_from(s: String) -> Result<Self, InvalidHarnessId> {
        s.parse()
    }
}

impl HarnessId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<HarnessId> for String {
    fn from(id: HarnessId) -> String {
        id.0
    }
}

impl fmt::Display for HarnessId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

pub struct LaunchCtx<'a> {
    pub session: &'a SessionName,
    pub workdir: &'a Path,
    pub conversation: &'a OwnConversation,
    pub bootstrap: Option<&'a Prompt>,
    /// The agent binary. Harnesses with hooks report through it with
    /// `<report> event <session>`, the hook's JSON payload on stdin.
    pub report: &'a Path,
    /// The agent's own directory for temporary files, its `TMPDIR`, which
    /// the harness lets it write to as freely as its working directory. A
    /// harness keeps its own temporary files there too where it can be told
    /// to, so they go when the agent is removed.
    pub scratch: Option<&'a Path>,
    /// Optional model override chosen for this agent.
    pub model: Option<&'a crate::names::ModelName>,
}

/// Whether a harness reports its own startup event once ready for input.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Startup {
    #[default]
    Reports,
    /// The harness emits no event when idle on launch or resume, so `agent`
    /// transitions the session directly to live once the launch is recorded.
    Silent,
}

/// How to start a harness, and the conversation it opens, which the harness
/// settles before it starts. The command to run only comes out by storing that,
/// so no agent runs in a conversation that isn't known to be its own.
#[derive(Debug)]
pub struct Launching {
    spec: LaunchSpec,
    opens: Current,
    startup: Startup,
}

impl Launching {
    pub fn new(spec: LaunchSpec, opens: Current) -> Self {
        Self {
            spec,
            opens,
            startup: Startup::Reports,
        }
    }

    #[must_use]
    pub fn silent(mut self) -> Self {
        self.startup = Startup::Silent;
        self
    }

    #[cfg(any(test, feature = "testing"))]
    pub fn spec(&self) -> &LaunchSpec {
        &self.spec
    }

    #[cfg(any(test, feature = "testing"))]
    pub fn opens(&self) -> &Current {
        &self.opens
    }

    #[cfg(any(test, feature = "testing"))]
    pub fn startup(&self) -> Startup {
        self.startup
    }

    /// Reports the conversation, then stores `record` in place of `read` with
    /// it, so a first launch that fails at either leaves the record never
    /// launched. When another start replaced `read` meanwhile, only the
    /// conversation is added to that start's record, whose prompt isn't this
    /// launch's. `None` when `name` has no record any more.
    pub(crate) fn recorded(
        self,
        store: &dyn Store,
        name: &SessionName,
        run: Run,
        mut read: AgentRecord,
        mut record: AgentRecord,
    ) -> Result<Option<LaunchSpec>, StoreError> {
        let launched = Launched::Into {
            join: self.spec.join(),
            opens: self.opens.clone(),
            run,
        };
        store.report(name, Reported::main(MainEvent::Launched(launched)))?;
        if self.startup == Startup::Silent {
            store.report(name, Reported::main(MainEvent::Ready))?;
        }
        loop {
            record.launches = Launches::Into(self.opens.at.clone());
            match store.replace_record(name, Some(&read), &record)? {
                Replaced::Done => return Ok(Some(self.spec)),
                Replaced::Changed => {}
            }
            let Some(theirs) = store.record(name)? else {
                return Ok(None);
            };
            record = theirs.clone();
            read = theirs;
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{context}: {source}")]
pub struct HarnessError {
    pub context: String,
    #[source]
    pub source: io::Error,
}

/// Whether a harness process that outlived its session is mid-task. Stopping
/// a later one interrupts more.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SurvivorState {
    Idle,
    Busy,
}

/// How a harness stops a process it found. The harness builds one that
/// holds whatever it needs to do that, so nothing else can stop the process.
pub trait Stop: Send {
    /// Stops the process and returns once it has exited, or says why it
    /// hasn't.
    fn stop(self: Box<Self>) -> Result<(), HarnessError>;
}

/// A harness process still running after its session was killed, and the
/// means to stop it.
pub struct Survivor {
    state: SurvivorState,
    process: Box<dyn Stop>,
}

impl Survivor {
    pub fn new(state: SurvivorState, process: Box<dyn Stop>) -> Self {
        Self { state, process }
    }

    pub fn state(&self) -> SurvivorState {
        self.state
    }

    pub fn stop(self) -> Result<(), HarnessError> {
        self.process.stop()
    }
}

impl fmt::Debug for Survivor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Survivor")
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

/// What looking for a conversation's leftover process found.
#[derive(Debug)]
pub enum Lookup {
    Survivor(Survivor),
    /// A process of the conversation is alive but can't be stopped yet, as
    /// when the harness hasn't noticed its terminal went. It may become a
    /// survivor, or exit.
    NotYet(SurvivorState),
    /// A process of the conversation is alive in a terminal somewhere other
    /// than the agent's checkout, which nothing here can stop.
    Elsewhere,
    Gone,
}

impl Lookup {
    /// Whether what is there is mid-task, if anything is there.
    pub fn state(&self) -> Option<SurvivorState> {
        match self {
            Self::Survivor(survivor) => Some(survivor.state),
            Self::NotYet(state) => Some(*state),
            Self::Elsewhere | Self::Gone => None,
        }
    }

    /// Whether what is there is mid-task, if it is something that can be
    /// stopped now.
    pub fn stoppable_state(&self) -> Option<SurvivorState> {
        match self {
            Self::Survivor(survivor) => Some(survivor.state),
            Self::NotYet(_) | Self::Elsewhere | Self::Gone => None,
        }
    }
}

/// Who made what is at a path in an agent's scratch directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Maker {
    /// The harness, for itself, along with anything under it.
    Harness,
    /// The agent, or not only the harness.
    Agent,
}

/// PNG icon variants for a harness, chosen by terminal backdrop and agent
/// liveness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HarnessIcon {
    pub dark_active: &'static [u8],
    pub dark_dim: &'static [u8],
    pub light_active: &'static [u8],
    pub light_dim: &'static [u8],
}

/// Fixed 3-character ASCII tag shown in `[tag]` when inline icons aren't used,
/// so every row's harness column is the same width.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HarnessTag([u8; 3]);

impl HarnessTag {
    pub const fn new(bytes: [u8; 3]) -> Self {
        assert!(
            bytes[0].is_ascii_graphic()
                && bytes[1].is_ascii_graphic()
                && bytes[2].is_ascii_graphic()
        );
        Self(bytes)
    }

    pub fn from_id(id: &HarnessId) -> Self {
        let mut out = [b' '; 3];
        for (slot, byte) in out.iter_mut().zip(id.as_str().bytes()) {
            if byte.is_ascii_graphic() {
                *slot = byte;
            }
        }
        Self(out)
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).expect("ascii tag")
    }
}

/// A coding agent (Claude Code, …): how to start or resume it in a worktree
/// and how to type into it.
pub trait Harness: Send + Sync {
    fn id(&self) -> &HarnessId;
    /// A human name, e.g. "Claude Code" or "Antigravity".
    fn label(&self) -> &'static str;
    /// Fixed 3-character tag for text-only harness indicators.
    fn tag(&self) -> HarnessTag {
        HarnessTag::from_id(self.id())
    }
    /// Optional PNG icon variants for terminals that support inline graphics.
    fn icon(&self) -> Option<HarnessIcon> {
        None
    }
    /// What the user is told to expect when an agent is first started in a new
    /// repo.
    fn new_repo_notice(&self) -> Option<&'static str> {
        None
    }
    /// Who made what is at `inside`, a path within a scratch directory.
    fn maker(&self, _inside: &Path) -> Maker {
        Maker::Agent
    }
    /// The program `launch` starts, as a path or a name to find on the
    /// `PATH`. Nothing is created or stopped for a launch it is missing for.
    fn program(&self) -> &OsStr;
    /// Resume the agent's own conversation if there is one, otherwise start a
    /// new one. One that was spoken in and whose transcript is gone is noted in
    /// the spec, and never replaced by another found in the folder. Either way `bootstrap`, if
    /// any, is sent as the next prompt.
    fn launch(&self, ctx: &LaunchCtx<'_>) -> Result<Launching, HarnessError>;
    /// What a hook payload reported through `agent event` means, if it's
    /// anything the TUI shows. `known` are the conversations the agent was in,
    /// the last first, for a harness that can say where one will be before it
    /// is there. Reads files.
    fn event(&self, _payload: &str, _known: &[&TranscriptRef]) -> Option<Reported> {
        None
    }
    /// Whether the conversation recorded at `from` went on at `to`, for a
    /// harness that can move one to another process. Reads files.
    fn continued(&self, from: &TranscriptRef, to: &TranscriptRef) -> bool {
        let _ = (from, to);
        false
    }
    /// Evidence the agent was active after `pending` was recorded, so it has
    /// seen the prompt.
    fn acknowledged(
        &self,
        workdir: &Path,
        own: &OwnConversation,
        pending: &PendingPrompt,
    ) -> Result<Option<Seen>, HarnessError>;
    /// The bytes that type `prompt` into a running agent and submit it.
    fn submit(&self, prompt: &Prompt) -> Vec<u8>;
    /// The bytes that make a running agent attach the image on the clipboard
    /// of the machine it runs on to its prompt, which the agent reads itself,
    /// or `None` for a harness with no such key.
    fn paste_image(&self) -> Option<Vec<u8>>;
    /// A one-shot, non-interactive answer to `question` from the harness's
    /// quickest model (`claude -p`, `codex exec`, …), or `None` if it can't
    /// answer one-off questions. May take seconds: call it off the UI thread.
    fn ask(&self, question: &Prompt) -> Result<Option<String>, HarnessError> {
        let _ = question;
        Ok(None)
    }
    /// The process still running the agent's conversation after its session
    /// was killed, for a harness that keeps one. The default is right for a
    /// harness whose process dies with its session. Reads files: call it off
    /// the UI thread. `workdir` is the agent's, `None` when it isn't known.
    fn survivor(
        &self,
        workdir: Option<&Path>,
        own: &OwnConversation,
    ) -> Result<Lookup, HarnessError> {
        let _ = (workdir, own);
        Ok(Lookup::Gone)
    }
    /// What subagent `id` of the agent working in `workdir` was told and has
    /// done, or `None` when the harness keeps no record of it (yet). Reads
    /// files: call it off the UI thread.
    fn subagent(
        &self,
        workdir: &Path,
        own: &OwnConversation,
        id: &AgentId,
    ) -> Result<Option<Log>, HarnessError> {
        let _ = (workdir, own, id);
        Ok(None)
    }
    /// The agent's current activity, cut at its last prompt, or `None` when the
    /// harness keeps no record of one. Reads files: call it off the UI thread.
    fn activity_detail(
        &self,
        workdir: &Path,
        own: &OwnConversation,
    ) -> Result<Option<ActivityDetail>, HarnessError> {
        let _ = (workdir, own);
        Ok(None)
    }
    /// Recent user and assistant turns from the agent's conversation, for
    /// handing context to another harness on switch. Reads files: call it off
    /// the UI thread.
    fn conversation(
        &self,
        workdir: &Path,
        own: &OwnConversation,
    ) -> Result<Option<ConversationHistory>, HarnessError> {
        let _ = (workdir, own);
        Ok(None)
    }
    /// The end of what the background command `task` of the agent working in
    /// `workdir` has printed. `scratch` is the agent's scratch directory, as
    /// [`LaunchCtx::scratch`] gave it. The default says the harness doesn't
    /// know where its commands write. Reads files: call it off the UI thread.
    fn command_output(
        &self,
        workdir: &Path,
        scratch: Option<&Path>,
        own: &OwnConversation,
        task: &TaskId,
    ) -> Result<CommandOutput, HarnessError> {
        let _ = (workdir, scratch, own, task);
        Ok(CommandOutput::Unlocated)
    }
    /// What the end of the transcript at `at` shows of what `standing` asks,
    /// for a harness that sends no event for it. A record written before
    /// [`Standing::after`] counts only as a start or an end of
    /// [`Standing::calls`]. One that can't be read, or lies further back than
    /// the harness reads, is not reported. It reads nothing when `seen` still
    /// describes the file. Reads files: call it off the UI thread.
    fn probe(
        &self,
        at: &TranscriptRef,
        standing: &Standing,
        seen: Option<&TranscriptStamp>,
    ) -> Result<Probe, HarnessError> {
        let _ = (at, standing, seen);
        Ok(Probe::NoTranscript)
    }
    /// The newest title written in the conversation at `at` past `from`, or
    /// anywhere in it without one, for a harness that gives them. `None` when
    /// there is no transcript. Reads files: call it off the UI thread.
    fn title(
        &self,
        at: &TranscriptRef,
        from: Option<&ReadTo>,
    ) -> Result<Option<TitleRead>, HarnessError> {
        let _ = (at, from);
        Ok(None)
    }
}

/// What a background command has printed, as far as its harness can say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandOutput {
    /// The harness has no record of where the command writes.
    Unlocated,
    /// The harness hasn't finished looking for where the command writes, and
    /// will go on when asked again.
    Searching,
    /// Where it writes is known and nothing is there any more.
    Gone,
    /// It has written nothing yet.
    Empty,
    Tail(OutputTail),
}

impl CommandOutput {
    pub fn of(text: String, cut: Cut) -> Self {
        OutputTail::new(text, cut).map_or(Self::Empty, Self::Tail)
    }

    /// With the time the output last changed, when there is output.
    #[must_use]
    pub fn changed_at(self, at: SystemTime) -> Self {
        match self {
            Self::Tail(tail) => Self::Tail(OutputTail {
                changed: Some(at),
                ..tail
            }),
            other => other,
        }
    }
}

/// How much of what a command printed a text is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cut {
    /// All of it.
    Whole,
    /// What was read of its last `bytes`, starting at byte `from` of the file.
    /// The partial line they start with is left out, unless they hold no line
    /// break before their end.
    Last { bytes: u64, from: u64 },
}

/// The end of a command's output. Its bytes are the command's own and may
/// hold terminal escapes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputTail {
    text: String,
    cut: Cut,
    changed: Option<SystemTime>,
}

impl OutputTail {
    /// `None` for no text, which is no output.
    pub fn new(text: String, cut: Cut) -> Option<Self> {
        (!text.is_empty()).then_some(Self {
            text,
            cut,
            changed: None,
        })
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn cut(&self) -> Cut {
        self.cut
    }

    /// When the output last changed, if the harness knows.
    pub fn changed(&self) -> Option<SystemTime> {
        self.changed
    }

    /// Where in the file the text starts.
    pub fn from(&self) -> u64 {
        match self.cut {
            Cut::Whole => 0,
            Cut::Last { from, .. } => from,
        }
    }
}

/// Whether a log ends with the report `said` is the whole of: the agent's
/// last step was saying it, not an older line followed by calls.
pub fn ends_with_report(log: &[LogEntry], said: &str) -> bool {
    matches!(log.last(), Some(LogEntry::Said { text, .. }) if said.starts_with(text.as_str()))
}

/// Which activity a [`ActivityDetail`] is, as the harness tells activities apart. A new
/// prompt makes a new mark.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityMark(String);

impl ActivityMark {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }
}

/// An agent's current activity: its log, and what only the agent itself has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptSpeaker {
    User,
    Assistant,
}

impl TranscriptSpeaker {
    pub fn heading(self) -> &'static str {
        match self {
            Self::User => "User",
            Self::Assistant => "Assistant",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptTurn {
    pub speaker: TranscriptSpeaker,
    pub text: String,
}

/// Non-empty sequence of recent conversation turns from a harness transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationHistory {
    turns: Vec<TranscriptTurn>,
    truncated: bool,
}

impl ConversationHistory {
    pub fn new(turns: Vec<TranscriptTurn>, truncated: bool) -> Option<Self> {
        let turns: Vec<_> = turns
            .into_iter()
            .filter_map(|mut turn| {
                let trimmed = turn.text.trim();
                if trimmed.is_empty() {
                    return None;
                }
                if trimmed.len() != turn.text.len() {
                    turn.text = trimmed.to_owned();
                }
                Some(turn)
            })
            .collect();
        (!turns.is_empty()).then_some(Self { turns, truncated })
    }

    pub fn turns(&self) -> &[TranscriptTurn] {
        &self.turns
    }

    pub fn truncated(&self) -> bool {
        self.truncated
    }

    pub fn approx_tokens(&self) -> usize {
        let chars: usize = self.turns.iter().map(|t| t.text.chars().count()).sum();
        chars.div_ceil(4)
    }

    pub fn first_user(&self) -> Option<&str> {
        self.turns
            .iter()
            .find(|t| t.speaker == TranscriptSpeaker::User)
            .map(|t| t.text.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityDetail {
    pub log: Log,
    /// Which activity it is, when the harness could tell.
    pub mark: Option<ActivityMark>,
    pub progress: Progress,
}

/// How far an activity got, with what only that stage has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    /// Still going, and waiting on the user's answer if it asked.
    Running { asked: Option<Asked> },
    /// The harness says it ended, and how long it took.
    Finished { took: Option<Duration> },
    /// The transcript ends because the API gave up on it.
    Stopped,
}

/// What a transcript's length and modification time were when it was read,
/// so a read can tell whether anything was written since.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptStamp {
    len: u64,
    modified: Option<SystemTime>,
}

impl TranscriptStamp {
    pub fn new(len: u64, modified: Option<SystemTime>) -> Self {
        Self { len, modified }
    }
}

/// How far into a file or database a transcript was read for its title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadTo {
    /// An append-only transcript file read up to `bytes`.
    Offset { file: PathBuf, bytes: u64 },
    /// A database file (and optional WAL) observed at these stamps.
    Database {
        file: PathBuf,
        db: TranscriptStamp,
        wal: Option<TranscriptStamp>,
    },
}

/// What [`Harness::title`] read, and where the next read starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleRead {
    pub newest: Option<GivenTitle>,
    pub to: ReadTo,
}

/// What reading the end of an agent's transcript found about the activity a
/// [`Standing`] proves. Only what it shows of the calls can be older than
/// [`Standing::after`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    /// There was nothing to conclude: the file is as `seen` says, or what
    /// was read held no conversational record.
    Unchanged,
    /// The last record is the agent or the user carrying on.
    Going(TranscriptStamp),
    /// The last record is the user stopping the activity, written at the time
    /// given.
    Interrupted(TranscriptStamp, SystemTime),
    /// Some of the calls asked about have started or are over, and the user
    /// hasn't stopped the activity.
    Calls(TranscriptStamp, CallsSeen),
    /// The last record is older than [`Standing::after`].
    Older(TranscriptStamp),
    /// There is no transcript to read.
    NoTranscript,
}

/// How far a transcript shows a call got, and when, which can be before its
/// question. The order of the variants makes any end outrank every start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CallSeen {
    Started(SystemTime),
    /// It has a result: it ran, failed or was turned down.
    Over(SystemTime),
}

impl CallSeen {
    pub fn at(self) -> SystemTime {
        match self {
            Self::Started(at) | Self::Over(at) => at,
        }
    }
}

/// The furthest each of at least one call was seen to get.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallsSeen(BTreeMap<ToolId, CallSeen>);

impl CallsSeen {
    pub fn of(seen: impl IntoIterator<Item = (ToolId, CallSeen)>) -> Option<Self> {
        let mut furthest = BTreeMap::new();
        for (id, seen) in seen {
            let known = furthest.entry(id).or_insert(seen);
            *known = seen.max(*known);
        }
        (!furthest.is_empty()).then_some(Self(furthest))
    }

    pub fn of_call(&self, id: &ToolId) -> Option<CallSeen> {
        self.0.get(id).copied()
    }

    pub fn count(&self) -> usize {
        self.0.len()
    }
}

/// An unanswered question call and what it asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked {
    pub call: ToolId,
    pub questions: Vec<Question>,
}

/// One question an agent put to the user, with the answers it offered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub header: String,
    pub text: String,
    pub options: Vec<Choice>,
    /// Whether several options can be picked.
    pub multi: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub label: String,
    pub description: String,
}

/// What an agent (a subagent, or the main agent's current activity) was told and
/// what it has done since, for a log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Log {
    /// What it was told to do, when the record of it is in reach.
    pub prompt: Option<String>,
    /// The most recent entries, oldest first.
    pub log: Vec<LogEntry>,
    /// Where the harness keeps the whole transcript.
    pub transcript: TranscriptRef,
    pub outcome: Outcome,
    /// The model it runs, as the harness names it.
    pub model: Option<String>,
    /// The first record's time.
    pub started: Option<SystemTime>,
    /// The last record's time.
    pub last_heard: Option<SystemTime>,
    /// Whether the log starts after the transcript's start, so counts of
    /// calls are lower bounds.
    pub truncated: bool,
}

/// How far a subagent got, as its transcript records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Running,
    /// Done. The report is what it handed back, or its last message.
    Finished {
        report: Option<String>,
    },
    /// The transcript ends because the API gave up on it.
    Stopped {
        reason: String,
    },
}

/// One step of an agent's work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogEntry {
    Said {
        text: String,
        at: Option<SystemTime>,
    },
    Called(Box<Call>),
    /// A message the user sent while the agent was working.
    Queued {
        text: String,
        at: Option<SystemTime>,
    },
    /// The harness compacted the conversation here.
    Compacted,
}

/// What a tool call does, as far as a view treats calls differently.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallKind {
    /// Reads or searches, which repeats a lot and folds.
    Explore,
    /// Changes a file.
    Edit,
    /// Hands work to a subagent, which its result names once it has one.
    Delegate {
        spawned: Option<AgentId>,
    },
    /// Puts a question to the user.
    Ask,
    Other,
}

/// A tool call, from the request to what came back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub id: ToolId,
    pub tool: String,
    pub kind: CallKind,
    pub target: Target,
    pub state: CallState,
    pub started: Option<SystemTime>,
    /// The whole input and result, cut, for expanding.
    pub input: String,
    pub output: String,
}

impl Call {
    /// The subagent a call that hands work off started.
    pub fn spawned(&self) -> Option<&AgentId> {
        match &self.kind {
            CallKind::Delegate { spawned } => spawned.as_ref(),
            CallKind::Explore | CallKind::Edit | CallKind::Ask | CallKind::Other => None,
        }
    }

    /// The file a call that changes one is aimed at, unless it failed.
    pub fn touched(&self) -> Option<&str> {
        match (&self.kind, &self.target, &self.state) {
            (CallKind::Edit, Target::Path { path, .. }, state)
                if !matches!(state, CallState::Failed { .. }) =>
            {
                Some(path)
            }
            _ => None,
        }
    }
}

/// What a tool is acting on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    None,
    Command(String),
    Path {
        path: String,
        range: Option<(u64, Option<u64>)>,
    },
    Search {
        pattern: String,
        path: Option<String>,
    },
    Pattern(String),
    Url(String),
    Query(String),
    Task(String),
    Todos {
        done: usize,
        total: usize,
        current: Option<String>,
    },
    Other(String),
}

/// Where a call stands. A running call has no outcome, and only a finished
/// one can have failed or taken any time. `took` is known when both the
/// request and the result carry a time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallState {
    Running,
    Done {
        summary: Summary,
        took: Option<Duration>,
    },
    Failed {
        code: Option<i32>,
        excerpt: Excerpt,
        took: Option<Duration>,
    },
    /// Succeeded, but its output carries a failure line.
    Flagged {
        summary: Summary,
        excerpt: Excerpt,
        took: Option<Duration>,
    },
}

impl CallState {
    pub fn took(&self) -> Option<Duration> {
        match self {
            Self::Running => None,
            Self::Done { took, .. } | Self::Failed { took, .. } | Self::Flagged { took, .. } => {
                *took
            }
        }
    }
}

/// What a finished call came to, in a few words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Summary {
    Lines(usize),
    Diff { added: usize, removed: usize },
    NewFile { lines: usize },
    Matches(usize),
    Files(usize),
    Text(String),
    NoOutput,
    Image,
}

/// The lines worth showing under a call, and how many more there were.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Excerpt {
    pub lines: Vec<String>,
    pub more: usize,
}

pub trait Harnesses: Send + Sync {
    fn get(&self, id: &HarnessId) -> Option<&dyn Harness>;
    fn default_harness(&self) -> &dyn Harness;
    fn all(&self) -> Vec<&dyn Harness>;
}

/// A prompt waiting for the agent's next launch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "StoredPrompt", into = "StoredPrompt")]
pub struct PendingPrompt {
    says: Says,
    pub since: SystemTime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Says {
    Prompt {
        prompt: Prompt,
        /// Set on the first one in a directory made for the agent, and on one
        /// that another joins.
        opening: Option<Opening>,
    },
    HandedOver(HandedOver),
}

/// Another harness's conversation, which the agent's hasn't seen. Another
/// prompt joins what was `typed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct HandedOver {
    handover: Prompt,
    /// What the user typed that no harness has seen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    typed: Option<Prompt>,
}

/// A [`PendingPrompt`] as it is stored. An older binary ignores `handed_over`
/// and takes the prompt for one that was moved, which another joins too.
#[derive(Serialize, Deserialize)]
struct StoredPrompt {
    prompt: Prompt,
    #[serde(alias = "queued")]
    since: SystemTime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    opening: Option<Opening>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    handed_over: Option<HandedOver>,
}

impl From<StoredPrompt> for PendingPrompt {
    fn from(stored: StoredPrompt) -> Self {
        Self {
            says: match stored.handed_over {
                Some(handed) => Says::HandedOver(handed),
                None => Says::Prompt {
                    prompt: stored.prompt,
                    opening: stored.opening,
                },
            },
            since: stored.since,
        }
    }
}

impl From<PendingPrompt> for StoredPrompt {
    fn from(pending: PendingPrompt) -> Self {
        let prompt = pending.prompt();
        let (opening, handed_over) = match pending.says {
            Says::Prompt { opening, .. } => (opening, None),
            Says::HandedOver(handed) => (Some(Opening::Moved), Some(handed)),
        };
        Self {
            prompt,
            since: pending.since,
            opening,
            handed_over,
        }
    }
}

/// What the first prompt in a directory made for the agent says, or one that
/// was carried there or to another harness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Opening {
    /// Only how to begin there, which the user didn't write.
    Intro,
    /// The user's task, behind the intro.
    Task,
    /// What the agent this continues was asked and left, behind the intro and
    /// the user's words or what stands in for them. It is already in the prompt,
    /// and kept for one that replaces it. An older binary can't read the record.
    Continuing(Inheritance),
    /// All an agent was asked before it was moved or got another harness, which
    /// its conversation hasn't seen. Another prompt joins it. An older binary
    /// can't read the record.
    Moved,
}

/// How an agent is told to begin in the directory made for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Intro {
    Worktree,
    OwnFolder,
}

impl Intro {
    const ALL: [Self; 2] = [Self::Worktree, Self::OwnFolder];
    /// Goes before the user's words. It and [`Inheritance::LABEL`] start with
    /// `Task`, which is how [`UsersWords`] finds either.
    const LABEL: &str = "Task:";

    /// Never changes, since stored prompts are told by it.
    fn opening(self) -> &'static str {
        match self {
            Self::Worktree => "This worktree is detached at the repo's default branch.",
            Self::OwnFolder => "You are in a folder of your own, with no repo.",
        }
    }

    fn sent(self) -> String {
        let opening = self.opening();
        match self {
            Self::Worktree => format!(
                "{opening} Once you understand the task, create a branch with \
                 `git checkout -b <kebab-case-name>` named for it before making any changes."
            ),
            Self::OwnFolder => format!(
                "{opening} Keep what you make in it. Read the user's repos where they are, and don't \
                 change them unless asked to. When the user wants this to be a repo, run \
                 `{me} move <path>`, which ends this session and carries you on there. When they \
                 want it carried on in a repo they have, write a summary to a file, with the path \
                 of anything it needs from here, and run \
                 `{me} attach <new-name> --seed <file> --repo <path>`, which starts another agent \
                 there.",
                me = command::name()
            ),
        }
    }

    fn before(self, task: Option<&Prompt>, inheritance: Option<&Inheritance>) -> Prompt {
        let valid = |text: &str| text.parse::<Prompt>().expect("a valid prompt");
        let intro = valid(&self.sent());
        match (task, inheritance) {
            (_, Some(inheritance)) => intro
                .then(&valid(Inheritance::LABEL))
                .then(&inheritance.after(task)),
            (Some(task), None) => intro.then(&valid(Self::LABEL)).then(task),
            (None, None) => intro,
        }
    }
}

/// What the user wrote of a prompt an agent was sent, without the intro it was
/// put behind and what it was told of the agent it continues. An intro sent
/// with no task is kept, and so is what stood in for words to continue with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsersWords(String);

impl From<&str> for UsersWords {
    fn from(sent: &str) -> Self {
        let task = Intro::ALL.iter().find_map(|intro| {
            let rest = sent.strip_prefix(intro.opening())?;
            let (_, labelled) = rest.split_once("\n\nTask")?;
            Some(match labelled.split_once(':')? {
                ("", task) => task,
                (_, continued) => Inheritance::words(continued),
            })
        });
        Self(task.unwrap_or(sent).trim().to_owned())
    }
}

impl UsersWords {
    #[must_use]
    pub fn cut_to(self, chars: usize) -> Self {
        Self(self.0.chars().take(chars).collect())
    }
}

impl From<UsersWords> for String {
    fn from(words: UsersWords) -> Self {
        words.0
    }
}

impl PendingPrompt {
    fn now(prompt: Prompt) -> Self {
        Self::opened(prompt, None)
    }

    fn opened(prompt: Prompt, opening: Option<Opening>) -> Self {
        Self {
            says: Says::Prompt { prompt, opening },
            since: SystemTime::now(),
        }
    }

    fn opening(intro: Intro, task: Option<&Prompt>, inheritance: Option<Inheritance>) -> Self {
        let prompt = intro.before(task, inheritance.as_ref());
        let opening = match (task, inheritance) {
            (_, Some(inheritance)) => Opening::Continuing(inheritance),
            (Some(_), None) => Opening::Task,
            (None, None) => Opening::Intro,
        };
        Self::opened(prompt, Some(opening))
    }

    /// Words no harness has seen, which another prompt joins.
    fn unseen(words: Prompt) -> Self {
        Self::opened(words, Some(Opening::Moved))
    }

    fn handed_over(handover: Prompt, typed: Option<Prompt>) -> Self {
        Self {
            says: Says::HandedOver(HandedOver { handover, typed }),
            since: SystemTime::now(),
        }
    }

    /// All of it, as the harness is told.
    pub fn prompt(&self) -> Prompt {
        match &self.says {
            Says::Prompt { prompt, .. } => prompt.clone(),
            Says::HandedOver(HandedOver { handover, typed }) => match typed {
                Some(typed) => handover.clone().then(typed),
                None => handover.clone(),
            },
        }
    }

    fn handover(&self) -> Option<&Prompt> {
        match &self.says {
            Says::Prompt { .. } => None,
            Says::HandedOver(handed) => Some(&handed.handover),
        }
    }

    /// What goes to another harness whatever is handed over to that, as words
    /// another prompt joins.
    fn carried(self) -> Option<Self> {
        match self.says {
            Says::Prompt { prompt, opening } => {
                Some(Self::opened(prompt, opening.or(Some(Opening::Moved))))
            }
            Says::HandedOver(handed) => handed.typed.map(Self::unseen),
        }
    }

    /// As it goes to the repo its agent is moved to.
    fn moved(&self) -> Self {
        let says = match &self.says {
            Says::Prompt {
                prompt,
                opening: Some(_),
            } => {
                let words = String::from(UsersWords::from(prompt.as_str()));
                Says::Prompt {
                    prompt: words.parse().unwrap_or_else(|_| prompt.clone()),
                    opening: Some(Opening::Moved),
                }
            }
            says @ (Says::Prompt { opening: None, .. } | Says::HandedOver(_)) => says.clone(),
        };
        Self {
            says,
            since: self.since,
        }
    }

    /// Whether it says more than how to begin.
    pub fn has_a_task(&self) -> bool {
        match &self.says {
            Says::Prompt { opening, .. } => *opening != Some(Opening::Intro),
            Says::HandedOver(_) => true,
        }
    }
}

/// The conversation the last launch of an agent opened.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Launches {
    Never,
    /// The record is from a binary that didn't say.
    #[default]
    Unrecorded,
    Into(TranscriptRef),
    /// It was never launched under its name, and goes on in the conversation
    /// of the agent it was moved from, or in the one it goes back to after a
    /// switch. What was reported under its name before is another agent's or
    /// harness's. An older binary can't read the record.
    Continuing {
        current: InConversation,
        earlier: BTreeMap<TranscriptRef, SystemTime>,
    },
    /// Switched to another harness: drop the previous harness's activity on
    /// launch and ask the new harness to resume its newest unclaimed
    /// conversation in this directory.
    ResumeLatest,
}

/// What an agent left by a switch to a harness it isn't known to have done
/// anything with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum CameFrom {
    /// It was in no conversation that is known to be its own.
    Unknown,
    Conversation {
        harness: HarnessId,
        current: InConversation,
        earlier: BTreeMap<TranscriptRef, SystemTime>,
    },
}

impl CameFrom {
    fn leaving(harness: HarnessId, own: &OwnConversation) -> Self {
        match own {
            OwnConversation::Last { current, earlier } => Self::Conversation {
                harness,
                current: current.clone(),
                earlier: earlier.clone(),
            },
            OwnConversation::NotYet | OwnConversation::Unrecorded { .. } => Self::Unknown,
        }
    }
}

/// The move of an agent's folder to a new repo, stored before anything is
/// done. It says nothing of how far that got: the disk does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Moving {
    to: RepoRoot,
    folder: FileNumber,
    since: SystemTime,
}

impl Moving {
    pub(crate) fn now(to: RepoRoot, folder: FileNumber) -> Self {
        Self {
            to,
            folder,
            since: SystemTime::now(),
        }
    }

    #[cfg(test)]
    pub(crate) fn but_to(&self, to: RepoRoot) -> Self {
        Self { to, ..self.clone() }
    }

    pub(crate) fn to(&self) -> &RepoRoot {
        &self.to
    }

    /// Whether the folder is there under its new name. Until it is, nothing
    /// was moved. Something can have made another where it was since.
    pub(crate) fn has_landed(&self) -> bool {
        FileNumber::of(self.to.path()) == Some(self.folder)
    }

    /// Whether a main checkout listed at the destination is only what this
    /// move listed or made.
    pub(crate) fn accounts_for_its_repo(&self) -> bool {
        let found = self.to.path().symlink_metadata();
        found.is_err_and(|e| e.kind() == io::ErrorKind::NotFound) || self.has_landed()
    }
}

/// Which side of a move a record is on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Side {
    Leaving(Moving),
    /// Made by the move for the agent in the new repo.
    Arrived(Moving),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRecord {
    harness: HarnessId,
    /// Sent on launches until the agent shows activity after it was recorded.
    #[serde(default)]
    pending: Option<PendingPrompt>,
    /// An older binary ignores it.
    #[serde(default)]
    launches: Launches,
    /// All that was typed to start an agent with no repo. An older binary
    /// ignores it and drops it when it rewrites the record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    task: Option<Prompt>,
    /// An older binary drops it as it does `task`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    moved: Option<Side>,
    /// Where the agent works. `None` in a record from an older binary, or one
    /// it rewrote, and for a path that isn't UTF-8.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    home: Option<PathBuf>,
    /// Optional model override passed to the harness on launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<crate::names::ModelName>,
    /// Set by a switch, until the agent has seen what waited or done anything
    /// else with its new harness. An older binary drops it as it does `task`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    came_from: Option<CameFrom>,
}

impl AgentRecord {
    pub fn new(harness: HarnessId, prompt: Option<Prompt>) -> Self {
        Self {
            harness,
            pending: prompt.map(PendingPrompt::now),
            launches: Launches::Never,
            task: None,
            moved: None,
            home: None,
            model: None,
            came_from: None,
        }
    }

    pub(crate) fn at_home(self, home: &Path) -> Self {
        Self {
            home: home.to_str().map(PathBuf::from),
            ..self
        }
    }

    /// An earlier build says it of an agent it moved only by the move.
    pub(crate) fn home(&self) -> Option<&Path> {
        let moved_to = || match &self.moved {
            Some(Side::Arrived(by)) => Some(by.to.path()),
            Some(Side::Leaving(_)) | None => None,
        };
        self.home.as_deref().or_else(moved_to)
    }

    /// The move its folder is on, or was when that was cut short.
    pub(crate) fn leaving(&self) -> Option<&Moving> {
        match &self.moved {
            Some(Side::Leaving(moving)) => Some(moving),
            Some(Side::Arrived(_)) | None => None,
        }
    }

    pub(crate) fn has_arrived_by(&self, moving: &Moving) -> bool {
        matches!(&self.moved, Some(Side::Arrived(by)) if by == moving)
    }

    pub(crate) fn set_out(self, moving: Moving) -> Self {
        Self {
            moved: Some(Side::Leaving(moving)),
            ..self
        }
    }

    pub(crate) fn staying(self) -> Self {
        Self {
            moved: None,
            ..self
        }
    }

    /// The record the agent of this one gets in the repo that `by` moved its
    /// folder to. An agent whose conversation isn't known gets its whole task
    /// again.
    pub(crate) fn arriving(&self, by: &Moving, own: &OwnConversation) -> Self {
        let waiting = self.pending.as_ref().map(PendingPrompt::moved);
        let (launches, pending) = match own {
            OwnConversation::Last { current, earlier } => {
                let launches = Launches::Continuing {
                    current: current.clone(),
                    earlier: earlier.clone(),
                };
                (launches, waiting)
            }
            OwnConversation::NotYet | OwnConversation::Unrecorded { .. } => {
                let pending = self.with_its_task(waiting).map(|pending| PendingPrompt {
                    since: by.since,
                    ..pending
                });
                (Launches::Never, pending)
            }
        };
        Self {
            harness: self.harness.clone(),
            pending,
            launches,
            task: None,
            moved: Some(Side::Arrived(by.clone())),
            home: None,
            model: None,
            came_from: self.came_from.clone(),
        }
        .at_home(by.to.path())
    }

    /// `waiting` behind the whole task. One that a conversation the agent can go
    /// back to has is only handed over, so it isn't sent there again.
    fn with_its_task(&self, waiting: Option<PendingPrompt>) -> Option<PendingPrompt> {
        let handover = waiting.as_ref().and_then(PendingPrompt::handover).cloned();
        let typed = waiting.and_then(PendingPrompt::carried).map(|p| p.prompt());
        let task = self
            .task
            .clone()
            .filter(|task| Some(task) != typed.as_ref());
        let after = |first: Option<Prompt>, then: Option<Prompt>| match (first, then) {
            (Some(first), Some(then)) => Some(first.then(&then)),
            (first, then) => first.or(then),
        };
        if handover.is_none() && self.way_back().is_none() {
            return after(task, typed).map(PendingPrompt::unseen);
        }
        match after(task, handover) {
            Some(handover) => Some(PendingPrompt::handed_over(handover, typed)),
            None => typed.map(PendingPrompt::unseen),
        }
    }

    /// The record of an agent with no repo that was started to do `task`.
    pub fn with_no_repo(harness: HarnessId, task: Prompt) -> Self {
        Self {
            pending: Some(PendingPrompt::opening(Intro::OwnFolder, Some(&task), None)),
            task: Some(task),
            ..Self::new(harness, None)
        }
    }

    /// The record of an agent whose worktree was just made, to go on from the
    /// one of `inheritance`.
    pub(crate) fn in_new_worktree(harness: HarnessId, inheritance: Option<Inheritance>) -> Self {
        Self {
            pending: Some(PendingPrompt::opening(Intro::Worktree, None, inheritance)),
            ..Self::new(harness, None)
        }
    }

    /// This agent's record for another launch. A new prompt replaces the
    /// pending one, with the intro and inheritance that one has while it is still
    /// pending, and joins one that was moved, switched or handed over. Without
    /// one the pending prompt stays.
    #[must_use]
    pub fn relaunched(self, prompt: Option<Prompt>) -> Self {
        let Some(prompt) = prompt else {
            return self;
        };
        let pending = match self.pending.as_ref().map(|pending| pending.says.clone()) {
            Some(Says::HandedOver(HandedOver { handover, typed })) => {
                let typed = match typed {
                    Some(typed) => typed.then(&prompt),
                    None => prompt,
                };
                PendingPrompt::handed_over(handover, Some(typed))
            }
            Some(Says::Prompt {
                prompt: waiting,
                opening: Some(opening),
            }) => match opening {
                Opening::Intro | Opening::Task => {
                    PendingPrompt::opening(self.intro(), Some(&prompt), None)
                }
                Opening::Continuing(inheritance) => {
                    PendingPrompt::opening(self.intro(), Some(&prompt), Some(inheritance))
                }
                Opening::Moved => PendingPrompt::unseen(waiting.then(&prompt)),
            },
            Some(Says::Prompt { opening: None, .. }) | None => PendingPrompt::now(prompt),
        };
        Self {
            pending: Some(pending),
            ..self
        }
    }

    fn intro(&self) -> Intro {
        match self.task {
            Some(_) => Intro::OwnFolder,
            None => Intro::Worktree,
        }
    }

    /// Switch to this harness and resume its newest unclaimed conversation in
    /// the directory on first launch, dropping the previous harness's activity.
    pub(crate) fn resume_latest(mut self) -> Self {
        self.launches = Launches::ResumeLatest;
        self
    }

    /// The record of this agent with another harness, which is told what is
    /// `handed` over, then what the user typed that still waits here. Only with
    /// nothing to tell it does it go on in one that it finds. `own` is the
    /// conversation it leaves, unless it has done nothing in that.
    pub(crate) fn switched(
        self,
        harness: HarnessId,
        handed: Option<Prompt>,
        own: &OwnConversation,
    ) -> Self {
        let carried = self.pending.and_then(PendingPrompt::carried);
        let pending = match handed {
            Some(handed) => {
                let typed = carried.map(|carried| carried.prompt());
                Some(PendingPrompt::handed_over(handed, typed))
            }
            None => carried,
        };
        let came_from = self
            .came_from
            .unwrap_or_else(|| CameFrom::leaving(self.harness, own));
        let switched = Self {
            pending,
            task: self.task,
            came_from: Some(came_from),
            ..Self::new(harness, None).resume_latest()
        };
        Self {
            launches: switched.launches().clone(),
            ..switched
        }
    }

    /// The record of this agent back with `harness`, in the conversation it left
    /// by a switch, with only what the user typed since.
    pub(crate) fn switched_back(&self, harness: &HarnessId) -> Option<Self> {
        let (left, own) = self.way_back()?;
        let launches = match own {
            OwnConversation::Last { current, earlier } if left == harness => {
                Launches::Continuing { current, earlier }
            }
            OwnConversation::Last { .. }
            | OwnConversation::NotYet
            | OwnConversation::Unrecorded { .. } => return None,
        };
        Some(Self {
            pending: self.pending.clone().and_then(PendingPrompt::carried),
            launches,
            task: self.task.clone(),
            ..Self::new(harness.clone(), None)
        })
    }

    /// The conversation it left by a switch, and the harness it had that with,
    /// while it isn't known to have done anything since.
    pub(crate) fn way_back(&self) -> Option<(&HarnessId, OwnConversation)> {
        match self.came_from.as_ref()? {
            CameFrom::Unknown => None,
            CameFrom::Conversation {
                harness,
                current,
                earlier,
            } => {
                let own = OwnConversation::Last {
                    current: current.clone(),
                    earlier: earlier.clone(),
                };
                Some((harness, own))
            }
        }
    }

    /// Whether what waits, if anything does, was there before its harness was
    /// first launched for this agent.
    pub(crate) fn is_new_to_its_harness(&self) -> bool {
        self.came_from.is_some()
    }

    pub(crate) fn handover(&self) -> Option<&Prompt> {
        self.pending.as_ref()?.handover()
    }

    pub fn model(&self) -> Option<&crate::names::ModelName> {
        self.model.as_ref()
    }

    pub(crate) fn with_model(mut self, model: Option<crate::names::ModelName>) -> Self {
        self.model = model;
        self
    }

    /// Launched by a binary that didn't record the conversation.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn launched_unrecorded(mut self) -> Self {
        self.launches = Launches::Unrecorded;
        self
    }

    /// Launched into the conversation at `at`.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn launched_into(mut self, at: TranscriptRef) -> Self {
        self.launches = Launches::Into(at);
        self
    }

    /// What waits is never sent into a conversation that was only found, so an
    /// agent that would resume one starts a new one while a prompt waits.
    pub fn launches(&self) -> &Launches {
        match (&self.launches, &self.pending) {
            (Launches::ResumeLatest, Some(_)) => &Launches::Never,
            (launches, _) => launches,
        }
    }

    pub fn harness(&self) -> &HarnessId {
        &self.harness
    }

    pub fn task(&self) -> Option<&Prompt> {
        self.task.as_ref()
    }

    pub fn pending(&self) -> Option<&PendingPrompt> {
        self.pending.as_ref()
    }

    /// This record with the pending prompt `other` has.
    #[must_use]
    pub(crate) fn with_pending_of(mut self, other: &Self) -> Self {
        self.pending.clone_from(&other.pending);
        self
    }

    /// The agent has seen its pending prompt, so it's no longer sent and there
    /// is no way back from what it did with it.
    pub fn acknowledge(&mut self, _: Seen) {
        self.pending = None;
        self.came_from = None;
    }
}

/// Activity a harness observed at or after a prompt was recorded. Only
/// harnesses should construct one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seen(SystemTime);

impl Seen {
    pub fn at(activity: SystemTime) -> Self {
        Self(activity)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{path}: {detail}")]
    Corrupt { path: PathBuf, detail: String },
    #[error(transparent)]
    OtherCase(#[from] OtherCase),
}

/// What is kept under another spelling of a name, on a disk that ignores case.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OtherCase {
    #[error("{0} has that name, since case is ignored")]
    Agent(SessionName),
    /// Only this scratch directory, so no agent is found by its name.
    #[error("{} is in the way, since case is ignored", .0.display())]
    Scratch(PathBuf),
}

/// Why the config wasn't replaced. It is as it was.
#[derive(Debug, thiserror::Error)]
pub enum ReplaceError {
    #[error("{} changed while it was being saved", .0.display())]
    Changed(PathBuf),
    #[error("{} is read-only", .0.display())]
    ReadOnly(PathBuf),
    #[error("{} has other hard links, which wouldn't get the change", .0.display())]
    HardLinked(PathBuf),
    #[error("writing {}: {error}", .path.display())]
    Io { path: PathBuf, error: io::Error },
}

/// The config the user writes by hand.
pub trait ConfigFile: Send + Sync {
    fn path(&self) -> &Path;

    /// `None` when there is no file.
    fn text(&self) -> io::Result<Option<String>>;

    /// Refused when the file no longer holds `seen`.
    fn replace(&self, seen: Option<&str>, text: &str) -> Result<(), ReplaceError>;
}

/// A one-time message to the user, shown once per state directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hint {
    /// Where to choose the leave key and the always-on chords.
    Keys,
}

impl Hint {
    pub fn name(self) -> &'static str {
        match self {
            Self::Keys => "keys",
        }
    }
}

/// On a disk that ignores case, what is kept under a name can be another
/// spelling's. Reading it then finds nothing, and changing it is refused as
/// [`StoreError::OtherCase`].
pub trait Store: Send + Sync {
    /// Whether `hint` was shown before.
    fn hint_shown(&self, hint: Hint) -> Result<bool, StoreError>;
    /// Records that `hint` was shown.
    fn mark_hint_shown(&self, hint: Hint) -> Result<(), StoreError>;
    /// Pinned sessions in pin order.
    fn pinned(&self) -> Result<Vec<SessionName>, StoreError>;
    /// Pins `name` last. Already pinned is fine.
    fn pin(&self, name: &SessionName) -> Result<(), StoreError>;
    /// Unpinned already is fine.
    fn unpin(&self, name: &SessionName) -> Result<(), StoreError>;
    fn record(&self, name: &SessionName) -> Result<Option<AgentRecord>, StoreError>;
    /// Stores `record` for `name` if its record is still `before`, in one step
    /// no other write can come between. Otherwise nothing is written. Refused
    /// for any name with an [`other_case`](Self::other_case).
    fn replace_record(
        &self,
        name: &SessionName,
        before: Option<&AgentRecord>,
        record: &AgentRecord,
    ) -> Result<Replaced, StoreError>;
    /// [`replace_record`](Self::replace_record), which also writes nothing
    /// unless the record of `from` is still the one it was made with, in the
    /// same step.
    fn replace_record_from(
        &self,
        from: &Deletable,
        name: &SessionName,
        before: Option<&AgentRecord>,
        record: &AgentRecord,
    ) -> Result<Replaced, StoreError>;
    /// Drops the session's pin, record and activity if its record is still
    /// the one `session` was made with. Otherwise nothing is dropped. With no
    /// record there is none to refuse for, so another spelling's is left.
    fn forget(&self, session: &Deletable) -> Result<Replaced, StoreError>;
    /// `name`'s own directory for temporary files, made if missing. It
    /// outlives the session, and only [`remove_scratch`](Self::remove_scratch)
    /// deletes it. The agent can change what is there, so a link in its place
    /// is taken away.
    fn scratch(&self, name: &SessionName) -> Result<PathBuf, StoreError>;
    /// Keeps the conversation handed over to `name` in its scratch directory
    /// and gives the file. A link the agent left there is replaced.
    fn save_handoff(&self, name: &SessionName, markdown: &str) -> Result<PathBuf, StoreError>;
    /// `name`'s scratch directory if one has been made, never making one, so
    /// a read can't bring back one that removal deleted.
    fn existing_scratch(&self, name: &SessionName) -> Result<Option<PathBuf>, StoreError>;
    /// Keeps the scratch directory of `from` under `to` instead. Nothing when
    /// `from` has none, and an error when `to` has one with something in it.
    fn move_scratch(&self, from: &Deletable, to: &SessionName) -> Result<(), StoreError>;
    /// Deletes the scratch directory kept under the name and everything in it.
    /// One never made is nothing to delete.
    fn remove_scratch(&self, own: &OwnName) -> Result<(), StoreError>;
    /// Appends `message` to the error log. It can't fail the caller.
    fn note(&self, message: &str);
    /// Applies what `name`'s harness reported to its activity.
    fn report(&self, name: &SessionName, event: Reported) -> Result<(), StoreError>;
    /// The user has looked at `name`: a finished activity stops being news.
    fn acknowledge(&self, name: &SessionName) -> Result<(), StoreError>;
    /// Applies what `name`'s transcript showed to its activity. One that has
    /// moved on since `to` was proved is left alone.
    fn apply(&self, name: &SessionName, to: &Move) -> Result<(), StoreError>;
    /// Keeps `title` with `name`'s activity while it is still in the
    /// conversation at `at`.
    fn entitle(
        &self,
        name: &SessionName,
        at: &TranscriptRef,
        title: &GivenTitle,
    ) -> Result<(), StoreError>;
    /// The sessions that have a record, without reading the records.
    fn recorded(&self) -> Result<Vec<SessionName>, StoreError>;
    /// What another spelling of `name` has where it would be kept under
    /// `name`.
    fn other_case(&self, name: &SessionName) -> Option<OtherCase>;
    /// `name`'s latest activity, if it has any.
    fn activity(&self, name: &SessionName) -> Result<Option<Activity>, StoreError>;
    /// Every agent's latest activity.
    fn activities(&self) -> Result<HashMap<SessionName, Activity>, StoreError>;
    /// The agent last selected in the TUI, to start on next time.
    fn last_selected(&self) -> Result<Option<SessionName>, StoreError>;
    fn set_last_selected(&self, name: &SessionName) -> Result<(), StoreError>;
    /// Repos listed in the TUI whether or not anything runs in them, in
    /// the order they were listed.
    fn repos(&self) -> Result<Vec<RepoRoot>, StoreError>;
    /// Lists `repo` last.
    fn list_repo(&self, repo: &RepoRoot) -> Result<Listing, StoreError>;
    fn unlist_repo(&self, repo: &RepoRoot) -> Result<Unlisting, StoreError>;
    /// The groups the user closed in the TUI, listed or not. What isn't
    /// understood is left out, and every write keeps it for the version that
    /// wrote it.
    fn closed_groups(&self) -> Result<HashSet<Group>, StoreError>;
    /// Closed already is fine.
    fn close_group(&self, group: &Group) -> Result<(), StoreError>;
    /// Open already is fine.
    fn open_group(&self, group: &Group) -> Result<(), StoreError>;
}

/// What replacing or forgetting a record did.
#[must_use = "a record that had changed was left as it is"]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Replaced {
    Done,
    Changed,
}

/// What listing a repo did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Listing {
    Added,
    AlreadyListed,
}

/// What unlisting a repo did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unlisting {
    Dropped,
    NotListed,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::Talk;

    fn branch(name: &str) -> BranchName {
        name.parse().expect("parses")
    }

    #[test]
    fn a_checkout_is_compared_to_the_base_it_tracks_or_to_nothing() {
        let base = || BranchBase::from(&crate::testing::remote_branch("main", "a1"));
        assert_eq!(
            Compared::of(Checkout::Branch(branch("main")), Some(base())),
            Compared::Trunk {
                branch: branch("main"),
                base: base()
            }
        );
        assert_eq!(
            Compared::of(Checkout::Branch(branch("fix")), Some(base())),
            Compared::Branch {
                branch: branch("fix"),
                base: base()
            }
        );
        assert_eq!(
            Compared::of(Checkout::Detached("abc1234".into()), Some(base())),
            Compared::Detached {
                sha: "abc1234".into(),
                base: base()
            }
        );
        let unbased = Compared::of(Checkout::Branch(branch("wip")), None);
        assert_eq!((unbased.head(), unbased.base()), ("wip", None));
    }

    #[test]
    fn a_call_has_taken_no_time_until_it_finishes() {
        let took = Some(Duration::from_secs(2));
        assert_eq!(CallState::Running.took(), None);
        assert_eq!(
            CallState::Done {
                summary: Summary::NoOutput,
                took
            }
            .took(),
            took
        );
    }

    #[test]
    fn an_untracked_files_lines_count_as_added_in_the_totals() {
        let changes = [
            Change::untracked("new.rs", Added::Counted(7)),
            Change::untracked("logo.png", Added::Binary),
            Change::untracked("big.log", Added::Unread),
        ];
        assert_eq!(
            DiffStat::of(&changes),
            DiffStat {
                files: 3,
                added: 7,
                removed: 0
            }
        );
    }

    #[test]
    fn an_untracked_file_is_new_even_when_it_has_no_lines() {
        assert_eq!(
            Change::untracked("empty", Added::Counted(0)).count(),
            Count::New(Added::Counted(0))
        );
        assert_eq!(
            Change::tracked("f", Lines::Unknown, TrackedState::Committed).count(),
            Count::Nothing
        );
    }

    #[test]
    fn a_moved_record_from_before_it_carried_a_prompt_and_a_title_reads() {
        let current = Current {
            at: TranscriptRef::new("/t/a.jsonl"),
            talk: Talk::Spoken,
        };
        let json = serde_json::json!({"continuing": {"current": current, "earlier": {}}});
        let known = InConversation {
            prompt: Some("go".into()),
            title: "Graph".parse().ok(),
            ..current.clone().into()
        };
        let continuing = |current| Launches::Continuing {
            current,
            earlier: BTreeMap::new(),
        };
        let read = |json| serde_json::from_value::<Launches>(json).expect("reads");
        assert_eq!(read(json), continuing(current.into()));
        let saved = serde_json::to_value(continuing(known.clone())).expect("writes");
        assert_eq!(saved["continuing"]["current"]["talk"], "spoken");
        assert_eq!(read(saved), continuing(known));
    }

    #[test]
    fn a_first_prompt_is_shown_as_the_users_words_and_any_other_as_it_is() {
        let harness: HarnessId = "claude".parse().expect("parses");
        let task = "Task: pull the stats\n\nTask:\n\nand rank them";
        let prompt: Prompt = task.parse().expect("parses");
        for record in [
            AgentRecord::with_no_repo(harness.clone(), prompt.clone()),
            AgentRecord::in_new_worktree(harness, None).relaunched(Some(prompt)),
        ] {
            let sent = record.pending().expect("waits").prompt();
            assert_ne!(sent.as_str(), task);
            assert_eq!(String::from(UsersWords::from(sent.as_str())), task);
        }
        assert_eq!(String::from(UsersWords::from(task)), task);
        for sent in [
            Intro::OwnFolder.opening().to_owned(),
            Intro::OwnFolder.sent().replace("`agent ", "`intern "),
            format!("{} Worded another way.", Intro::Worktree.opening()),
        ] {
            let labelled = format!("{sent}\n\nTask:\n\n{task}");
            assert_eq!(String::from(UsersWords::from(labelled.as_str())), task);
        }
        for command in [
            "run `agent move <path>`, which ends this session",
            "run `agent attach <new-name> --seed <file> --repo <path>`",
        ] {
            assert!(Intro::OwnFolder.sent().contains(command), "{command}");
        }
        for intro in Intro::ALL {
            let alone = UsersWords::from(intro.sent().as_str());
            assert_eq!(String::from(alone), intro.sent());
        }
    }

    #[test]
    fn prompts_stored_as_these_show_only_what_the_user_typed() {
        for (stored, typed) in [
            (
                "This worktree is detached at the repo's default branch. Once you understand the \
                 task, create a branch with `git checkout -b <kebab-case-name>` named for it before \
                 making any changes.\n\nTask:\n\nfix the flaky test",
                "fix the flaky test",
            ),
            (
                "You are in a folder of your own, with no repo. Keep what you make in it. Read the \
                 user's repos where they are, and don't change them unless asked to. When the user \
                 wants this to be a repo, run `agent move <path>`, which ends this session and \
                 carries you on there.\n\nTask:\n\npull the stats",
                "pull the stats",
            ),
            (
                "This worktree is detached at the repo's default branch. Once you understand the \
                 task, create a branch with `git checkout -b <kebab-case-name>` named for it before \
                 making any changes.\n\nTask, continuing from another agent:\n\nmake it a rake \
                 task\n\nThe agent it continues from:\nIt had no repo, and may still be running. \
                 Read what it left and copy what you need, but don't change any of it.\n\nIt was \
                 asked:\n> pull the stats\n\nIt left:\n- its folder: \"/w/.no-repo/stats\"",
                "make it a rake task",
            ),
        ] {
            assert_eq!(String::from(UsersWords::from(stored)), typed, "{stored}");
        }
    }

    #[test]
    fn a_file_only_git_status_lists_has_no_counts_to_add() {
        let listed = Change::listed(&Uncommitted {
            path: "f.rs".into(),
            state: FileState::Conflicted,
        });
        assert_eq!(listed.lines(), Lines::Unknown);
        assert_eq!(
            DiffStat::of(&[listed]),
            DiffStat {
                files: 1,
                added: 0,
                removed: 0
            }
        );
    }
}
