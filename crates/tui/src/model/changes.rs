use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use agent_core::branches::Checkout as CheckedOut;
use agent_core::changes::{Change, DiffBase, FileState, Uncommitted, WorktreeFacts};
use agent_core::model::{Entry, EntryKind};
use agent_core::names::SessionName;
use agent_core::paths::RepoRoot;
use agent_core::revision::{BranchRange, Commit, CommitSha, DiffRange};

use super::{ActivitySpot, BranchView, Direction, Focus, Listed, Missing, Model, Origin, Panel};
use crate::cause::Cause;
use crate::document::{BranchKey, CommitKey, DiffKey, DiffOf, FolderKey, Hover, Key};
use crate::track::{CachedTree, CommitsRead, Facts, FactsRead, Inspected, RangeRead, TreeSource};
use crate::tree::{self, Node, TreeRow};

/// The three tabs of `[3] Files · Branches · Commits`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ChangesTab {
    #[default]
    Files,
    Branches,
    Commits,
}

impl ChangesTab {
    pub fn cycle(self, direction: Direction) -> Self {
        match (self, direction) {
            (Self::Files, Direction::Forward) | (Self::Commits, Direction::Back) => Self::Branches,
            (Self::Branches, Direction::Forward) | (Self::Files, Direction::Back) => Self::Commits,
            (Self::Commits, Direction::Forward) | (Self::Branches, Direction::Back) => Self::Files,
        }
    }

    pub fn next(self) -> Self {
        self.cycle(Direction::Forward)
    }
}

/// What the range `[3]` has drilled into is of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeOf {
    Branch,
    WholeStack,
}

/// When `[3]` has drilled into a branch, stack, or commit's changed file tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangesDrill {
    /// What is checked out, uncommitted files included.
    Head { agent: SessionName },
    /// A branch that isn't, or a whole stack.
    Range {
        agent: SessionName,
        repo: RepoRoot,
        range: BranchRange,
        of: RangeOf,
    },
    Commit {
        agent: SessionName,
        repo: RepoRoot,
        commit: Commit,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangesAt {
    Tab(ChangesTab),
    Drilled(ChangesDrill),
}

impl Default for ChangesAt {
    fn default() -> Self {
        Self::Tab(ChangesTab::default())
    }
}

impl ChangesAt {
    /// The tab it is on, or drilled from.
    pub fn tab(&self) -> ChangesTab {
        match self {
            Self::Tab(tab) => *tab,
            Self::Drilled(ChangesDrill::Head { .. } | ChangesDrill::Range { .. }) => {
                ChangesTab::Branches
            }
            Self::Drilled(ChangesDrill::Commit { .. }) => ChangesTab::Commits,
        }
    }

    pub fn drill(&self) -> Option<&ChangesDrill> {
        match self {
            Self::Tab(_) => None,
            Self::Drilled(drill) => Some(drill),
        }
    }

    /// Whether it lists what `tab` does, not drilled into any of it.
    pub fn is(&self, tab: ChangesTab) -> bool {
        *self == Self::Tab(tab)
    }

    pub fn lists_files(&self) -> bool {
        match self {
            Self::Tab(ChangesTab::Files) | Self::Drilled(_) => true,
            Self::Tab(ChangesTab::Branches | ChangesTab::Commits) => false,
        }
    }
}

impl ChangesDrill {
    pub fn agent(&self) -> &SessionName {
        match self {
            Self::Head { agent, .. } | Self::Range { agent, .. } | Self::Commit { agent, .. } => {
                agent
            }
        }
    }

    /// The range its files are read from, and the repo to read it in. The
    /// checkout's own files come with its facts.
    pub fn diff_range(&self) -> Option<(&RepoRoot, DiffRange)> {
        match self {
            Self::Head { .. } => None,
            Self::Range { repo, range, .. } => Some((repo, DiffRange::Branch(range.clone()))),
            Self::Commit { repo, commit, .. } => {
                Some((repo, DiffRange::Commit(commit.sha.clone())))
            }
        }
    }
}

/// [3]'s cursor among files and commits. Its row is `Model::changes_row`.
#[derive(Debug, Default)]
pub(super) struct ChangesCursor {
    /// None until something was listed. It stays while nothing is.
    on: Option<RowId>,
    /// Where it was, for when what it was on is gone.
    at: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangesList {
    Files,
    Nothing,
}

/// What [3]'s cursor is on, by identity so a refresh can't move it to
/// another row.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RowId {
    Path(PathBuf),
    Commit(CommitSha),
}

/// What [0] opened from the branch view: a commit's diff, or the diff of an
/// uncommitted file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Opened {
    Commit(Commit),
    File { path: PathBuf, state: FileState },
}

