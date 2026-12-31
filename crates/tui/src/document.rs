//! What the main view [0] reads when it isn't the terminal: documents
//! loaded off the UI thread, a cache of the last few, and the scroll
//! position of the one on screen.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_core::activity::{AgentId, TaskId};
use agent_core::model::RepoKey;
use agent_core::names::{BranchName, SessionName};
use agent_core::paths::RepoRoot;
use agent_core::ports::{BranchLog, Change, Checkout, Compared, DiffBase, FileDiff};
use agent_core::revision::{BranchRange, Commit, CommitSha, DiffRange, ReadRange};
use ratatui::text::Line;

use crate::branches::{MissingBranch, Unbased, WholeStack};
use crate::cause::Cause;
use crate::model::Tips;
use crate::review::LineInfo;
use crate::track::FactsEpoch;

/// The cursor must rest on a file this long before its diff is asked for, so
/// holding `j` doesn't start a read per file.
pub const REST: Duration = Duration::from_millis(60);
/// A document that takes longer than this shows `loading`.
pub const LOADING_AFTER: Duration = Duration::from_millis(150);
/// Documents kept, the least recently shown going first.
const CACHE: usize = 32;
/// And at most this much text, so a few huge diffs can't hold the memory.
const BUDGET: usize = 8 * 1024 * 1024;
/// A read that failed is asked again after this long.
pub const ERROR_TTL: Duration = Duration::from_secs(5);

/// A changed file's diff: whose it is, which file, and the numstat line it
/// was read at, so a file that changed again is a different document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffKey {
    pub name: SessionName,
    pub change: Change,
    /// What the diff is read against, so the same file in the other view
    /// of [3] is another document.
    pub base: DiffBase,
    /// A file edited without its counts changing is a different document.
    pub epoch: FactsEpoch,
}

/// A folder in [3]: the files under it in the tree's order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderKey {
    pub name: SessionName,
    pub path: PathBuf,
    pub files: Vec<Change>,
    pub of: FolderOf,
}

/// What the diffs of a folder's files are read from. A newer epoch of the
/// facts, or a branch that moved, is another document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderOf {
    Checkout {
        base: DiffBase,
        epoch: FactsEpoch,
    },
    Range {
        repo: RepoRoot,
        read: ReadRange,
        tips: Tips,
    },
}

impl FolderKey {
    pub fn range(&self) -> Option<&DiffRange> {
        match &self.of {
            FolderOf::Checkout { .. } => None,
            FolderOf::Range { read, .. } => Some(read.range()),
        }
    }
}

/// Files of a folder whose diffs are read, at most.
pub const FOLDER_FILES: usize = 20;
/// Diff lines of a folder kept in all, over its files.
pub const FOLDER_LINES: usize = 5000;

/// One file's section of a folder's diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderFile {
    pub change: Change,
    pub diff: Result<FileDiff, Cause>,
}

/// A folder's diffs: the first files that fit the budget, and how many
/// were left out.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FolderDocs {
    pub files: Vec<FolderFile>,
    pub more_files: usize,
}

/// The diffs of `files` in order until [`FOLDER_FILES`] files or
/// [`FOLDER_LINES`] lines are reached. `reuse` holds diffs already read,
/// and `read` reads the rest.
pub fn assemble(
    files: &[Change],
    mut reuse: Vec<(PathBuf, FileDiff)>,
    mut read: impl FnMut(&Change) -> Result<FileDiff, Cause>,
) -> FolderDocs {
    let mut out = FolderDocs::default();
    let mut used = 0;
    for (at, change) in files.iter().enumerate() {
        if at >= FOLDER_FILES || used >= FOLDER_LINES {
            out.more_files = files.len() - at;
            break;
        }
        let mut diff = match reuse.iter().position(|(path, _)| *path == change.path) {
            Some(i) => Ok(reuse.swap_remove(i).1),
            None => read(change),
        };
        if let Ok(FileDiff::Text { lines, more }) = &mut diff {
            let room = FOLDER_LINES - used;
            if lines.len() > room {
                *more += lines.len() - room;
                lines.truncate(room);
            }
            used += lines.len();
        }
        out.files.push(FolderFile {
            change: change.clone(),
            diff,
        });
    }
    out
}

/// A branch's log: whose it is and the counts it was read at, so a branch
/// that gained a commit or a dirty file is a different document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchKey {
    pub name: SessionName,
    pub ahead: usize,
    pub behind: usize,
    pub dirty: usize,
    pub compared: Compared,
    /// As in [`DiffKey`], so a swapped commit shows.
    pub epoch: FactsEpoch,
}

/// A commit's diff: the files it changed, read when it is opened from the
/// branch view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitKey {
    pub name: SessionName,
    pub commit: Commit,
}

/// A file diff in a git ref range (`base...head`) or a single commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RangeDiffKey {
    pub agent: SessionName,
    pub repo: RepoRoot,
    pub read: ReadRange,
    pub tips: Tips,
    pub change: Change,
}

