use std::sync::Arc;

use agent_core::branches::{Branches, Checkout as CheckedOut, LocalBranch, RepoRefs, Trunk};
use agent_core::model::{Entry, Repo};
use agent_core::names::{BranchName, WebLink};
use agent_core::paths::RepoRoot;
use agent_core::revision::{BaseRef, BranchRange, CommitSha, DiffRange};

use super::{Fold, Model, ReplyTo, Stacking};
use crate::branches::{
    BranchList, BranchRow, BranchSpot, BranchTree, Foldable, MissingBranch, NoStack, Room, Rung,
    Shows, Unbased,
};
use crate::cause::Cause;
use crate::document::{Hover, RangeBranchKey, StackKey};
use crate::track::{BranchesFrom, CachedBranches, Compose, Content};

/// Where a range's head and base and the trunk were, which is all that
/// decides what reading it gives. None for a commit's.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tips([Option<CommitSha>; 3]);

impl Tips {
    fn of(refs: &RepoRefs, range: &BranchRange) -> Self {
        let local = |name: &BranchName| {
            let found = refs.branches().local.iter().find(|b| b.name() == name);
            found.map(|b| b.tip().clone())
        };
        let on_origin = |name: &BranchName| {
            let found = refs.branches().on_origin.iter().find(|b| b.name() == name);
            found.map(|b| b.tip().clone())
        };
        let base = match range.base.at() {
            BaseRef::Local(name) => local(name),
            BaseRef::OnOrigin(name) => on_origin(name),
        };
        let trunk = match refs.trunk() {
            Trunk::OnOrigin(default) => Some(default.tip().clone()),
            Trunk::Assumed => None,
        };
        Self([local(&range.head), base, trunk])
    }
}

/// A repo's refs, from when they are first asked for. What was read stays
/// while they are asked for again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefsLoad {
    /// How many snapshots had loaded when they were last asked for.
    asked_at: u64,
    read: RefsRead,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RefsRead {
    Never(RefsAsk),
    Read {
        refs: Arc<RepoRefs>,
        again: Option<RefsAsk>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RefsAsk {
    /// `after` is why the ask before this one failed, if it did.
    Asking {
        after: Option<Cause>,
    },
    Failed(Cause),
}

/// What an answer about a repo's refs says that wasn't known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefsNews {
    Changed,
    Failed(Cause),
}

impl RefsLoad {
    pub fn asked(snapshots: u64) -> Self {
        Self {
            asked_at: snapshots,
            read: RefsRead::Never(RefsAsk::Asking { after: None }),
        }
    }

    /// Whether to ask again now that `snapshots` have loaded: once for each
    /// newer one, and not while an ask is unanswered.
    #[must_use]
    pub fn ask_again(&mut self, snapshots: u64) -> bool {
        let asking = matches!(self.ask(), Some(RefsAsk::Asking { .. }));
        if asking || snapshots <= self.asked_at {
            return false;
        }
        let after = self.trouble().cloned();
        self.asked_at = snapshots;
        self.set_ask(RefsAsk::Asking { after });
        true
    }

    pub fn answered(&mut self, result: Result<RepoRefs, Cause>) -> Option<RefsNews> {
        match result {
            Ok(refs) => {
                let known = self.refs().filter(|known| ***known == refs).cloned();
                let news = known.is_none().then_some(RefsNews::Changed);
                let refs = known.unwrap_or_else(|| Arc::new(refs));
                self.read = RefsRead::Read { refs, again: None };
                news
            }
            Err(why) => {
                let known = self.trouble() == Some(&why);
                self.set_ask(RefsAsk::Failed(why.clone()));
                (!known).then_some(RefsNews::Failed(why))
            }
        }
    }

    pub fn refs(&self) -> Option<&Arc<RepoRefs>> {
        match &self.read {
            RefsRead::Never(_) => None,
            RefsRead::Read { refs, .. } => Some(refs),
        }
    }

    /// Why they couldn't be read, until they are.
    pub fn trouble(&self) -> Option<&Cause> {
        match self.ask()? {
            RefsAsk::Asking { after } => after.as_ref(),
            RefsAsk::Failed(why) => Some(why),
        }
    }

    fn ask(&self) -> Option<&RefsAsk> {
        match &self.read {
            RefsRead::Never(ask) => Some(ask),
            RefsRead::Read { again, .. } => again.as_ref(),
        }
    }

    fn set_ask(&mut self, ask: RefsAsk) {
        match &mut self.read {
            RefsRead::Never(last) => *last = ask,
            RefsRead::Read { again, .. } => *again = Some(ask),
        }
    }
}

/// What the selected row of `[3] Branches` shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchView {
    /// What is checked out, by the name the tree has for it if it has one.
    Head(Option<BranchName>),
    /// Another branch.
    Range(RangeBranchKey),
    /// Another branch, with nothing to compare it with.
    Unbased(BranchName, Unbased),
    /// One that a branch of the agent's is on and that isn't its own.
    Missing(MissingBranch),
    /// The row the finished branches are folded into.
    Finished,
}