impl Model {
    /// Builds the selected agent's tree if its facts, the view, the source
    /// or its folds changed since it was.
    pub(crate) fn refresh_tree(&mut self) {
        let Some(name) = self.selected_entry().map(|e| e.name().clone()) else {
            return;
        };
        if !self.place.lists_files() || self.tree_fresh(&name) {
            return;
        }
        let Some(tracked) = self.agents.get(&name) else {
            return;
        };
        let source = self.tree_source();
        let cached = CachedTree {
            epoch: self.last_facts(&name).map(|f| f.epoch),
            view: self.changes_view,
            collapsed: tracked.collapsed(&source).clone(),
            rows: Arc::new(tree::build(
                self.changes(),
                self.changes_view,
                tracked.collapsed(&source),
            )),
            source,
        };
        if let Some(tracked) = self.agents.get_mut(&name) {
            tracked.tree = Some(cached);
        }
    }

    fn tree_fresh(&self, name: &SessionName) -> bool {
        let source = self.tree_source();
        self.agents
            .get(name)
            .and_then(|t| Some((t, t.tree.as_ref()?)))
            .is_some_and(|(t, c)| {
                c.epoch == self.last_facts(name).map(|f| f.epoch)
                    && c.view == self.changes_view
                    && c.source == source
                    && c.collapsed == *t.collapsed(&source)
            })
    }

    pub fn place(&self) -> &ChangesAt {
        &self.place
    }

    pub fn drill_label(&self, drill: &ChangesDrill) -> String {
        match drill {
            ChangesDrill::Head { .. } => {
                let checked_out = self.selected_entry().and_then(|e| self.checked_out(e));
                checked_out.map_or_else(|| "HEAD".to_string(), |c| c.head().to_string())
            }
            ChangesDrill::Range { range, of, .. } => match of {
                RangeOf::Branch => range.head.to_string(),
                RangeOf::WholeStack => "whole stack".to_string(),
            },
            ChangesDrill::Commit { commit, .. } => commit.sha.short().to_string(),
        }
    }

    /// True when `[3]`'s file list is on the checked-out HEAD (uncommitted
    /// files, opened uncommitted file from `[0]`, or drilled into the HEAD branch).
    pub fn changes_on_head(&self) -> bool {
        if matches!(self.opened, Some(Opened::File { .. })) {
            return true;
        }
        match &self.place {
            ChangesAt::Tab(tab) => *tab == ChangesTab::Files,
            ChangesAt::Drilled(ChangesDrill::Head { .. }) => true,
            ChangesAt::Drilled(ChangesDrill::Range { .. } | ChangesDrill::Commit { .. }) => false,
        }
    }

    fn tree_source(&self) -> TreeSource {
        match &self.place {
            ChangesAt::Tab(_) => TreeSource::Uncommitted,
            ChangesAt::Drilled(drill) => drill
                .diff_range()
                .map_or(TreeSource::HeadBranch, |(_, range)| {
                    TreeSource::Range(range)
                }),
        }
    }