/// A git ref range (`base..head`) of a non-HEAD branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RangeBranchKey {
    pub agent: SessionName,
    pub repo: RepoRoot,
    pub range: BranchRange,
    pub tips: Tips,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackKey {
    pub agent: SessionName,
    pub repo: RepoRoot,
    pub stack: WholeStack,
}

/// A document read off the UI thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    Commit(CommitKey),
    Diff(DiffKey),
    Branch(BranchKey),
    Folder(FolderKey),
    RangeDiff(RangeDiffKey),
    RangeBranch(RangeBranchKey),
}

/// What one read answers: an agent's file, or one of its branches. A newer
/// read for the same slot replaces an older one that hasn't started.
pub type Slot = (SessionName, PathBuf);

fn in_range(range: &DiffRange, path: &Path) -> PathBuf {
    PathBuf::from(format!("range:{range}:{}", path.display()))
}

impl Key {
    pub fn commits_of(&self) -> Option<Checkout> {
        match self {
            Self::Branch(key) => Some(key.compared.checkout()),
            Self::RangeBranch(key) => Some(Checkout::Branch(key.range.head.clone())),
            Self::Commit(_) | Self::Diff(_) | Self::Folder(_) | Self::RangeDiff(_) => None,
        }
    }

    pub fn slot(&self) -> Slot {
        match self {
            Self::Diff(key) => (key.name.clone(), key.change.path.clone()),
            Self::Branch(key) => (
                key.name.clone(),
                PathBuf::from(format!("head:{}", key.compared.head())),
            ),
            Self::Folder(key) => {
                let path = match key.range() {
                    Some(range) => in_range(range, &key.path),
                    None => key.path.clone(),
                };
                (key.name.clone(), path)
            }
            Self::Commit(key) => (
                key.name.clone(),
                PathBuf::from(format!("commit:{}", key.commit.sha)),
            ),
            Self::RangeDiff(key) => (
                key.agent.clone(),
                in_range(key.read.range(), &key.change.path),
            ),
            Self::RangeBranch(key) => (
                key.agent.clone(),
                PathBuf::from(format!("branch:{}", key.range)),
            ),
        }
    }

    pub fn name(&self) -> &SessionName {
        match self {
            Self::Diff(key) => &key.name,
            Self::Branch(key) => &key.name,
            Self::Folder(key) => &key.name,
            Self::Commit(key) => &key.name,
            Self::RangeDiff(key) => &key.agent,
            Self::RangeBranch(key) => &key.agent,
        }
    }
}

/// What a read found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Doc {
    Diff(FileDiff),
    Branch(BranchLog),
    Folder(FolderDocs),
}

impl Doc {
    /// Roughly how much memory it holds.
    fn bytes(&self) -> usize {
        let text = |diff: &FileDiff| match diff {
            FileDiff::Text { lines, .. } => lines.iter().map(String::len).sum(),
            FileDiff::Binary { .. } => 0,
        };
        match self {
            Self::Diff(diff) => text(diff),
            Self::Folder(docs) => docs
                .files
                .iter()
                .filter_map(|f| f.diff.as_ref().ok())
                .map(text)
                .sum(),
            Self::Branch(log) => {
                log.commits
                    .iter()
                    .map(|c| c.sha.as_str().len() + c.subject.len())
                    .sum::<usize>()
                    + log.uncommitted.len() * 64
            }
        }
    }
}

/// What the cursor is on that [0] reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hover {
    /// A changed file in [3].
    Diff(DiffKey),
    /// [3]'s readiness row.
    Branch(BranchKey),
    /// A folder in [3].
    Folder(FolderKey),
    /// A commit opened from the branch view.
    Commit(CommitKey),
    /// A file diff in a git ref range.
    RangeDiff(RangeDiffKey),
    /// A branch log in a git ref range.
    RangeBranch(RangeBranchKey),
    /// The whole stack the branch is in.
    WholeStack(Box<StackKey>),
    /// A branch with nothing to compare it with.
    Unbased(SessionName, BranchName, Unbased),
    /// A branch another is on, which isn't the agent's.
    Missing(SessionName, MissingBranch),
    /// The row the finished branches fold into.
    Finished(SessionName),
    /// [2]'s activity row.
    Activity(SessionName),
    /// A subagent row in [2].
    Subagent(SessionName, AgentId),
    /// A background command row in [2].
    Command(SessionName, TaskId),
    /// A repo row in [1]: nothing to read, but a summary to show.
    Repo(RepoKey),
}

/// What a scroll position belongs to, so another item starts afresh.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Item {
    File(SessionName, PathBuf),
    Branch(SessionName),
    Folder(SessionName, Option<DiffRange>, PathBuf),
    Commit(SessionName, CommitSha),
    RangeFile(SessionName, DiffRange, PathBuf),
    RangeBranch(SessionName, BranchRange),
    WholeStack(SessionName, BranchRange),
    Unbased(SessionName, BranchName),
    Finished(SessionName),
    Activity(SessionName),
    Subagent(SessionName, AgentId),
    Command(SessionName, TaskId),
    Repo(RepoKey),
}