impl Model {
    pub fn repo_refs(&self, root: &RepoRoot) -> Option<&RepoRefs> {
        self.repo_refs.get(root)?.refs().map(Arc::as_ref)
    }

    pub fn tips(&self, root: &RepoRoot, range: &DiffRange) -> Tips {
        match range {
            DiffRange::Branch(range) => self
                .repo_refs(root)
                .map_or_default(|refs| Tips::of(refs, range)),
            DiffRange::Commit(_) => Tips::default(),
        }
    }

    /// The rows of [3] Branches as they were last drawn.
    pub fn branch_list(&self, entry: &Entry) -> BranchList {
        let room = match self.areas.changes_panel.height {
            0 => Room::Any,
            height => Room::Rows(usize::from(height).saturating_sub(2)),
        };
        self.branch_list_in(entry, room)
    }

    pub fn branch_list_in(&self, entry: &Entry, room: Room) -> BranchList {
        self.tracked(entry.name())
            .and_then(|t| Some((t, &t.branches.as_ref()?.tree)))
            .map_or_else(BranchList::default, |(t, tree)| {
                tree.list(&t.branch_folds, t.branch_spot.as_ref(), room)
            })
    }

    /// As it was when the model last settled. None until the repo's refs
    /// are read.
    pub fn branch_tree(&self, entry: &Entry) -> Option<&BranchTree> {
        Some(&self.tracked(entry.name())?.branches.as_ref()?.tree)
    }

    pub fn stacking(&self, entry: &Entry) -> Stacking {
        let known = self.tracked(entry.name()).and_then(|t| t.branches.as_ref());
        Stacking {
            head: entry.head().and_then(|head| head.branch()).cloned(),
            bases: known.map_or_default(|known| {
                let default = match known.from.refs.trunk() {
                    Trunk::OnOrigin(default) => Some(default.into()),
                    Trunk::Assumed => None,
                };
                let mut bases = known.tree.bases();
                bases.retain(|_, base| Some(&*base) != default.as_ref());
                bases
            }),
        }
    }

    /// Builds the tree of each agent whose repo's refs or pull requests, or
    /// whose own branches, changed since it was.
    pub(crate) fn refresh_branches(&mut self) {
        let mut changed = Vec::new();
        for (repo, entry) in self.snapshot().iter().flat_map(|s| s.entries()) {
            let cached = self.tracked(entry.name()).and_then(|t| t.branches.as_ref());
            let Some(from) = self.branches_from(repo, entry) else {
                if cached.is_some() {
                    changed.push((entry.name().clone(), None));
                }
                continue;
            };
            if cached.is_some_and(|c| c.from == from) {
                continue;
            }
            let others = repo.entries().iter().filter(|e| e.name() != entry.name());
            let other_heads = others.filter_map(|e| e.head()?.branch().cloned()).collect();
            let tree = BranchTree::build(
                from.head.as_ref(),
                &from.created,
                &from.refs,
                &other_heads,
                &from.pulls,
            );
            changed.push((entry.name().clone(), Some(CachedBranches { from, tree })));
        }
        for (name, branches) in changed {
            let tracked = self.track(&name);
            if let Some(CachedBranches { from, .. }) = &branches {
                let local = &from.refs.branches().local;
                tracked.commits.retain(|of, _| match of {
                    CheckedOut::Branch(name) => {
                        from.head.as_ref() == Some(name) || local.iter().any(|b| b.name() == name)
                    }
                    CheckedOut::Detached(_) => true,
                });
            }
            tracked.branches = branches;
        }
    }