    /// The selected agent's files in the scope [3] shows, as last read.
    /// The changed files under `folder` in the order [3]'s tree lists them:
    /// folders first, then files by name.
    pub fn folder_files(&self, folder: &Path) -> Vec<Change> {
        let under: Vec<Change> = self
            .changes()
            .iter()
            .filter(|c| c.path.starts_with(folder))
            .cloned()
            .collect();
        crate::tree::build(&under, crate::tree::ChangesView::Tree, &HashSet::new())
            .into_iter()
            .filter_map(|row| match row.node {
                crate::tree::Node::File(i) => under.get(i).cloned(),
                crate::tree::Node::Folder { .. } => None,
            })
            .collect()
    }

    pub fn range_read(&self, agent: &SessionName, range: &DiffRange) -> Option<&RangeRead> {
        self.tracked(agent)?.range_changes.get(range)
    }

    pub fn changes(&self) -> &[Change] {
        let Some(entry) = self.selected_entry() else {
            return &[];
        };
        let facts = || self.facts(entry.name());
        match &self.place {
            ChangesAt::Tab(ChangesTab::Files) => facts().map_or(&[], |facts| &facts.pending),
            ChangesAt::Tab(ChangesTab::Branches | ChangesTab::Commits) => &[],
            ChangesAt::Drilled(ChangesDrill::Head { .. }) => {
                facts().map_or(&[], |facts| &facts.changed)
            }
            ChangesAt::Drilled(drill) => drill
                .diff_range()
                .and_then(|(_, range)| self.range_read(entry.name(), &range)?.read())
                .map_or(&[], |read| &read.files),
        }
    }

    pub fn cycle_changes_tab(&mut self, direction: Direction) {
        if let ChangesAt::Tab(tab) = self.place
            && self.changes_list() == ChangesList::Files
        {
            self.show_tab(tab.cycle(direction));
        }
    }

    pub fn show_tab(&mut self, tab: ChangesTab) {
        self.list_changes(ChangesAt::Tab(tab));
    }

    pub(super) fn list_changes(&mut self, at: ChangesAt) {
        self.place = at;
        self.changes_cursor = ChangesCursor::default();
        self.opened = None;
    }

    /// Puts the keys in [3], on its first row or the branch it was on.
    pub fn enter_changes(&mut self) {
        self.panel = Panel::Changes;
        self.changes_cursor = ChangesCursor::default();
    }

    #[cfg(test)]
    pub fn enter_changes_at(&mut self, row: usize) {
        self.enter_changes();
        self.changes_cursor.at = row;
        self.hold_changes_row();
    }

    /// Drills from `[3] Branches` or `[3] Commits` into that target's changed
    /// file tree. Returns `Some((repo, range))` when the file list needs to be
    /// fetched off the UI thread.
    pub fn drill_into_selected(&mut self) -> Option<(RepoRoot, DiffRange)> {
        let entry = self.selected_entry()?.clone();
        let root = self.repo_root(&entry)?;
        let drill = match &self.place {
            ChangesAt::Tab(ChangesTab::Files) | ChangesAt::Drilled(_) => return None,
            ChangesAt::Tab(ChangesTab::Branches) => self.build_branch_drill(&entry)?,
            ChangesAt::Tab(ChangesTab::Commits) => {
                let commits = self.branch_commits(&entry)?;
                ChangesDrill::Commit {
                    agent: entry.name().clone(),
                    repo: root.clone(),
                    commit: commits.get(self.changes_row()?)?.clone(),
                }
            }
        };
        let fetch = drill
            .diff_range()
            .map(|(root, range)| (root.clone(), range));
        self.list_changes(ChangesAt::Drilled(drill));
        self.panel = Panel::Changes;
        self.refresh_tree();
        fetch
    }