impl Hover {
    fn item(&self) -> Item {
        match self {
            Self::Diff(key) => Item::File(key.name.clone(), key.change.path.clone()),
            Self::Branch(key) => Item::Branch(key.name.clone()),
            Self::Folder(key) => {
                Item::Folder(key.name.clone(), key.range().cloned(), key.path.clone())
            }
            Self::Commit(key) => Item::Commit(key.name.clone(), key.commit.sha.clone()),
            Self::RangeDiff(key) => Item::RangeFile(
                key.agent.clone(),
                key.read.range().clone(),
                key.change.path.clone(),
            ),
            Self::RangeBranch(key) => Item::RangeBranch(key.agent.clone(), key.range.clone()),
            Self::WholeStack(key) => Item::WholeStack(key.agent.clone(), key.stack.range.clone()),
            Self::Unbased(name, branch, _)
            | Self::Missing(name, MissingBranch { name: branch, .. }) => {
                Item::Unbased(name.clone(), branch.clone())
            }
            Self::Finished(name) => Item::Finished(name.clone()),
            Self::Activity(name) => Item::Activity(name.clone()),
            Self::Subagent(name, id) => Item::Subagent(name.clone(), id.clone()),
            Self::Command(name, id) => Item::Command(name.clone(), id.clone()),
            Self::Repo(key) => Item::Repo(key.clone()),
        }
    }

    /// What the line cursor in it belongs to, if it has one.
    pub fn slot(&self) -> Option<Slot> {
        if let Self::Unbased(name, branch, _) = self {
            return Some((name.clone(), format!("unbased:{branch}").into()));
        }
        self.key().map(|key| key.slot())
    }

    /// The document a read has to produce for this, if it needs one.
    pub fn key(&self) -> Option<Key> {
        match self {
            Self::Diff(key) => Some(Key::Diff(key.clone())),
            Self::Branch(key) => Some(Key::Branch(key.clone())),
            Self::Folder(key) => Some(Key::Folder(key.clone())),
            Self::Commit(key) => Some(Key::Commit(key.clone())),
            Self::RangeDiff(key) => Some(Key::RangeDiff(key.clone())),
            Self::RangeBranch(key) => Some(Key::RangeBranch(key.clone())),
            Self::WholeStack(_)
            | Self::Unbased(..)
            | Self::Missing(..)
            | Self::Finished(_)
            | Self::Activity(_)
            | Self::Subagent(..)
            | Self::Command(..)
            | Self::Repo(_) => None,
        }
    }
}

pub type Loaded = Arc<Result<Doc, Cause>>;

/// The document the cursor is on, since when, and since when [0] has had
/// nothing current to show for it.
struct Wanted {
    key: Key,
    since: Instant,
    waiting: Option<Instant>,
}

struct Entry {
    key: Key,
    loaded: Loaded,
    at: Instant,
    bytes: usize,
}

/// What [0] has for the document the cursor is on.
pub enum Resolved<'a> {
    /// The document itself.
    Current(&'a Key, &'a Loaded),
    /// An earlier read of the same file or branch, until the new one lands.
    Stale(&'a Key, &'a Loaded),
    Missing,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Tail {
    /// Not a log, or not drawn as one yet.
    #[default]
    Off,
    Following,
    Paused,
    /// Paused, while what is drawn isn't a log for a moment (a read that
    /// failed, say): it resumes paused, not at the end.
    Suspended,
}

/// A document's rows at a width, with the diff lines behind them.
pub struct Laid {
    /// None for rows from the model, which every frame builds again.
    key: Option<Box<Key>>,
    width: usize,
    pub rows: Vec<Line<'static>>,
    pub lines: Vec<LineInfo>,
}

impl Laid {
    pub fn unread(width: usize, (rows, lines): (Vec<Line<'static>>, Vec<LineInfo>)) -> Self {
        Self {
            key: None,
            width,
            rows,
            lines,
        }
    }
}

/// Where a document sits in its room, and whether its log follows its end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placed {
    pub top: usize,
    tail: Tail,
}

impl Placed {
    pub fn following(self) -> bool {
        self.tail == Tail::Following
    }

    /// Whether the log was scrolled away from its end.
    pub fn paused(self) -> bool {
        self.tail == Tail::Paused
    }
}