    fn branches_from(&self, repo: &Repo, entry: &Entry) -> Option<BranchesFrom> {
        let root = repo.key().root()?;
        let compared = || self.facts(entry.name())?.compared.branch();
        let head = entry.head().and_then(agent_core::model::Head::branch);
        let refs = self.repo_refs.get(root)?.refs()?;
        let created = match entry.checkout() {
            Some(agent_core::model::Checkout::Main(_)) => {
                let Branches {
                    local,
                    in_worktrees,
                    ..
                } = refs.branches();
                let names = local.iter().map(LocalBranch::name);
                names
                    .filter(|b| !in_worktrees.contains(*b))
                    .cloned()
                    .collect()
            }
            Some(
                agent_core::model::Checkout::Agent(_) | agent_core::model::Checkout::External(_),
            )
            | None => self
                .tracked(entry.name())
                .map_or_else(Vec::new, |t| t.created_branches.clone()),
        };
        Some(BranchesFrom {
            snapshots: self.snapshots,
            head: head.or_else(compared).cloned(),
            created,
            refs: refs.clone(),
            pulls: self.pulls.all_for_repo(root),
        })
    }

    pub fn branch_view(&self, entry: &Entry) -> BranchView {
        self.repo_root(entry)
            .zip(self.branch_list(entry).selected())
            .map_or(BranchView::Head(None), |(root, row)| {
                self.view_of(entry, root, row)
            })
    }

    /// The branch the cursor of [3] Branches is on, and the tree it is in.
    fn pointed_branch(&self, entry: &Entry) -> Option<(&BranchTree, BranchName)> {
        let name = self.branch_list(entry).selected()?.name()?.clone();
        Some((self.branch_tree(entry)?, name))
    }

    /// The whole stack, while [0] and `⏎` are about that and not the
    /// selected branch.
    pub(super) fn shown_stack(&self, entry: &Entry) -> Option<StackKey> {
        let Shows::WholeStack { through } = &self.tracked(entry.name())?.branch_shows else {
            return None;
        };
        let (tree, name) = self.pointed_branch(entry)?;
        let stack = tree
            .same_stack(through, &name)
            .then(|| tree.whole_stack(&name))?;
        Some(StackKey {
            agent: entry.name().clone(),
            repo: self.repo_root(entry)?.clone(),
            stack: stack.ok()?,
        })
    }

    /// What `S` has [0] and `⏎` go to, or why nothing.
    pub fn other_shows(&self) -> Result<Shows, NoStack> {
        let entry = self.selected_entry().ok_or(NoStack::Single)?;
        if self.shown_stack(entry).is_some() {
            return Ok(Shows::Branch);
        }
        let (tree, through) = self.pointed_branch(entry).ok_or(NoStack::Single)?;
        tree.whole_stack(&through)?;
        Ok(Shows::WholeStack { through })
    }

    /// The forge's page for the stack the selected branch is in, while [0]
    /// shows the whole stack.
    pub fn stack_link(&self) -> Option<&WebLink> {
        let Hover::WholeStack(_) = self.hover()? else {
            return None;
        };
        self.selected_branch_pr()?.stack.as_ref()
    }

    pub(super) fn follow_stack(&mut self) {
        let Some(entry) = self.selected_entry() else {
            return;
        };
        let name = entry.name().clone();
        let Some(Shows::WholeStack { through }) = self.tracked(&name).map(|t| &t.branch_shows)
        else {
            return;
        };
        let pointed = self.pointed_branch(entry);
        let within = pointed.filter(|(tree, branch)| tree.same_stack(through, branch));
        let shows = within.map_or(Shows::Branch, |(_, through)| Shows::WholeStack { through });
        self.track(&name).branch_shows = shows;
    }