    /// `None` for a branch with nothing to compare it with.
    fn build_branch_drill(&self, entry: &Entry) -> Option<ChangesDrill> {
        self.selected_branch_row()?;
        if let Some(key) = self.shown_stack(entry) {
            return Some(ChangesDrill::Range {
                agent: key.agent,
                repo: key.repo,
                range: key.stack.range,
                of: RangeOf::WholeStack,
            });
        }
        match self.branch_view(entry) {
            BranchView::Head(_) => Some(ChangesDrill::Head {
                agent: entry.name().clone(),
            }),
            BranchView::Range(key) => Some(ChangesDrill::Range {
                agent: key.agent,
                repo: key.repo,
                range: key.range,
                of: RangeOf::Branch,
            }),
            BranchView::Unbased(..) | BranchView::Missing(_) | BranchView::Finished => None,
        }
    }

    /// Pops `[3]`'s drill-down back to `Branches` or `Commits`, with the cursor
    /// on what was drilled into.
    pub fn pop_drill(&mut self) -> bool {
        let Some(drill) = self.place.drill() else {
            return false;
        };
        let from = match drill {
            ChangesDrill::Head { .. } | ChangesDrill::Range { .. } => None,
            ChangesDrill::Commit { commit, .. } => Some(RowId::Commit(commit.sha.clone())),
        };
        self.show_tab(self.place.tab());
        self.changes_cursor.on = from;
        true
    }

    /// Puts [3]'s cursor on `row`, or the last one it has.
    pub fn set_changes_row(&mut self, row: usize) {
        let Some(last) = self.change_rows().checked_sub(1) else {
            return;
        };
        let at = row.min(last);
        if self.place.is(ChangesTab::Branches) {
            if let Some(entry) = self.selected_entry()
                && let Some(row) = self.branch_list(entry).rows.get(at)
            {
                let name = entry.name().clone();
                self.track(&name).branch_spot = Some(row.spot());
            }
            return;
        }
        self.changes_cursor = ChangesCursor {
            on: self.row_id(at),
            at,
        };
    }

    /// Keeps what [3]'s cursor is on, so it stays on that when its list
    /// changes.
    pub(super) fn hold_changes_row(&mut self) {
        let Some(at) = self.changes_row() else {
            return;
        };
        let spot = self
            .selected_entry()
            .and_then(|e| self.tracked(e.name())?.branch_spot.as_ref());
        if !self.place.is(ChangesTab::Branches) || spot.is_none() {
            self.set_changes_row(at);
        }
    }

    /// None while git says something else is checked out than the tree does.
    pub fn branch_log_key(&self, entry: &Entry) -> Option<(Key, agent_core::model::Checkout)> {
        let checkout = entry.checkout()?;
        let key = match self.branch_view(entry) {
            BranchView::Range(key) => Key::RangeBranch(key),
            BranchView::Unbased(..) | BranchView::Missing(_) => return None,
            BranchView::Head(_) | BranchView::Finished => Key::Branch(self.head_key(entry)?),
        };
        (key.commits_of() == self.commits_of(entry)).then_some((key, checkout))
    }

    fn head_key(&self, entry: &Entry) -> Option<BranchKey> {
        let Facts { epoch, inspected } = self.last_facts(entry.name())?;
        let facts = &inspected.facts;
        Some(BranchKey {
            name: entry.name().clone(),
            ahead: facts.ahead,
            behind: facts.behind,
            dirty: facts.dirty(),
            compared: facts.compared.clone(),
            epoch: *epoch,
        })
    }

    pub fn commits_of(&self, entry: &Entry) -> Option<CheckedOut> {
        match self.branch_view(entry) {
            BranchView::Range(key) => Some(CheckedOut::Branch(key.range.head)),
            BranchView::Unbased(branch, _) | BranchView::Head(Some(branch)) => {
                Some(CheckedOut::Branch(branch))
            }
            BranchView::Missing(missing) => Some(CheckedOut::Branch(missing.name)),
            BranchView::Head(None) | BranchView::Finished => self.checked_out(entry),
        }
    }