#[derive(Default)]
pub struct Documents {
    /// Rows scrolled past, clamped when drawn.
    pub scroll: usize,
    /// Whether the document on screen is a log that follows its end:
    /// scrolling up pauses it and reaching the end resumes.
    tail: Tail,
    /// What the scroll belongs to: moving to another item starts afresh.
    item: Option<Item>,
    wanted: Option<Wanted>,
    requested: Vec<Key>,
    cache: Vec<Entry>,
    /// The last document that was current, so a file read again keeps its
    /// text on screen meanwhile.
    shown: Option<(Key, Loaded)>,
    /// Rows built from a document at a width, so a frame doesn't rebuild them.
    rows: Option<(Key, usize, Vec<Line<'static>>)>,
    /// The lines of the diff the rows show, for the cursor.
    lines: Vec<LineInfo>,
}

impl Documents {
    /// Follows the cursor: `hover` is what it's on, if [0] reads it.
    pub fn settle(&mut self, hover: Option<&Hover>, now: Instant) {
        let Some(hover) = hover else {
            *self = Self {
                requested: std::mem::take(&mut self.requested),
                cache: std::mem::take(&mut self.cache),
                scroll: self.scroll,
                ..Self::default()
            };
            return;
        };
        let item = hover.item();
        if self.item.as_ref() != Some(&item) {
            self.item = Some(item);
            self.scroll = 0;
            self.tail = match self.tail {
                Tail::Off | Tail::Suspended => Tail::Off,
                Tail::Following | Tail::Paused => Tail::Following,
            };
        }
        let Some(key) = hover.key() else {
            self.wanted = None;
            self.shown = None;
            return;
        };
        self.cache
            .retain(|e| e.loaded.is_ok() || now < e.at + ERROR_TTL);
        if self.wanted.as_ref().map(|w| &w.key) != Some(&key) {
            self.wanted = Some(Wanted {
                key: key.clone(),
                since: now,
                waiting: None,
            });
        }
        if self
            .shown
            .as_ref()
            .is_some_and(|(k, _)| k.slot() != key.slot())
        {
            self.shown = None;
        }
        let hit = self.cache.iter().position(|e| e.key == key);
        if let Some(at) = hit {
            let entry = self.cache.remove(at);
            self.shown = Some((entry.key.clone(), entry.loaded.clone()));
            self.cache.push(entry);
        }
        if let Some(wanted) = &mut self.wanted {
            wanted.waiting = match hit {
                Some(_) => None,
                None => wanted.waiting.or(Some(now)),
            };
        }
    }

    /// The hovered document, once the cursor has rested on it and nothing
    /// has it or is reading it.
    pub fn due(&mut self, now: Instant) -> Option<Key> {
        let wanted = self.wanted.as_ref()?;
        let due = now >= wanted.since + REST
            && !self.cache.iter().any(|e| e.key == wanted.key)
            && !self.requested.contains(&wanted.key);
        let key = due.then(|| wanted.key.clone())?;
        self.requested.push(key.clone());
        Some(key)
    }

    /// A read finished. Whatever it was for is cached, shown or not, unless
    /// it failed, which is shown for a few seconds and then asked again.
    /// Older requests for the same slot were replaced and won't answer.
    pub fn loaded(&mut self, key: &Key, result: Result<Doc, Cause>, now: Instant) {
        let Some(at) = self.requested.iter().position(|k| k == key) else {
            return;
        };
        let slot = key.slot();
        let mut index = 0;
        self.requested.retain(|k| {
            let drop = index <= at && k.slot() == slot;
            index += 1;
            !drop
        });
        self.cache.retain(|e| e.key != *key);
        let bytes = result.as_ref().map_or(0, Doc::bytes);
        self.cache.push(Entry {
            key: key.clone(),
            loaded: Arc::new(result),
            at: now,
            bytes,
        });
        self.rows = None;
        while self.cache.len() > 1
            && (self.cache.len() > CACHE
                || self.cache.iter().map(|e| e.bytes).sum::<usize>() > BUDGET)
        {
            self.cache.remove(0);
        }
    }

    /// Diffs of `folder`'s files already read from what it is of.
    pub fn cached_diffs(&self, folder: &FolderKey) -> Vec<(PathBuf, FileDiff)> {
        self.cache
            .iter()
            .filter_map(|e| {
                let Ok(Doc::Diff(diff)) = e.loaded.as_ref() else {
                    return None;
                };
                let (name, change, same) = match (&e.key, &folder.of) {
                    (Key::Diff(key), FolderOf::Checkout { base, epoch }) => (
                        &key.name,
                        &key.change,
                        key.base == *base && key.epoch == *epoch,
                    ),
                    (Key::RangeDiff(key), FolderOf::Range { repo, read, tips }) => (
                        &key.agent,
                        &key.change,
                        key.repo == *repo && key.read == *read && key.tips == *tips,
                    ),
                    _ => return None,
                };
                let listed = |c: &Change| c.path == change.path && c.kind == change.kind;
                (same && *name == folder.name && folder.files.iter().any(listed))
                    .then(|| (change.path.clone(), diff.clone()))
            })
            .collect()
    }

    /// Marks `key` as requested when it isn't cached or already in flight.
    /// Returns `true` when the caller should dispatch a read for it.
    pub fn request(&mut self, key: &Key) -> bool {
        if self.cache.iter().any(|e| e.key == *key) || self.requested.contains(key) {
            return false;
        }
        self.requested.push(key.clone());
        true
    }

