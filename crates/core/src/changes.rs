use std::path::PathBuf;

use crate::branches::Checkout;
use crate::names::BranchName;
use crate::revision::{BranchBase, Commit, ReadRange};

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

#[cfg(test)]
mod tests {
    use super::*;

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