    fn commits_read(&self, entry: &Entry) -> Option<&CommitsRead> {
        match self.branch_view(entry) {
            BranchView::Unbased(..) | BranchView::Missing(_) => None,
            BranchView::Head(_) | BranchView::Finished | BranchView::Range(_) => self
                .tracked(entry.name())?
                .commits
                .get(&self.commits_of(entry)?),
        }
    }

    /// As they were last read.
    pub fn branch_commits(&self, entry: &Entry) -> Option<&[Commit]> {
        self.commits_read(entry)?.read().map(Vec::as_slice)
    }

    /// Why the commits couldn't be read again, or the facts they are asked for
    /// with.
    pub fn commits_trouble(&self, entry: &Entry) -> Option<&Cause> {
        let facts = || match self.branch_view(entry) {
            BranchView::Head(_) | BranchView::Finished => self.facts_trouble(entry.name()),
            BranchView::Range(_) | BranchView::Unbased(..) | BranchView::Missing(_) => None,
        };
        let read = self.commits_read(entry).and_then(CommitsRead::why);
        read.or_else(facts)
    }

    /// The rows [3]'s cursor moves over in its current tab or drill-down.
    pub fn change_rows(&self) -> usize {
        match &self.place {
            ChangesAt::Tab(ChangesTab::Files) | ChangesAt::Drilled(_) => self.change_list().len(),
            ChangesAt::Tab(ChangesTab::Branches) => self
                .selected_entry()
                .map_or(0, |e| self.branch_list(e).rows.len()),
            ChangesAt::Tab(ChangesTab::Commits) => self
                .selected_entry()
                .and_then(|e| self.branch_commits(e))
                .map_or(0, <[Commit]>::len),
        }
    }

    /// The folders and files [3] lists under the readiness row: the tree
    /// built when the model last settled, or built now if it hasn't.
    pub fn change_list(&self) -> Arc<Vec<TreeRow>> {
        let Some(name) = self.selected_entry().map(Entry::name) else {
            return Arc::new(Vec::new());
        };
        let Some(tracked) = self.agents.get(name) else {
            return Arc::new(Vec::new());
        };
        match &tracked.tree {
            Some(cached) if self.tree_fresh(name) => cached.rows.clone(),
            _ => Arc::new(tree::build(
                self.changes(),
                self.changes_view,
                tracked.collapsed(&self.tree_source()),
            )),
        }
    }

    /// `name`'s git facts as they could last be read.
    pub fn facts(&self, name: &SessionName) -> Option<&WorktreeFacts> {
        Some(&self.last_facts(name)?.inspected.facts)
    }

    pub fn last_facts(&self, name: &SessionName) -> Option<&Facts> {
        self.tracked(name)?.facts.as_ref()?.last()
    }

    /// Why `name`'s git facts couldn't be read, until they are.
    pub fn facts_trouble(&self, name: &SessionName) -> Option<&Cause> {
        self.tracked(name)?.facts.as_ref()?.why()
    }

    /// Records `name`'s freshly read facts: the epoch moves on, and the
    /// closed folders that no longer exist are forgotten.
    pub fn set_facts(&mut self, name: &SessionName, read: Result<Inspected, Cause>) {
        self.facts_reads = self.facts_reads.next();
        let epoch = self.facts_reads;
        let tracked = self.track(name);
        tracked.facts = Some(match read {
            Ok(inspected) => {
                let facts = &inspected.facts;
                let mut existing = tree::folders(&facts.changed);
                existing.extend(tree::folders(&facts.pending));
                for (of, collapsed) in &mut tracked.collapsed {
                    match of {
                        TreeSource::Uncommitted | TreeSource::HeadBranch => {
                            collapsed.retain(|p| existing.contains(p));
                        }
                        TreeSource::Range(_) => {}
                    }
                }
                let now = facts.compared.checkout();
                tracked.commits.retain(|of, _| match of {
                    CheckedOut::Branch(_) => true,
                    CheckedOut::Detached(_) => *of == now,
                });
                tracked.baseline.follow(facts);
                FactsRead::Read(Facts { epoch, inspected })
            }
            Err(why) => FactsRead::Failed {
                last: tracked.facts.take().and_then(FactsRead::into_last),
                why,
            },
        });
    }