    /// What [0] has for the hovered document.
    pub fn resolve(&self) -> Resolved<'_> {
        let (Some(wanted), Some((key, loaded))) = (&self.wanted, &self.shown) else {
            return Resolved::Missing;
        };
        if *key == wanted.key {
            Resolved::Current(key, loaded)
        } else if key.slot() == wanted.key.slot() {
            Resolved::Stale(key, loaded)
        } else {
            Resolved::Missing
        }
    }

    /// The rows last built for a document.
    pub fn cached(&self) -> &[Line<'static>] {
        self.rows.as_ref().map_or(&[], |(_, _, rows)| rows)
    }

    /// The diff lines behind the rows last built.
    pub fn lines(&self) -> &[LineInfo] {
        &self.lines
    }

    /// Rows and the diff lines behind them for the document under `key` at
    /// `width`, unless they are already kept. A frame that builds them hands
    /// them back to be kept with [`Self::keep`], so the next one needn't.
    pub fn laid(
        &self,
        key: &Key,
        width: usize,
        build: impl FnOnce() -> (Vec<Line<'static>>, Vec<LineInfo>),
    ) -> Option<Laid> {
        if self
            .rows
            .as_ref()
            .is_some_and(|(k, w, _)| k == key && *w == width)
        {
            return None;
        }
        let (rows, lines) = build();
        Some(Laid {
            key: Some(Box::new(key.clone())),
            width,
            rows,
            lines,
        })
    }

    pub fn keep(&mut self, laid: Laid) {
        self.rows = laid.key.map(|key| (*key, laid.width, laid.rows));
        self.lines = laid.lines;
    }

    pub fn invalidate_layout(&mut self) {
        self.rows = None;
    }

    /// Whether what's shown is for an earlier cursor position and the read
    /// is taking long enough to say so.
    pub fn loading(&self, now: Instant) -> bool {
        self.wanted
            .as_ref()
            .and_then(|w| w.waiting)
            .is_some_and(|since| now >= since + LOADING_AFTER)
    }

    pub fn scroll_by(&mut self, delta: isize) {
        self.scroll = self.scroll.saturating_add_signed(delta);
        if delta < 0 {
            self.pause();
        }
    }

    /// Stops following the end of a log without moving.
    pub fn pause(&mut self) {
        self.tail = match self.tail {
            Tail::Following => Tail::Paused,
            Tail::Off => Tail::Suspended,
            tail => tail,
        };
    }

    pub fn scroll_to_start(&mut self) {
        self.scroll = 0;
        self.pause();
    }

    /// Past the last row, which drawing clamps to it, and following again.
    pub fn scroll_to_end(&mut self) {
        self.scroll = usize::MAX;
        self.tail = match self.tail {
            Tail::Paused => Tail::Following,
            Tail::Suspended => Tail::Off,
            tail => tail,
        };
    }

    /// The first row shown of `total` rows in `height`, and whether the
    /// log on screen then follows its end. A log that follows its end stays
    /// on it as rows are added until scrolled up, and following resumes on
    /// reaching the end again. Drawing shows this without keeping it.
    pub fn placed(&self, total: usize, height: usize, tails: bool) -> Placed {
        let last = total.saturating_sub(height);
        let scroll = if self.tail == Tail::Following && !tails {
            0
        } else {
            self.scroll
        };
        let top = if tails && matches!(self.tail, Tail::Off | Tail::Following) {
            last
        } else {
            scroll.min(last)
        };
        let tail = match (tails, self.tail) {
            (false, Tail::Off | Tail::Following) => Tail::Off,
            (false, Tail::Paused | Tail::Suspended) => Tail::Suspended,
            (true, Tail::Off | Tail::Following) => Tail::Following,
            (true, Tail::Paused | Tail::Suspended) if top >= last => Tail::Following,
            (true, Tail::Paused | Tail::Suspended) => Tail::Paused,
        };
        Placed { top, tail }
    }

    /// Keeps the scroll and following [`Self::placed`] settled on, once a
    /// draw has shown them.
    pub fn place(&mut self, total: usize, height: usize, tails: bool) -> usize {
        let placed = self.placed(total, height, tails);
        self.tail = placed.tail;
        self.scroll = placed.top;
        placed.top
    }

    /// Whether the log on screen follows its end.
    #[cfg(test)]
    pub fn following(&self) -> bool {
        self.tail == Tail::Following
    }

    /// Whether the log on screen was scrolled away from its end.
    pub fn paused(&self) -> bool {
        self.tail == Tail::Paused
    }

    /// Scrolls just far enough that rows `start..end` show in `height`.
    pub fn reveal(&mut self, start: usize, end: usize, height: usize) {
        let top = self.scroll;
        if start < top {
            self.scroll = start;
        } else if end > top + height {
            self.scroll = end.saturating_sub(height).min(start);
        }
    }

    /// Drops everything about an agent that's gone.
    pub fn forget(&mut self, known: impl Fn(&SessionName) -> bool) {
        self.cache.retain(|e| known(e.key.name()));
        self.requested.retain(|k| known(k.name()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_core::ports::{Checkout, Lines, TrackedState};

    fn fork() -> DiffBase {
        DiffBase::Fork(crate::fixtures::origin_main())
    }

    fn key(path: &str, added: usize) -> DiffKey {
        DiffKey {
            name: "fix".parse().expect("parses"),
            change: Change::tracked(
                path,
                Lines::Counted { added, removed: 0 },
                TrackedState::Committed,
            ),
            base: fork(),
            epoch: FactsEpoch::ORIGIN,
        }
    }

    fn diff(text: &str) -> Doc {
        Doc::Diff(FileDiff::Text {
            lines: vec![text.into()],
            more: 0,
        })
    }

    fn path_of(docs: &Documents) -> Option<PathBuf> {
        match docs.shown.as_ref().map(|(k, _)| k) {
            Some(Key::Diff(key)) => Some(key.change.path.clone()),
            _ => None,
        }
    }

    #[test]
    fn a_read_starts_after_the_cursor_rests_and_the_old_document_stays_until_it_lands() {
        let mut docs = Documents::default();
        let t0 = Instant::now();
        docs.settle(Some(&Hover::Diff(key("a", 1))), t0);
        assert_eq!(docs.due(t0), None, "not at once");
        let a = docs.due(t0 + REST).expect("after the rest");
        assert_eq!(docs.due(t0 + REST), None, "once");
        docs.loaded(&a, Ok(diff("a")), t0);
        docs.settle(Some(&Hover::Diff(key("a", 1))), t0 + REST);
        assert_eq!(path_of(&docs), Some("a".into()));

        let t1 = t0 + REST * 2;
        docs.settle(Some(&Hover::Diff(key("b", 2))), t1);
        assert_eq!(path_of(&docs), None, "a never stands in for b");
        assert!(!docs.loading(t1 + Duration::from_millis(100)));
        assert!(docs.loading(t1 + LOADING_AFTER));
        let b = docs.due(t1 + REST).expect("b is read");
        docs.loaded(&b, Ok(diff("b")), t0);
        docs.settle(Some(&Hover::Diff(key("b", 2))), t1 + REST);
        assert_eq!(path_of(&docs), Some("b".into()));
        assert!(!docs.loading(t1 + Duration::from_secs(9)));

        docs.settle(Some(&Hover::Diff(key("a", 1))), t1 + REST * 2);
        assert_eq!(
            path_of(&docs),
            Some("a".into()),
            "a cache hit shows at once"
        );
        assert_eq!(
            docs.due(t1 + Duration::from_secs(1)),
            None,
            "and isn't read"
        );
    }

    #[test]
    fn scroll_resets_for_another_file_but_not_when_the_same_file_changes() {
        let mut docs = Documents::default();
        let t0 = Instant::now();
        docs.settle(Some(&Hover::Diff(key("a", 1))), t0);
        docs.scroll_by(7);
        docs.settle(Some(&Hover::Diff(key("a", 5))), t0);
        assert_eq!(docs.scroll, 7, "same file, new numstat line");
        docs.settle(Some(&Hover::Diff(key("b", 1))), t0);
        assert_eq!(docs.scroll, 0);
        docs.scroll_by(-3);
        assert_eq!(docs.scroll, 0);
    }

    #[test]
    fn the_cache_keeps_the_last_few_and_an_answer_nobody_asked_for_is_dropped() {
        let mut docs = Documents::default();
        let t0 = Instant::now();
        docs.loaded(&Key::Diff(key("x", 1)), Ok(diff("x")), t0);
        docs.settle(Some(&Hover::Diff(key("x", 1))), t0);
        assert!(docs.shown.is_none(), "never requested");
        for i in 0..CACHE + 5 {
            let k = key(&format!("f{i}"), i);
            docs.settle(Some(&Hover::Diff(k.clone())), t0);
            let due = docs.due(t0 + REST).expect("due");
            docs.loaded(&due, Ok(diff("d")), t0);
        }
        assert_eq!(docs.cache.len(), CACHE);
        assert!(docs.cache.iter().all(|e| {
            !matches!(&e.key, Key::Diff(d) if d.change.path.as_path() == std::path::Path::new("f0"))
        }));
    }

    #[test]
    fn another_files_text_never_stands_in_and_the_same_files_older_read_does() {
        let mut docs = Documents::default();
        let t0 = Instant::now();
        docs.settle(Some(&Hover::Diff(key("a", 1))), t0);
        let a = docs.due(t0 + REST).expect("due");
        docs.loaded(&a, Ok(diff("a")), t0);
        docs.settle(Some(&Hover::Diff(key("a", 1))), t0 + REST);
        assert!(matches!(docs.resolve(), Resolved::Current(..)));

        docs.settle(Some(&Hover::Diff(key("a", 2))), t0 + REST * 2);
        assert!(
            matches!(docs.resolve(), Resolved::Stale(..)),
            "the same file read again keeps its text meanwhile"
        );
        docs.settle(Some(&Hover::Diff(key("b", 1))), t0 + REST * 3);
        assert!(
            matches!(docs.resolve(), Resolved::Missing),
            "b never shows a's hunks, however slow its read is"
        );
        docs.settle(
            Some(&Hover::Branch(BranchKey {
                name: "fix".parse().expect("parses"),
                ahead: 1,
                behind: 0,
                dirty: 0,
                compared: Compared::NoBase {
                    checkout: Checkout::Detached("abc1234".into()),
                },
                epoch: FactsEpoch::ORIGIN,
            })),
            t0 + REST * 3,
        );
        assert!(matches!(docs.resolve(), Resolved::Missing));
    }

    #[test]
    fn a_request_replaced_before_it_started_is_asked_again_and_errors_are_asked_again_later() {
        let mut docs = Documents::default();
        let t0 = Instant::now();
        docs.settle(Some(&Hover::Diff(key("a", 1))), t0);
        let first = docs.due(t0 + REST).expect("due");
        docs.settle(Some(&Hover::Diff(key("a", 2))), t0 + REST);
        let second = docs
            .due(t0 + REST * 2)
            .expect("the newer one replaces the older in the queue");
        assert_ne!(first, second);
        docs.loaded(&second, Ok(diff("two")), t0);
        assert!(
            docs.requested.is_empty(),
            "the replaced request left nothing behind"
        );
        docs.settle(Some(&Hover::Diff(key("a", 1))), t0 + REST * 3);
        assert!(
            docs.due(t0 + REST * 5).is_some(),
            "going back to the replaced one asks for it again"
        );

        docs.settle(Some(&Hover::Diff(key("c", 1))), t0);
        let c = docs.due(t0 + REST).expect("due");
        docs.loaded(&c, Err(Cause::message("git failed".into())), t0);
        docs.settle(Some(&Hover::Diff(key("c", 1))), t0 + REST);
        assert!(
            matches!(docs.resolve(), Resolved::Current(..)),
            "the error shows"
        );
        assert_eq!(docs.due(t0 + REST * 2), None);
        docs.settle(Some(&Hover::Diff(key("c", 1))), t0 + ERROR_TTL + REST);
        assert!(
            docs.due(t0 + ERROR_TTL + REST * 2).is_some(),
            "and is asked again"
        );
    }

    #[test]
    fn the_cache_has_a_byte_budget() {
        let mut docs = Documents::default();
        let t0 = Instant::now();
        let big = |n: usize| {
            Doc::Diff(FileDiff::Text {
                lines: vec!["x".repeat(BUDGET / 3)],
                more: n,
            })
        };
        for i in 0..5 {
            docs.settle(Some(&Hover::Diff(key(&format!("f{i}"), i))), t0);
            let due = docs.due(t0 + REST).expect("due");
            docs.loaded(&due, Ok(big(i)), t0);
        }
        assert!(docs.cache.len() <= 3, "{}", docs.cache.len());
    }

    fn log() -> Hover {
        Hover::Subagent("fix".parse().expect("parses"), AgentId::new("s1"))
    }

    #[test]
    fn a_paused_log_stays_paused_through_a_draw_that_is_not_a_log() {
        let mut docs = Documents::default();
        let t0 = Instant::now();
        docs.settle(Some(&log()), t0);
        docs.place(40, 10, true);
        docs.scroll_by(-5);
        assert_eq!(docs.place(40, 10, true), 25);
        assert!(docs.paused());

        docs.place(40, 10, false);
        assert!(!docs.paused() && !docs.following(), "not a log meanwhile");
        assert_eq!(docs.place(44, 10, true), 25, "back where it was");
        assert!(docs.paused());

        docs.settle(Some(&Hover::Activity("fix".parse().expect("parses"))), t0);
        docs.place(44, 10, false);
        docs.settle(Some(&log()), t0);
        assert_eq!(
            docs.place(44, 10, true),
            34,
            "another item starts at the end"
        );
    }

    #[test]
    fn a_log_follows_its_end_pauses_when_scrolled_up_and_resumes_at_the_end() {
        let mut docs = Documents::default();
        let t0 = Instant::now();
        docs.settle(Some(&log()), t0);
        assert_eq!(docs.place(30, 10, true), 20, "opens at the tail");
        assert!(docs.following());
        assert_eq!(docs.place(35, 10, true), 25, "and follows as rows arrive");

        docs.scroll_by(-3);
        assert_eq!(docs.place(35, 10, true), 22);
        assert!(docs.paused());
        assert_eq!(
            docs.place(40, 10, true),
            22,
            "rows arriving don't move a paused log"
        );

        docs.scroll_by(2);
        assert_eq!(docs.place(40, 10, true), 24);
        assert!(docs.paused());
        docs.scroll_by(99);
        assert_eq!(docs.place(40, 10, true), 30);
        assert!(docs.following(), "scrolling back to the end resumes");

        docs.scroll_by(-1);
        docs.scroll_to_end();
        assert_eq!(docs.place(44, 10, true), 34, "G resumes at once");
        docs.scroll_to_start();
        assert_eq!(docs.place(44, 10, true), 0);
        assert!(docs.paused());

        docs.settle(Some(&Hover::Activity("fix".parse().expect("parses"))), t0);
        assert_eq!(docs.place(44, 10, false), 0, "a document opens at the top");
        assert!(
            !docs.following() && !docs.paused(),
            "and has nothing to follow"
        );
        docs.settle(Some(&log()), t0);
        assert_eq!(
            docs.place(44, 10, true),
            34,
            "returning to a log starts at its tail"
        );
    }

    fn change(path: &str) -> Change {
        Change::tracked(
            path,
            Lines::Counted {
                added: 1,
                removed: 0,
            },
            TrackedState::Committed,
        )
    }

    fn text(n: usize) -> FileDiff {
        FileDiff::Text {
            lines: vec!["+x".into(); n],
            more: 0,
        }
    }

    #[test]
    fn a_folder_reads_at_most_twenty_files_and_reuses_what_is_already_read() {
        let files: Vec<Change> = (0..25).map(|i| change(&format!("d/f{i:02}"))).collect();
        let mut reads = Vec::new();
        let docs = assemble(&files, vec![("d/f01".into(), text(2))], |c| {
            reads.push(c.path.clone());
            Ok(text(1))
        });
        assert_eq!(docs.files.len(), FOLDER_FILES);
        assert_eq!(docs.more_files, 5);
        assert!(
            !reads.contains(&PathBuf::from("d/f01")),
            "the cached one is reused"
        );
        assert_eq!(reads.len(), FOLDER_FILES - 1);
        assert_eq!(docs.files[1].diff, Ok(text(2)));
    }

    #[test]
    fn a_folder_stops_at_the_line_budget_and_counts_the_files_left_out() {
        let files: Vec<Change> = (0..4).map(|i| change(&format!("d/f{i}"))).collect();
        let docs = assemble(&files, Vec::new(), |_| Ok(text(2000)));
        assert_eq!(docs.files.len(), 3);
        assert_eq!(docs.more_files, 1);
        let last = &docs.files[2].diff;
        assert!(
            matches!(last, Ok(FileDiff::Text { lines, more }) if lines.len() == 1000 && *more == 1000),
            "the file that crosses the budget is cut and says how much"
        );
        let failing = assemble(&files[..1], Vec::new(), |_| {
            Err(Cause::message("boom".into()))
        });
        assert_eq!(failing.files[0].diff, Err(Cause::message("boom".into())));
    }

    #[test]
    fn cached_file_diffs_are_offered_only_for_what_the_folder_is_of_and_the_same_counts() {
        let mut docs = Documents::default();
        let t0 = Instant::now();
        let edited = key("d/a", 1);
        let repo = RepoRoot::new("/r".into()).expect("absolute");
        let of_commit = |sha| ReadRange::found(DiffRange::Commit(agent_core::testing::sha(sha)));
        let committed = RangeDiffKey {
            agent: edited.name.clone(),
            repo: repo.clone(),
            read: of_commit("a1"),
            tips: Tips::default(),
            change: change("d/a"),
        };
        for (hover, says) in [
            (Hover::Diff(edited.clone()), "edited"),
            (Hover::RangeDiff(committed), "committed"),
        ] {
            docs.settle(Some(&hover), t0);
            let due = docs.due(t0 + REST).expect("due");
            docs.loaded(&due, Ok(diff(says)), t0);
        }
        let checkout = |base, epoch| FolderOf::Checkout { base, epoch };
        let range = |sha| FolderOf::Range {
            repo: repo.clone(),
            read: of_commit(sha),
            tips: Tips::default(),
        };
        let now = FactsEpoch::ORIGIN;
        for (of, added, says) in [
            (checkout(fork(), now), 1, Some("edited")),
            (checkout(DiffBase::Head, now), 1, None),
            (checkout(fork(), now.next()), 1, None),
            (checkout(fork(), now), 2, None),
            (range("a1"), 1, Some("committed")),
            (range("b2"), 1, None),
        ] {
            let folder = FolderKey {
                name: edited.name.clone(),
                path: "d".into(),
                files: vec![key("d/a", added).change],
                of,
            };
            let found = docs
                .cached_diffs(&folder)
                .into_iter()
                .map(|(_, d)| Doc::Diff(d));
            assert_eq!(
                found.collect::<Vec<_>>(),
                says.map(diff).into_iter().collect::<Vec<_>>()
            );
        }
    }
}