    fn view_of(&self, entry: &Entry, root: &RepoRoot, row: &BranchRow) -> BranchView {
        let b = match row {
            BranchRow::Trunk(b)
            | BranchRow::Branch(b, _)
            | BranchRow::Listed(b)
            | BranchRow::Stack {
                lowest: Rung::Owned(b),
                ..
            } => b,
            BranchRow::Missing(missing, _)
            | BranchRow::Stack {
                lowest: Rung::Missing(missing),
                ..
            } => return BranchView::Missing(missing.clone()),
            BranchRow::Finished { .. } => return BranchView::Finished,
        };
        if b.is_head {
            return BranchView::Head(Some(b.name.clone()));
        }
        match b.standing.base() {
            Ok(base) => {
                let range = BranchRange {
                    base: base.clone(),
                    head: b.name.clone(),
                };
                BranchView::Range(RangeBranchKey {
                    agent: entry.name().clone(),
                    repo: root.clone(),
                    tips: self.tips(root, &DiffRange::Branch(range.clone())),
                    range,
                })
            }
            Err(why) => BranchView::Unbased(b.name.clone(), why.clone()),
        }
    }

    pub fn selected_branch_row(&self) -> Option<BranchRow> {
        self.branch_list(self.selected_entry()?).selected().cloned()
    }

    /// What `-` and `=` act on under the cursor, and whether it is folded.
    /// None where there is nothing to fold.
    pub fn branch_fold(&self) -> Option<(Foldable, Fold)> {
        let row = self.selected_branch_row()?;
        let fold = match &row {
            BranchRow::Finished { fold, .. } => *fold,
            BranchRow::Stack { .. } => Fold::Closed,
            BranchRow::Trunk(_)
            | BranchRow::Branch(..)
            | BranchRow::Listed(_)
            | BranchRow::Missing(..) => Fold::Open,
        };
        let tree = self.branch_tree(self.selected_entry()?)?;
        Some((tree.foldable(&row.spot())?, fold))
    }

    /// Folding leaves the cursor on the row they fold into.
    pub fn fold_branches(&mut self, what: Foldable, to: Fold) {
        let Some(name) = self.selected_entry().map(|e| e.name().clone()) else {
            return;
        };
        let tracked = self.track(&name);
        let folded = match what {
            Foldable::Stack(lowest) => {
                match to {
                    Fold::Closed => tracked.branch_folds.stacks.insert(lowest.clone()),
                    Fold::Open => tracked.branch_folds.stacks.remove(&lowest),
                };
                BranchSpot::Branch(lowest)
            }
            Foldable::Finished => {
                tracked.branch_folds.finished = to;
                BranchSpot::Finished
            }
        };
        if to == Fold::Closed {
            tracked.branch_spot = Some(folded);
        }
    }

    pub fn selected_branch_pr(&self) -> Option<&agent_core::pulls::BranchPullRequest> {
        let (repo, _) = self.selected().and_then(|(r, e)| Some((r, e?)))?;
        let root = repo.key().root()?;
        let row = self.selected_branch_row()?;
        self.pulls.for_branch(root, row.name()?)
    }

    pub fn branch_is_head(&self) -> bool {
        self.selected_branch_row()
            .is_some_and(|row| row.branch().is_some_and(|b| b.is_head))
    }

    /// What is checked out, as its facts last said.
    pub(super) fn checked_out(&self, entry: &Entry) -> Option<CheckedOut> {
        let read = self.facts(entry.name());
        read.map(|facts| facts.compared.checkout())
            .or_else(|| entry.head()?.branch().cloned().map(CheckedOut::Branch))
    }

    /// What is to be asked about the selected branch. None while a message is
    /// being written, which `s` opens again instead.
    fn branch_request(&self) -> Option<ReplyTo> {
        if !self.hover()?.is_branch_page() {
            return None;
        }
        let to = self.selected_entry()?.name().clone();
        let compose = self.tracked(&to).and_then(|t| t.compose.as_ref());
        if compose.is_some_and(Compose::holds_work) {
            return None;
        }
        let row = self.selected_branch_row()?;
        let branch = row.branch()?;
        let request = branch.standing.lost()?.request(&branch.name)?;
        Some(ReplyTo {
            to,
            content: Content::Asked(request),
        })
    }

    pub fn refresh_reply(&mut self) {
        self.reply = match self.peek {
            Some(_) => None,
            None => (self.main_focused().then(|| self.reply_target()).flatten())
                .or_else(|| self.branch_request()),
        };
    }
}