    /// Facts as if they had been read, for tests that don't care how.
    #[cfg(test)]
    pub fn set_test_facts(&mut self, name: &SessionName, facts: Result<WorktreeFacts, Cause>) {
        self.set_facts(name, facts.map(Inspected::of));
    }

    /// What [3]'s row `row` is, none when [3] isn't listing files.
    pub fn change_row(&self, row: usize) -> Option<TreeRow> {
        if !self.place.lists_files() {
            return None;
        }
        self.change_list().get(row).cloned()
    }

    /// The file on [3]'s row `row`, none for folders or non-file tabs.
    pub fn change_at(&self, row: usize) -> Option<&Change> {
        match self.change_row(row)?.node {
            Node::File(i) => self.changes().get(i),
            Node::Folder { .. } => None,
        }
    }

    /// The folder under [3]'s cursor.
    pub fn folder_under_cursor(&self) -> Option<TreeRow> {
        self.change_row(self.changes_row()?)
            .filter(|r| matches!(r.node, Node::Folder { .. }))
    }

    /// Moves [3]'s cursor to the next or previous file row, over folders and
    /// the branch row, while [0] keeps the keys. `false` when there is none.
    pub fn step_file(&mut self, direction: Direction) -> bool {
        let Some(mut at) = self.changes_row() else {
            return false;
        };
        let rows = self.change_rows();
        loop {
            at = match direction {
                Direction::Forward => at + 1,
                Direction::Back => match at.checked_sub(1) {
                    Some(at) => at,
                    None => return false,
                },
            };
            if at >= rows {
                return false;
            }
            if self.change_at(at).is_some() {
                self.set_changes_row(at);
                return true;
            }
        }
    }

    /// The row [3]'s cursor is on, while the keys are in [3] or its document
    /// and it lists anything.
    pub fn changes_row(&self) -> Option<usize> {
        let Listed::Changes = self.panel.list() else {
            return None;
        };
        let last = self.change_rows().checked_sub(1)?;
        if self.place.is(ChangesTab::Branches) {
            return Some(self.branch_list(self.selected_entry()?).at);
        }
        let ChangesCursor { on, at } = &self.changes_cursor;
        let found = on.as_ref().and_then(|on| self.row_of(on));
        Some(found.unwrap_or(*at).min(last))
    }

    /// The row of [3] that stands for `path`: its own, the first under it, or
    /// the closed folder that hides it.
    fn changes_row_of(&self, path: &Path) -> Option<usize> {
        let list = self.change_list();
        list.iter()
            .position(|r| r.path == path)
            .or_else(|| list.iter().position(|r| r.path.starts_with(path)))
            .or_else(|| {
                list.iter().position(|r| {
                    path.starts_with(&r.path) && matches!(r.node, Node::Folder { open: false })
                })
            })
    }

    fn row_of(&self, row: &RowId) -> Option<usize> {
        match row {
            RowId::Path(path) => self.changes_row_of(path),
            RowId::Commit(sha) => {
                let mut commits = self.branch_commits(self.selected_entry()?)?.iter();
                commits.position(|c| c.sha == *sha)
            }
        }
    }

    /// None in Branches, whose rows are told apart by their [`BranchSpot`](crate::branches::BranchSpot).
    fn row_id(&self, row: usize) -> Option<RowId> {
        match &self.place {
            ChangesAt::Tab(ChangesTab::Branches) => None,
            ChangesAt::Tab(ChangesTab::Commits) => {
                let commits = self.branch_commits(self.selected_entry()?)?;
                Some(RowId::Commit(commits.get(row)?.sha.clone()))
            }
            ChangesAt::Tab(ChangesTab::Files) | ChangesAt::Drilled(_) => {
                Some(RowId::Path(self.change_row(row)?.path))
            }
        }
    }

    /// Moves the keys from the activity at `spot` to [3] on `file`, so [0] shows
    /// its diff. Uncommitted files open in `[3] Files`; committed branch files
    /// drill into the HEAD branch. `Esc` comes back to the activity.
    pub fn open_diff(&mut self, spot: ActivitySpot, file: &Path) -> Result<(), Missing> {
        self.require_room()?;
        let name = spot.agent.clone();
        let Some(facts) = self.facts(&name) else {
            return Err(Missing::File(file.to_path_buf()));
        };
        let in_pending = facts.pending.iter().any(|c| c.path == file);
        let in_branch = facts.changed.iter().any(|c| c.path == file);
        if in_pending {
            self.show_tab(ChangesTab::Files);
        } else if in_branch {
            self.list_changes(ChangesAt::Drilled(ChangesDrill::Head {
                agent: name.clone(),
            }));
            self.track(&name).branch_spot = None;
        } else {
            return Err(Missing::File(file.to_path_buf()));
        }
        let above: Vec<PathBuf> = file.ancestors().skip(1).map(Path::to_path_buf).collect();
        let source = self.tree_source();
        self.track(&name).open_folders(&source, &above);
        self.refresh_tree();
        let row = self
            .changes_row_of(file)
            .ok_or_else(|| Missing::File(file.to_path_buf()))?;
        self.panel = Panel::Main(Origin::Changes, Some(spot));
        self.set_changes_row(row);
        Ok(())
    }

    /// Switches [3] between the tree and the flat list.
    pub fn toggle_changes_view(&mut self) {
        if self.changes_list() == ChangesList::Nothing {
            return;
        }
        self.changes_view = self.changes_view.toggled();
    }

    /// Whether [3] has anything to list, and so tabs, a tree and folds.
    pub fn changes_list(&self) -> ChangesList {
        match self.selected_entry().map(Entry::kind) {
            Some(EntryKind::NoRepo { .. }) => ChangesList::Nothing,
            Some(
                EntryKind::Main { .. }
                | EntryKind::Agent { .. }
                | EntryKind::Adopted { .. }
                | EntryKind::Orphan { .. },
            )
            | None => ChangesList::Files,
        }
    }

    /// Opens or closes the folder under [3]'s cursor. A chain row closes
    /// at its deepest folder and opens every folder it stands for.
    pub fn toggle_folder(&mut self) {
        let Some(folder) = self.folder_under_cursor() else {
            return;
        };
        let Some(name) = self.selected_entry().map(|e| e.name().clone()) else {
            return;
        };
        let source = self.tree_source();
        let tracked = self.track(&name);
        if matches!(folder.node, Node::Folder { open: false }) {
            tracked.open_folders(&source, &folder.chain);
        } else {
            let collapsed = tracked.collapsed.entry(source).or_default();
            collapsed.insert(folder.path);
        }
        self.refresh_tree();
    }

    /// Closes every folder [3] lists, or opens them all.
    pub fn fold_all(&mut self, close: bool) {
        if self.changes_list() == ChangesList::Nothing {
            return;
        }
        let Some(name) = self.selected_entry().map(|e| e.name().clone()) else {
            return;
        };
        let all = if close {
            tree::folders(self.changes())
        } else {
            HashSet::new()
        };
        let source = self.tree_source();
        self.track(&name).collapsed.insert(source, all);
    }

    /// What [3]'s cursor is on and the checkout it's in, unless the keys are
    /// going to the agent.
    pub(super) fn changes_hover(&self) -> Option<(Hover, agent_core::model::Checkout)> {
        if self.panel.list() != Listed::Changes || matches!(self.focus(), Focus::Agent(_)) {
            return None;
        }
        let entry = self.selected_entry()?;
        let checkout = entry.checkout()?;
        let name = entry.name();
        let opened = self.opened.as_ref().filter(|_| self.panel.in_main());
        let hover = match (opened, &self.place) {
            (Some(opened), _) => self.opened_hover(opened, name)?,
            (None, ChangesAt::Drilled(drill)) => {
                self.file_hover(name, self.drill_of(drill, name)?)?
            }
            (None, ChangesAt::Tab(ChangesTab::Files)) => {
                self.file_hover(name, self.in_checkout(name, DiffBase::Head)?)?
            }
            (None, ChangesAt::Tab(ChangesTab::Branches)) => self.branch_hover(entry)?,
            (None, ChangesAt::Tab(ChangesTab::Commits)) => Hover::Commit(CommitKey {
                name: name.clone(),
                commit: self
                    .branch_commits(entry)?
                    .get(self.changes_row()?)?
                    .clone(),
            }),
        };
        Some((hover, checkout))
    }

    fn branch_hover(&self, entry: &Entry) -> Option<Hover> {
        if let Some(key) = self.shown_stack(entry) {
            return Some(Hover::WholeStack(Box::new(key)));
        }
        let name = entry.name().clone();
        Some(match self.branch_view(entry) {
            BranchView::Range(key) => Hover::RangeBranch(key),
            BranchView::Unbased(branch, why) => Hover::Unbased(name, branch, why),
            BranchView::Missing(missing) => Hover::Missing(name, missing),
            BranchView::Finished => Hover::Finished(name),
            BranchView::Head(_) => Hover::Branch(self.head_key(entry)?),
        })
    }

    fn opened_hover(&self, opened: &Opened, name: &SessionName) -> Option<Hover> {
        Some(match opened {
            Opened::Commit(commit) => Hover::Commit(CommitKey {
                name: name.clone(),
                commit: commit.clone(),
            }),
            Opened::File { path, state } => Hover::Diff(DiffKey {
                name: name.clone(),
                change: Change::listed(&Uncommitted {
                    path: path.clone(),
                    state: *state,
                }),
                of: self.in_checkout(name, DiffBase::Head)?,
            }),
        })
    }

    fn in_checkout(&self, name: &SessionName, base: DiffBase) -> Option<DiffOf> {
        let epoch = self.last_facts(name)?.epoch;
        Some(DiffOf::Checkout { base, epoch })
    }

    fn drill_of(&self, drill: &ChangesDrill, name: &SessionName) -> Option<DiffOf> {
        match drill {
            ChangesDrill::Head { .. } => {
                self.in_checkout(name, DiffBase::from(&self.facts(name)?.compared))
            }
            ChangesDrill::Range { .. } | ChangesDrill::Commit { .. } => {
                let (repo, range) = drill.diff_range()?;
                Some(DiffOf::Range {
                    repo: repo.clone(),
                    read: self.range_read(name, &range)?.read()?.read.clone(),
                    tips: self.tips(repo, &range),
                })
            }
        }
    }

    /// The file or folder under [3]'s cursor.
    fn file_hover(&self, name: &SessionName, of: DiffOf) -> Option<Hover> {
        let name = name.clone();
        if let Some(change) = self.change_at(self.changes_row()?).cloned() {
            return Some(Hover::Diff(DiffKey { name, change, of }));
        }
        let path = self.folder_under_cursor()?.path;
        Some(Hover::Folder(FolderKey {
            files: self.folder_files(&path),
            name,
            path,
            of,
        }))
    }

    /// The selected agent's checkout and the file under [3]'s cursor in it.
    pub fn file_under_cursor(&self) -> Option<(PathBuf, PathBuf)> {
        self.change_under_cursor()
            .map(|(root, change)| (root, change.path))
    }

    /// The selected agent's checkout and the [`Change`] under [3]'s cursor.
    pub fn change_under_cursor(&self) -> Option<(PathBuf, Change)> {
        let root = self.selected_entry()?.path()?;
        self.change_at(self.changes_row()?)
            .cloned()
            .map(|c| (root.to_path_buf(), c))
    }
}
