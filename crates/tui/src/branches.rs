//! Agent-owned branches and `gh stack` topology for `[3] Branches`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::num::NonZeroUsize;

use agent_core::names::BranchName;
use agent_core::ports::{
    BranchPullRequest, HeadSince, LocalBranch, PullRequestState, RemoteBranch, Trunk,
};
use agent_core::revision::{BranchBase, BranchRange};

use crate::log::Quote;
use crate::model::{Fold, RepoRefs};
use crate::typed::Message;

/// What a branch's work is read against, and what became of its parent.
/// Only [`BranchTree::build`] makes one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Standing {
    base: Result<BranchBase, Unbased>,
    lost: Option<Lost>,
}

/// How a branch lost the one it is on. Its mark in [3], what [0] says and
/// what `s` asks for all come from it. A finished branch never has one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lost {
    /// What is under `on`, from the trunk up when that is known.
    pub under: Vec<BranchName>,
    pub on: BranchName,
    how: How,
}

/// `onto` is where it can go: the next one down that was neither closed nor
/// deleted. None of the names is known when no pull request gives one.
#[derive(Debug, Clone, PartialEq, Eq)]
enum How {
    /// Still there, so nothing has to move yet.
    Merged {
        into: Option<BranchName>,
    },
    MergedAndDeleted {
        into: Option<BranchName>,
        onto: Option<BranchName>,
    },
    Closed {
        onto: Option<BranchName>,
    },
    ClosedAndDeleted {
        onto: Option<BranchName>,
    },
    Unfetched,
}

/// What `s` asks the agent for about a branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    Move,
    Fetch,
}

impl Ask {
    pub fn hint(self) -> &'static str {
        match self {
            Self::Move => "ask agent to move it",
            Self::Fetch => "ask agent to fetch it",
        }
    }
}

/// What `s` writes in the message box: what is wrong, and what to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub ask: Ask,
    pub quote: Quote,
    pub text: Message,
}

const CANT_COMPARE: &str = "can't compare";

impl Lost {
    /// None for a merged one that is still there, which asks for nothing.
    fn word(&self) -> Option<&'static str> {
        match self.how {
            How::Merged { .. } => None,
            How::MergedAndDeleted { .. } => Some("move"),
            How::Closed { .. } => Some("on closed"),
            How::ClosedAndDeleted { .. } => Some("on deleted"),
            How::Unfetched => Some(CANT_COMPARE),
        }
    }

    pub fn is_wrong(&self) -> bool {
        self.word().is_some()
    }

    /// What the picture in [0] has under the name of `on`.
    pub fn became(&self) -> &'static str {
        match self.how {
            How::Merged { .. } => "merged",
            How::MergedAndDeleted { .. } => "merged, deleted",
            How::Closed { .. } => "closed",
            How::ClosedAndDeleted { .. } => "closed, deleted",
            How::Unfetched => "not fetched",
        }
    }

    fn what(&self) -> String {
        let on = &self.on;
        let within = |into: &Option<BranchName>| {
            into.as_ref()
                .map_or_else(String::new, |into| format!(" into {into}"))
        };
        match &self.how {
            How::Merged { into } => format!("{on} was merged{}", within(into)),
            How::MergedAndDeleted { into, .. } => {
                format!("{on} was merged{} and deleted", within(into))
            }
            How::Closed { .. } => format!("{on} was closed without being merged"),
            How::ClosedAndDeleted { .. } => {
                format!("{on} was closed and deleted without being merged")
            }
            How::Unfetched => format!("{on} isn't fetched"),
        }
    }

    /// What is wrong and what follows from it, for a branch whose commits
    /// are listed against `compared`.
    pub fn said(&self, compared: Option<&BranchName>) -> Vec<String> {
        let what = self.what();
        match (&self.how, compared) {
            (How::Merged { .. }, Some(base)) if *base != self.on => {
                vec![format!(
                    "{what}. The pull request still goes into {}.",
                    self.on
                )]
            }
            (How::Merged { .. }, _) => {
                vec![format!("{what}. This branch is still on top of it.")]
            }
            (How::MergedAndDeleted { onto, .. }, _) => vec![
                format!("{what}."),
                format!("This branch has to move onto {}.", named(onto.as_ref())),
            ],
            (How::ClosedAndDeleted { .. }, Some(base)) => vec![
                format!("{what}."),
                format!("Compared with {base}, so its commits show here too."),
            ],
            (How::Closed { .. } | How::ClosedAndDeleted { .. }, _) => vec![
                format!("{what}."),
                "Its commits are still in this branch.".to_string(),
            ],
            (How::Unfetched, base) => vec![
                match base {
                    Some(base) => format!("{what}, so this is compared with {base}."),
                    None => format!("{what}, so there is nothing to compare this with."),
                },
                "git fetch gets it.".to_string(),
            ],
        }
    }

    /// What to ask for `branch`, the one that lost it.
    pub fn request(&self, branch: &BranchName) -> Option<Request> {
        let (ask, text) = match &self.how {
            How::Merged { .. } => return None,
            How::MergedAndDeleted { onto, .. }
            | How::Closed { onto }
            | How::ClosedAndDeleted { onto } => (
                Ask::Move,
                format!("Move {branch} onto {}.", named(onto.as_ref())),
            ),
            How::Unfetched => (Ask::Fetch, format!("Fetch {}.", self.on)),
        };
        Some(Request {
            ask,
            quote: Quote::from_text(&self.what())?,
            text: text.as_str().into(),
        })
    }
}

fn named(onto: Option<&BranchName>) -> &str {
    onto.map_or("the default branch", BranchName::as_str)
}

/// Whether a branch may still get work, by its pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Work {
    Open,
    Finished,
}

impl Work {
    /// One with no pull request is open.
    pub fn of(pull: Option<&BranchPullRequest>) -> Self {
        match Fate::of(pull) {
            Fate::Live => Self::Open,
            Fate::Closed | Fate::ClosedAndDeleted | Fate::Merged | Fate::MergedAndDeleted => {
                Self::Finished
            }
        }
    }
}

/// What a pull request says became of its branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fate {
    /// Without one, not merged, or pushed to since.
    Live,
    /// Closed without being merged.
    Closed,
    ClosedAndDeleted,
    /// Merged, and still there with nothing pushed since.
    Merged,
    MergedAndDeleted,
}

impl Fate {
    fn of(pull: Option<&BranchPullRequest>) -> Self {
        let Some(pull) = pull else {
            return Self::Live;
        };
        match pull.state {
            PullRequestState::Open(_) | PullRequestState::Merged(HeadSince::Moved) => Self::Live,
            PullRequestState::Closed(HeadSince::Gone) => Self::ClosedAndDeleted,
            PullRequestState::Closed(HeadSince::Unmoved | HeadSince::Moved) => Self::Closed,
            PullRequestState::Merged(HeadSince::Unmoved) => Self::Merged,
            PullRequestState::Merged(HeadSince::Gone) => Self::MergedAndDeleted,
        }
    }

    fn is_gone(self) -> bool {
        match self {
            Self::MergedAndDeleted | Self::ClosedAndDeleted => true,
            Self::Live | Self::Closed | Self::Merged => false,
        }
    }
}

/// Why a branch has nothing to be read against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unbased {
    /// Origin has no default branch, and no pull request names a base.
    NoBase,
    /// The branch its pull request is onto is neither here nor among those
    /// fetched from origin.
    Unfetched(BranchName),
}

impl std::fmt::Display for Unbased {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoBase => f.write_str("no base"),
            Self::Unfetched(parent) => write!(f, "{parent} not fetched"),
        }
    }
}

impl Standing {
    pub fn base(&self) -> Result<&BranchBase, &Unbased> {
        self.base.as_ref()
    }

    pub fn lost(&self) -> Option<&Lost> {
        self.lost.as_ref()
    }

    /// Why there is nothing to compare with, unless `lost` says it.
    pub fn unsaid(&self) -> Option<&Unbased> {
        let said = matches!(&self.lost, Some(lost) if lost.how == How::Unfetched);
        self.base.as_ref().err().filter(|_| !said)
    }
}

/// One branch owned by (or chained into the stack of) an agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedBranch {
    pub name: BranchName,
    pub is_head: bool,
    pub work: Work,
    pub standing: Standing,
}

impl OwnedBranch {
    /// The word on its row for what is wrong with what it is on. What is
    /// checked out is compared by git's own facts when nothing says what
    /// that is.
    pub fn wrong(&self) -> Option<&'static str> {
        match (&self.standing.lost, &self.standing.base) {
            (Some(lost), _) => lost.word(),
            (None, Err(Unbased::NoBase)) if self.is_head => None,
            (None, Err(Unbased::NoBase | Unbased::Unfetched(_))) => {
                (self.work == Work::Open).then_some(CANT_COMPARE)
            }
            (None, Ok(_)) => None,
        }
    }
}

/// A branch that an open one is on and that isn't the agent's. It has no
/// range, so nothing of it can be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingBranch {
    pub name: BranchName,
    pub why: Away,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Away {
    Unfetched,
    /// Merged and deleted.
    Merged,
    /// Closed and deleted.
    Closed,
    OnOrigin,
    /// Here, and checked out in another worktree or under one that is.
    Elsewhere,
}

impl std::fmt::Display for MissingBranch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let why = match self.why {
            Away::Unfetched => "not fetched",
            Away::Merged => "was merged and deleted",
            Away::Closed => "was closed and deleted",
            Away::OnOrigin => "is only on origin",
            Away::Elsewhere => "isn't one of this agent's branches",
        };
        write!(f, "{} {why}", self.name)
    }
}

/// A branch the tree has a row for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rung {
    Owned(OwnedBranch),
    Missing(MissingBranch),
}

impl Rung {
    pub fn name(&self) -> &BranchName {
        match self {
            Self::Owned(branch) => &branch.name,
            Self::Missing(missing) => &missing.name,
        }
    }

    pub fn owned(&self) -> Option<&OwnedBranch> {
        match self {
            Self::Owned(branch) => Some(branch),
            Self::Missing(_) => None,
        }
    }
}

/// A branch and those started from it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Node {
    rung: Rung,
    on_top: Vec<Node>,
}

impl Node {
    fn branches(&self) -> Vec<&OwnedBranch> {
        let above = self.on_top.iter().flat_map(Self::branches);
        self.rung.owned().into_iter().chain(above).collect()
    }

    fn holds(&self, name: &BranchName) -> bool {
        self.rung.name() == name || self.on_top.iter().any(|n| n.holds(name))
    }

    /// The agent's branches on top of it, when it has two or more to fold.
    fn folded(&self) -> Option<Vec<&OwnedBranch>> {
        let above: Vec<_> = self.on_top.iter().flat_map(Self::branches).collect();
        let own = above.len() + usize::from(self.rung.owned().is_some());
        (own > 1).then_some(above)
    }

    /// The branch on top of it, unless it splits.
    fn straight_on(&self) -> Option<&Self> {
        match self.on_top.as_slice() {
            [only] => Some(only),
            _ => None,
        }
    }

    /// Itself and those in a straight line on top of it, lowest first.
    fn line(&self) -> impl Iterator<Item = &Self> {
        std::iter::successors(Some(self), |n| n.straight_on())
    }

    /// The branches `name` is on, itself, and those in a straight line on
    /// top of it, lowest first. None when it isn't here.
    fn line_through(&self, name: &BranchName) -> Option<Vec<&Rung>> {
        if self.rung.name() == name {
            return Some(self.line().map(|n| &n.rung).collect());
        }
        let above = self.on_top.iter().find_map(|n| n.line_through(name))?;
        Some(std::iter::once(&self.rung).chain(above).collect())
    }

    /// Takes out the finished branches with no open one on top of them, but
    /// for the one checked out.
    fn prune(mut self, finished: &mut Vec<OwnedBranch>) -> Option<Self> {
        self.on_top = std::mem::take(&mut self.on_top)
            .into_iter()
            .filter_map(|n| n.prune(finished))
            .collect();
        match self.rung {
            Rung::Owned(branch)
                if self.on_top.is_empty() && branch.work == Work::Finished && !branch.is_head =>
            {
                finished.push(branch);
                None
            }
            Rung::Missing(_) if self.on_top.is_empty() => None,
            Rung::Owned(_) | Rung::Missing(_) => Some(self),
        }
    }

    fn rows(&self, under: &[Arm], arm: Arm, rows: &mut Vec<BranchRow>) {
        let length = self.line().count();
        let mut top = self;
        for (i, node) in self.line().enumerate() {
            let lead = Lead {
                under: under.to_vec(),
                arm,
                link: Link::of(i, length),
            };
            rows.push(match &node.rung {
                Rung::Owned(branch) => BranchRow::Branch(branch.clone(), lead),
                Rung::Missing(missing) => BranchRow::Missing(missing.clone(), lead),
            });
            top = node;
        }
        let under = [under, &[arm]].concat();
        for (i, branch) in top.on_top.iter().enumerate() {
            branch.rows(&under, Arm::of(i, top.on_top.len()), rows);
        }
    }
}

/// Whether more hang under the same branch below this one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arm {
    Middle,
    Last,
}

impl Arm {
    fn of(at: usize, of: usize) -> Self {
        if at + 1 == of {
            Self::Last
        } else {
            Self::Middle
        }
    }

    fn tee(self) -> &'static str {
        match self {
            Self::Middle => "├─",
            Self::Last => "└─",
        }
    }

    fn passing(self) -> &'static str {
        match self {
            Self::Middle => "│ ",
            Self::Last => "  ",
        }
    }

    /// What is drawn before the name of a folded stack.
    pub fn folded(self) -> String {
        format!("{}▸ ", self.tee())
    }
}

/// Where a branch is in a line of them, each on the one before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    Alone,
    Lowest,
    Between,
    Top,
}

impl Link {
    pub fn of(at: usize, of: usize) -> Self {
        match (at == 0, at + 1 == of) {
            (true, true) => Self::Alone,
            (true, false) => Self::Lowest,
            (false, false) => Self::Between,
            (false, true) => Self::Top,
        }
    }

    /// The line beside its name.
    pub fn mark(self) -> &'static str {
        match self {
            Self::Alone => "─",
            Self::Lowest => "┐",
            Self::Between => "│",
            Self::Top => "└",
        }
    }

    /// The line beside what is listed under its name.
    pub fn below(self) -> &'static str {
        match self {
            Self::Lowest | Self::Between => "│",
            Self::Alone | Self::Top => " ",
        }
    }
}

/// What a row of the tree draws before its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lead {
    /// The arms of the splits it is above, outermost first.
    under: Vec<Arm>,
    arm: Arm,
    link: Link,
}

impl Lead {
    /// At most `most` arms, its own included. When there are more, those
    /// nearest the trunk stay and its own does.
    pub fn drawn(&self, most: usize) -> String {
        let Self { under, arm, link } = self;
        let kept = under.len().min(most.saturating_sub(1));
        let outer = under.iter().take(kept).enumerate().map(|(i, arm)| {
            let left_out = i + 1 == kept && kept < under.len();
            [arm.passing(), if left_out { "… " } else { "  " }].concat()
        });
        let outer: String = outer.collect();
        let stem = match link {
            Link::Alone | Link::Lowest => arm.tee(),
            Link::Between | Link::Top => arm.passing(),
        };
        format!("{outer}{stem}{} ", link.mark())
    }
}

/// What the tree grows from.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Root {
    CheckedOut(OwnedBranch),
    Named(BranchName),
    Unknown,
}

/// An agent's branches as they were started from each other. What it holds
/// never depends on the order they were listed in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchTree {
    root: Root,
    /// Each by its lowest branch, the one with what is checked out first.
    stacks: Vec<Node>,
    /// Those nothing open is on top of, newest first.
    finished: Vec<OwnedBranch>,
}

/// What the cursor of `[3] Branches` is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchSpot {
    Branch(BranchName),
    Finished,
}

/// What `-` and `=` fold and expand in `[3] Branches`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Foldable {
    /// By its lowest branch.
    Stack(BranchName),
    Finished,
}

/// What the user folded in one agent's `[3] Branches`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchFolds {
    /// The lowest branch of each stack that was.
    pub stacks: HashSet<BranchName>,
    pub finished: Fold,
}

impl Default for BranchFolds {
    fn default() -> Self {
        Self {
            stacks: HashSet::new(),
            finished: Fold::Closed,
        }
    }
}

/// What `[0]` shows of the branch the cursor of `[3] Branches` is on, and
/// `⏎` opens the files of.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Shows {
    #[default]
    Branch,
    /// `through` is the branch the cursor was last on, so going to one of
    /// another stack ends it.
    WholeStack { through: BranchName },
}

/// An open branch of a whole stack, and those right under it that aren't
/// the agent's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub missing: Vec<MissingBranch>,
    pub branch: OwnedBranch,
}

/// Open branches on top of each other, and what they have together: the
/// highest of them against what the lowest sits on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WholeStack {
    pub lowest: Step,
    pub next: Step,
    pub rest: Vec<Step>,
    pub range: BranchRange,
}

impl WholeStack {
    fn steps(&self) -> impl Iterator<Item = &Step> {
        [&self.lowest, &self.next].into_iter().chain(&self.rest)
    }

    /// The agent's branches, lowest first.
    pub fn branches(&self) -> impl Iterator<Item = &OwnedBranch> {
        self.steps().map(|step| &step.branch)
    }

    /// Every branch of it, lowest first.
    pub fn rungs(&self) -> Vec<Rung> {
        let rungs = self.steps().flat_map(|step| {
            let missing = step.missing.iter().cloned().map(Rung::Missing);
            missing.chain([Rung::Owned(step.branch.clone())])
        });
        rungs.collect()
    }
}

/// Why a branch has no whole stack to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoStack {
    Single,
    /// The lowest has nothing to be read against.
    Unbased(Unbased),
}

impl std::fmt::Display for NoStack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Single => f.write_str("no stack here"),
            Self::Unbased(why) => why.fmt(f),
        }
    }
}

/// How many rows of `[3]` the branches have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Room {
    Any,
    Rows(usize),
}

/// The row above the branches, which the cursor never goes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Heading {
    Trunk(BranchName),
    NoTrunk,
}

/// One selectable row in `[3] Branches`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchRow {
    /// The trunk, when it is checked out.
    Trunk(OwnedBranch),
    Branch(OwnedBranch, Lead),
    Missing(MissingBranch, Lead),
    /// A finished one, without what it was started from.
    Listed(OwnedBranch),
    /// A folded stack.
    Stack {
        lowest: Rung,
        above: Vec<OwnedBranch>,
        arm: Arm,
    },
    Finished {
        count: NonZeroUsize,
        fold: Fold,
    },
}

impl BranchRow {
    /// The agent's branch its keys act on, the lowest of a folded stack.
    pub fn branch(&self) -> Option<&OwnedBranch> {
        match self {
            Self::Trunk(branch) | Self::Branch(branch, _) | Self::Listed(branch) => Some(branch),
            Self::Stack { lowest, .. } => lowest.owned(),
            Self::Missing(..) | Self::Finished { .. } => None,
        }
    }

    pub fn name(&self) -> Option<&BranchName> {
        match self {
            Self::Missing(missing, _) => Some(&missing.name),
            Self::Stack { lowest, .. } => Some(lowest.name()),
            Self::Trunk(_) | Self::Branch(..) | Self::Listed(_) | Self::Finished { .. } => {
                self.branch().map(|b| &b.name)
            }
        }
    }

    pub fn spot(&self) -> BranchSpot {
        self.name().map_or(BranchSpot::Finished, |name| {
            BranchSpot::Branch(name.clone())
        })
    }
}

/// The rows of `[3] Branches`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BranchList {
    /// None when the trunk is checked out, so is the first row, or when
    /// there are no rows.
    pub heading: Option<Heading>,
    pub rows: Vec<BranchRow>,
    /// The row the cursor is on.
    pub at: usize,
}

impl BranchList {
    pub fn selected(&self) -> Option<&BranchRow> {
        self.rows.get(self.at)
    }

    /// How many lines it takes to draw.
    pub fn height(&self) -> usize {
        self.rows.len() + usize::from(self.heading.is_some())
    }
}

/// What a repo's refs and pull requests say of how its branches stack.
struct Stacks<'a> {
    trunk: &'a Trunk,
    local: HashMap<&'a BranchName, &'a LocalBranch>,
    on_origin: HashMap<&'a BranchName, &'a RemoteBranch>,
    /// By [`BranchPullRequest::local_branch`], so a fork's head is never the
    /// branch of this repo that has its name.
    pulls: HashMap<BranchName, &'a BranchPullRequest>,
}

impl<'a> Stacks<'a> {
    fn new(refs: &'a RepoRefs, pulls: &'a [BranchPullRequest]) -> Self {
        let local = refs.branches.local.iter();
        let on_origin = refs.branches.on_origin.iter();
        Self {
            trunk: &refs.trunk,
            local: local.map(|branch| (branch.name(), branch)).collect(),
            on_origin: on_origin.map(|branch| (branch.name(), branch)).collect(),
            // The first of a branch is the one `PullIndex::for_branch` gives.
            pulls: pulls.iter().rev().map(|p| (p.local_branch(), p)).collect(),
        }
    }

    fn is_trunk(&self, branch: &BranchName) -> bool {
        self.trunk.is(branch)
    }

    fn found(&self, branch: &BranchName) -> Result<BranchBase, Unbased> {
        let local = self.local.get(branch).copied().map(BranchBase::from);
        local
            .or_else(|| self.on_origin.get(branch).copied().map(BranchBase::from))
            .ok_or_else(|| Unbased::Unfetched(branch.clone()))
    }

    fn missing(&self, branch: &BranchName) -> MissingBranch {
        let why = match self.fate(branch) {
            Fate::MergedAndDeleted => Away::Merged,
            Fate::ClosedAndDeleted => Away::Closed,
            Fate::Live | Fate::Merged | Fate::Closed => {
                if self.local.contains_key(branch) {
                    Away::Elsewhere
                } else if self.on_origin.contains_key(branch) {
                    Away::OnOrigin
                } else {
                    Away::Unfetched
                }
            }
        };
        MissingBranch {
            name: branch.clone(),
            why,
        }
    }

    fn work(&self, branch: &BranchName) -> Work {
        Work::of(self.pulls.get(branch).copied())
    }

    fn fate(&self, branch: &BranchName) -> Fate {
        Fate::of(self.pulls.get(branch).copied())
    }

    /// The branch the pull request of `branch` is onto. The trunk is onto
    /// none, whatever was merged from it.
    fn onto(&self, branch: &BranchName) -> Option<&'a BranchName> {
        if self.is_trunk(branch) {
            return None;
        }
        let base = self.pulls.get(branch)?.base.as_ref()?;
        (base != branch).then_some(base)
    }

    /// The branch `branch` is stacked on, which the trunk never is.
    fn parent(&self, branch: &BranchName) -> Option<&'a BranchName> {
        self.onto(branch).filter(|base| !self.is_trunk(base))
    }

    /// The branches under `branch`, nearest first, whether or not they are
    /// here. Ones that are onto each other in a round come up again.
    fn under(&self, branch: &BranchName) -> impl Iterator<Item = &'a BranchName> {
        std::iter::successors(self.parent(branch), |b| self.parent(b)).take(self.pulls.len())
    }

    /// With no default branch on origin it is the one the pull requests of
    /// `listed` are onto, else one that is here.
    fn root(&self, checked_out: Option<OwnedBranch>, listed: &BTreeSet<BranchName>) -> Root {
        if let Some(branch) = checked_out {
            return Root::CheckedOut(branch);
        }
        let named = match self.trunk {
            Trunk::OnOrigin(default) => Some(default.name()),
            Trunk::Assumed => {
                let onto = listed.iter().filter_map(|b| self.onto(b));
                let here = self.local.keys().chain(self.on_origin.keys()).copied();
                onto.filter(|b| self.is_trunk(b))
                    .min()
                    .or_else(|| here.filter(|b| self.is_trunk(b)).min())
            }
        };
        named.map_or(Root::Unknown, |name| Root::Named(name.clone()))
    }

    /// The trunk, which a pull request calls `named`. Origin's copy of it
    /// when that is known.
    fn trunk(&self, named: Option<&BranchName>) -> Result<BranchBase, Unbased> {
        match self.trunk {
            Trunk::OnOrigin(default) => Ok(default.into()),
            Trunk::Assumed => self.found(named.ok_or(Unbased::NoBase)?),
        }
    }

    fn trunk_name(&self, named: Option<&'a BranchName>) -> Option<&'a BranchName> {
        match self.trunk {
            Trunk::OnOrigin(default) => Some(default.name()),
            Trunk::Assumed => named,
        }
    }

    fn standing(&self, branch: &BranchName) -> Standing {
        let Some(parent) = self.parent(branch) else {
            return Standing {
                base: self.trunk(self.onto(branch)),
                lost: None,
            };
        };
        let base = match self.down(branch, Fate::is_gone) {
            Ok(next) => self.found(next),
            Err(named) => self.trunk(named),
        };
        let lost = self.lost(branch, parent, &base);
        Standing { base, lost }
    }

    /// Only a branch with an open pull request is asked to leave its parent.
    fn lost(
        &self,
        branch: &BranchName,
        parent: &'a BranchName,
        base: &Result<BranchBase, Unbased>,
    ) -> Option<Lost> {
        if self.work(branch) == Work::Finished {
            return None;
        }
        let open = self.pulls.get(branch).is_some_and(|pr| pr.state.is_open());
        let into = self.onto(parent).cloned();
        let onto = || {
            let next = self.down(branch, |fate| fate.is_gone() || fate == Fate::Closed);
            next.map_or_else(|named| self.trunk_name(named), Some)
                .cloned()
        };
        let (on, how) = match (self.fate(parent), base) {
            (Fate::MergedAndDeleted, _) if open => {
                (parent, How::MergedAndDeleted { into, onto: onto() })
            }
            (Fate::ClosedAndDeleted, _) if open => (parent, How::ClosedAndDeleted { onto: onto() }),
            (_, Err(Unbased::Unfetched(away))) => (away, How::Unfetched),
            (Fate::Merged, _) if open => (parent, How::Merged { into }),
            (Fate::Closed, _) if open => (parent, How::Closed { onto: onto() }),
            (
                Fate::Live
                | Fate::Merged
                | Fate::MergedAndDeleted
                | Fate::Closed
                | Fate::ClosedAndDeleted,
                Ok(_) | Err(Unbased::NoBase),
            ) => return None,
        };
        let mut under: Vec<BranchName> = Vec::new();
        for next in self.under(on) {
            if [on, branch].contains(&next) || under.contains(next) {
                break;
            }
            under.push(next.clone());
        }
        let lowest = self.onto(under.last().unwrap_or(on));
        under.extend(
            self.trunk_name(lowest.filter(|b| self.is_trunk(b)))
                .cloned(),
        );
        under.reverse();
        Some(Lost {
            under,
            on: on.clone(),
            how,
        })
    }

    /// The first of those under `branch` that isn't `past`, else what the
    /// lowest of them calls the trunk. A round ends at `branch`.
    fn down(
        &self,
        branch: &BranchName,
        past: impl Fn(Fate) -> bool,
    ) -> Result<&'a BranchName, Option<&'a BranchName>> {
        let mut lowest = branch;
        for next in self.under(branch).take_while(|next| *next != branch) {
            if !past(self.fate(next)) {
                return Ok(next);
            }
            lowest = next;
        }
        Err(self.onto(lowest).filter(|b| self.is_trunk(b)))
    }

    /// The nearest of `listed` under each of them that has one, with every
    /// round cut under its first branch by name.
    fn parents(&self, listed: &BTreeSet<BranchName>) -> BTreeMap<BranchName, BranchName> {
        let mut parents: BTreeMap<BranchName, BranchName> = listed
            .iter()
            .filter_map(|b| {
                let parent = self.under(b).find(|p| *p != b && listed.contains(*p))?;
                Some((b.clone(), parent.clone()))
            })
            .collect();
        for branch in listed {
            let on_a_round = std::iter::successors(parents.get(branch), |b| parents.get(*b))
                .take(listed.len())
                .any(|b| b == branch);
            if on_a_round {
                parents.remove(branch);
            }
        }
        parents
    }
}

impl BranchTree {
    /// - `head`: the checkout's current `HEAD` branch (always included when present)
    /// - `created`: branches created in this worktree (from reflogs)
    /// - `refs`: the repo's branches (for PR `baseRefName` chaining) and its trunk
    /// - `other_heads`: branches checked out in other worktrees of the same repo
    /// - `repo_pulls`: all known PRs for this repo
    pub fn build(
        head: Option<&BranchName>,
        created: &[BranchName],
        refs: &RepoRefs,
        other_heads: &HashSet<BranchName>,
        repo_pulls: &[BranchPullRequest],
    ) -> Self {
        let stacks = Stacks::new(refs, repo_pulls);
        let mut owned: BTreeSet<BranchName> = head.into_iter().cloned().collect();
        owned.extend(
            created
                .iter()
                .filter(|b| !stacks.is_trunk(b) && !other_heads.contains(*b))
                .cloned(),
        );
        expand_pr_chain(&mut owned, &stacks, other_heads);

        let of = |branch: &BranchName| OwnedBranch {
            name: branch.clone(),
            is_head: head == Some(branch),
            work: stacks.work(branch),
            standing: stacks.standing(branch),
        };
        let trunk = head.filter(|b| stacks.is_trunk(b));
        if let Some(trunk) = trunk {
            owned.remove(trunk);
        }
        let open = owned.iter().filter(|b| stacks.work(b) == Work::Open);
        let under_open = open.flat_map(|b| stacks.under(b)).cloned();
        let listed: BTreeSet<BranchName> = under_open.chain(owned.iter().cloned()).collect();
        let parents = stacks.parents(&listed);
        let rung = |branch: &BranchName| {
            if owned.contains(branch) {
                Rung::Owned(of(branch))
            } else {
                Rung::Missing(stacks.missing(branch))
            }
        };
        let mut finished = Vec::new();
        let mut trees: Vec<Node> = listed
            .iter()
            .filter(|b| !parents.contains_key(*b))
            .filter_map(|b| grown(b, &parents, &rung).prune(&mut finished))
            .collect();
        trees.sort_by_key(|tree| !head.is_some_and(|h| tree.holds(h)));
        finished.sort_by_key(|b| {
            let number = stacks.pulls.get(&b.name).map(|pr| pr.pr.number);
            (std::cmp::Reverse(number), b.name.clone())
        });
        Self {
            root: stacks.root(trunk.map(of), &listed),
            stacks: trees,
            finished,
        }
    }

    /// Every branch: each stack from its lowest, then the finished ones.
    pub fn branches(&self) -> Vec<&OwnedBranch> {
        let trunk = match &self.root {
            Root::CheckedOut(branch) => Some(branch),
            Root::Named(_) | Root::Unknown => None,
        };
        trunk
            .into_iter()
            .chain(self.stacks.iter().flat_map(Node::branches))
            .chain(&self.finished)
            .collect()
    }

    pub fn find(&self, name: &BranchName) -> Option<&OwnedBranch> {
        self.branches().into_iter().find(|b| b.name == *name)
    }

    pub fn bases(&self) -> BTreeMap<BranchName, BranchBase> {
        let branches = self.branches().into_iter();
        branches
            .filter_map(|b| Some((b.name.clone(), b.standing.base.clone().ok()?)))
            .collect()
    }

    pub fn head(&self) -> Option<&OwnedBranch> {
        self.branches().into_iter().find(|b| b.is_head)
    }

    pub fn finished(&self) -> &[OwnedBranch] {
        &self.finished
    }

    fn is_finished(&self, name: &BranchName) -> bool {
        self.finished.iter().any(|b| b.name == *name)
    }

    fn stack_holding(&self, name: &BranchName) -> Option<&Node> {
        self.stacks.iter().find(|stack| stack.holds(name))
    }

    /// The agent's branches in the stack `name` is in, itself included.
    pub fn stack_of(&self, name: &BranchName) -> Vec<&OwnedBranch> {
        self.stack_holding(name)
            .map_or_else(Vec::new, Node::branches)
    }

    pub fn same_stack(&self, one: &BranchName, other: &BranchName) -> bool {
        self.stack_holding(one).is_some_and(|s| s.holds(other))
    }

    /// The open branches in a line through `name`, up to where it next
    /// splits.
    pub fn whole_stack(&self, name: &BranchName) -> Result<WholeStack, NoStack> {
        let stack = self.stack_holding(name);
        let line = stack.and_then(|stack| stack.line_through(name));
        let mut missing = Vec::new();
        let mut open = line.into_iter().flatten().filter_map(|rung| match rung {
            Rung::Missing(branch) => {
                missing.push(branch.clone());
                None
            }
            Rung::Owned(branch) => (branch.work == Work::Open).then(|| Step {
                missing: std::mem::take(&mut missing),
                branch: branch.clone(),
            }),
        });
        let (Some(lowest), Some(next)) = (open.next(), open.next()) else {
            return Err(NoStack::Single);
        };
        let rest: Vec<_> = open.collect();
        let base = lowest.branch.standing.base.clone();
        let base = base.map_err(NoStack::Unbased)?;
        let head = rest.last().unwrap_or(&next).branch.name.clone();
        Ok(WholeStack {
            range: BranchRange { base, head },
            lowest,
            next,
            rest,
        })
    }

    /// None where there is nothing to fold: on the trunk, and in a stack
    /// with one branch of the agent's.
    pub fn foldable(&self, spot: &BranchSpot) -> Option<Foldable> {
        match spot {
            BranchSpot::Finished => Some(Foldable::Finished),
            BranchSpot::Branch(name) if self.is_finished(name) => Some(Foldable::Finished),
            BranchSpot::Branch(name) => {
                let stack = self.stack_holding(name)?;
                stack.folded()?;
                Some(Foldable::Stack(stack.rung.name().clone()))
            }
        }
    }

    /// Its rows with the cursor on `spot`, or on what is checked out when
    /// that is none or gone. When they don't fit in `room`, every stack the
    /// cursor isn't in is folded.
    pub fn list(&self, folds: &BranchFolds, spot: Option<&BranchSpot>, room: Room) -> BranchList {
        let known = spot.filter(|spot| match spot {
            BranchSpot::Branch(name) => {
                self.find(name).is_some() || self.stack_holding(name).is_some()
            }
            BranchSpot::Finished => !self.finished.is_empty(),
        });
        let checked_out = || self.head().map(|b| BranchSpot::Branch(b.name.clone()));
        let spot = known.cloned().or_else(checked_out);
        let whole = self.list_folding(folds, spot.as_ref(), Overflow::Stays);
        match room {
            Room::Rows(rows) if whole.height() > rows => {
                self.list_folding(folds, spot.as_ref(), Overflow::Folds)
            }
            Room::Rows(_) | Room::Any => whole,
        }
    }

    fn list_folding(
        &self,
        folds: &BranchFolds,
        spot: Option<&BranchSpot>,
        overflow: Overflow,
    ) -> BranchList {
        let cursor = match spot {
            Some(BranchSpot::Branch(name)) => Some(name),
            Some(BranchSpot::Finished) | None => None,
        };
        let mut rows = Vec::new();
        let mut folded_at = None;
        if let Root::CheckedOut(branch) = &self.root {
            rows.push(BranchRow::Trunk(branch.clone()));
        }
        for (i, stack) in self.stacks.iter().enumerate() {
            let arm = Arm::of(i, self.stacks.len());
            let within = cursor.is_some_and(|name| stack.holds(name));
            let folds_away = overflow == Overflow::Folds && !within;
            match stack.folded() {
                Some(above) if folds_away || folds.stacks.contains(stack.rung.name()) => {
                    if within {
                        folded_at = Some(rows.len());
                    }
                    rows.push(BranchRow::Stack {
                        lowest: stack.rung.clone(),
                        above: above.into_iter().cloned().collect(),
                        arm,
                    });
                }
                Some(_) | None => {
                    stack.rows(&[], arm, &mut rows);
                }
            }
        }
        if let Some(count) = NonZeroUsize::new(self.finished.len()) {
            let within = cursor.is_some_and(|name| self.is_finished(name));
            let fold = if within { Fold::Open } else { folds.finished };
            rows.push(BranchRow::Finished { count, fold });
            if fold == Fold::Open {
                let finished = self.finished.iter().cloned();
                rows.extend(finished.map(BranchRow::Listed));
            }
        }
        let heading = match &self.root {
            _ if rows.is_empty() => None,
            Root::CheckedOut(_) => None,
            Root::Named(name) => Some(Heading::Trunk(name.clone())),
            Root::Unknown => Some(Heading::NoTrunk),
        };
        let at = folded_at
            .or_else(|| spot.and_then(|spot| rows.iter().position(|row| row.spot() == *spot)));
        BranchList {
            heading,
            rows,
            at: at.unwrap_or(0),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Overflow {
    Stays,
    Folds,
}

fn grown(
    branch: &BranchName,
    parents: &BTreeMap<BranchName, BranchName>,
    rung: &impl Fn(&BranchName) -> Rung,
) -> Node {
    let on_top = parents.iter().filter(|(_, parent)| *parent == branch);
    Node {
        rung: rung(branch),
        on_top: on_top.map(|(b, _)| grown(b, parents, rung)).collect(),
    }
}

/// Adds the local branches `owned` is stacked on and those with an open pull
/// request stacked on it, but for the ones another worktree has and those
/// past them. One between them that isn't here is looked past.
fn expand_pr_chain(
    owned: &mut BTreeSet<BranchName>,
    stacks: &Stacks<'_>,
    other_heads: &HashSet<BranchName>,
) {
    loop {
        let under = |b| stacks.under(b).take_while(|b| !other_heads.contains(*b));
        let parents = owned.iter().flat_map(under);
        let children = stacks.pulls.iter().filter_map(|(child, pr)| {
            let on_owned = || under(child).any(|p| owned.contains(p));
            (pr.state.is_open() && on_owned()).then_some(child)
        });
        let added: Vec<BranchName> = parents
            .chain(children)
            .filter(|b| {
                stacks.local.contains_key(b) && !other_heads.contains(*b) && !owned.contains(*b)
            })
            .cloned()
            .collect();
        if added.is_empty() {
            break;
        }
        owned.extend(added);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_core::ports::{Branches, Maturity, PullRequestHead};
    use agent_core::testing::{local_branch, remote_branch, sha};

    fn br(name: &str) -> BranchName {
        name.parse().expect("valid branch")
    }

    fn origin(name: &str) -> BranchBase {
        BranchBase::from(&remote_branch(name, "a1"))
    }

    fn here(name: &str) -> BranchBase {
        BranchBase::from(&local_branch(name, "a1"))
    }

    fn on(base: BranchBase) -> Standing {
        Standing {
            base: Ok(base),
            lost: None,
        }
    }

    fn unbased(why: Unbased) -> Standing {
        Standing {
            base: Err(why),
            lost: None,
        }
    }

    /// Of a branch on `on`, which was merged into the last of `under`.
    fn kept(under: &[&str], on: &str, base: BranchBase) -> Standing {
        let into = under.last().map(|b| br(b));
        Standing {
            base: Ok(base),
            lost: Some(lost(under, on, How::Merged { into })),
        }
    }

    /// The same with `on` deleted, so what is on it goes onto `onto`.
    fn deleted(under: &[&str], on: &str, onto: BranchBase) -> Standing {
        let how = How::MergedAndDeleted {
            into: under.last().map(|b| br(b)),
            onto: Some(onto.branch().clone()),
        };
        Standing {
            base: Ok(onto),
            lost: Some(lost(under, on, how)),
        }
    }

    fn lost(under: &[&str], on: &str, how: How) -> Lost {
        Lost {
            under: under.iter().map(|b| br(b)).collect(),
            on: br(on),
            how,
        }
    }

    /// A repo with `local` branches, and `origin/main` as its default.
    fn repo(local: &[&str]) -> RepoRefs {
        RepoRefs {
            trunk: Trunk::OnOrigin(remote_branch("main", "a1")),
            branches: Branches {
                local: local.iter().map(|b| local_branch(b, "a1")).collect(),
                on_origin: vec![remote_branch("main", "a1")],
            },
        }
    }

    fn locals(names: &[&BranchName]) -> RepoRefs {
        repo(&names.iter().map(|b| b.as_str()).collect::<Vec<_>>())
    }

    const OPEN: PullRequestState = PullRequestState::Open(Maturity::Ready);
    const CLOSED: PullRequestState = PullRequestState::Closed(HeadSince::Unmoved);

    /// The branches listed for `head`, with every branch of `local` in the
    /// repo and `origin/main` its default branch.
    fn listed(head: &str, local: &[&str], pulls: &[BranchPullRequest]) -> Vec<OwnedBranch> {
        listed_in(&repo(local), head, pulls)
    }

    fn listed_in(refs: &RepoRefs, head: &str, pulls: &[BranchPullRequest]) -> Vec<OwnedBranch> {
        let tree = BranchTree::build(Some(&br(head)), &[], refs, &HashSet::new(), pulls);
        tree.branches().into_iter().cloned().collect()
    }

    fn names(listed: &[OwnedBranch]) -> Vec<&str> {
        listed.iter().map(|b| b.name.as_str()).collect()
    }

    fn pr(number: u64, head: &str, base: &str, state: PullRequestState) -> BranchPullRequest {
        BranchPullRequest {
            pr: agent_core::names::PullRequest {
                owner: "acme".into(),
                repo: "api".into(),
                number,
            },
            head: PullRequestHead {
                branch: br(head),
                cross_repository: false,
            },
            head_sha: sha("a1"),
            base: Some(br(base)),
            state,
            checks: None,
            review: None,
            title: format!("PR {number}"),
            url: format!("https://github.com/acme/api/pull/{number}")
                .parse()
                .expect("a link"),
            stack: None,
        }
    }

    #[test]
    fn a_stack_is_found_from_any_of_its_branches_and_only_what_was_on_a_deleted_one_moves() {
        let pulls = [
            pr(1, "base", "main", PullRequestState::Merged(HeadSince::Gone)),
            pr(2, "oauth", "base", OPEN),
            pr(3, "pkce", "oauth", PullRequestState::Open(Maturity::Draft)),
        ];
        let refs = repo(&["base", "oauth", "pkce"]);
        let tree = BranchTree::build(Some(&br("oauth")), &[], &refs, &HashSet::new(), &pulls);
        let whole = tree.whole_stack(&br("pkce")).expect("two are open").range;
        assert_eq!(whole.to_string(), "origin/main..pkce");
        let listed: Vec<_> = tree
            .branches()
            .into_iter()
            .map(|b| (b.name.as_str(), b.is_head, b.standing.clone()))
            .collect();
        assert_eq!(
            listed,
            [
                ("base", false, on(origin("main"))),
                ("oauth", true, deleted(&["main"], "base", origin("main"))),
                ("pkce", false, on(here("oauth"))),
            ]
        );
    }

    #[test]
    fn a_base_with_no_local_branch_is_the_one_on_origin_once_it_is_fetched() {
        let pulls = [pr(1, "child", "parent", OPEN)];
        let mut refs = repo(&["child"]);
        let before = listed_in(&refs, "child", &pulls);
        assert_eq!(
            before[0].standing,
            Standing {
                base: Err(Unbased::Unfetched(br("parent"))),
                lost: Some(lost(&["main"], "parent", How::Unfetched)),
            }
        );
        refs.branches.on_origin.push(remote_branch("parent", "a1"));
        let listed = listed_in(&refs, "child", &pulls);
        assert_eq!(names(&listed), ["child"]);
        assert_eq!(listed[0].standing, on(origin("parent")));
    }

    #[test]
    fn with_no_default_branch_on_origin_main_and_master_are_still_no_ones_parent() {
        for trunk in ["main", "master"] {
            let pulls = [
                pr(1, "one", trunk, OPEN),
                pr(2, "two", "one", OPEN),
                pr(3, "other", trunk, OPEN),
            ];
            let mut refs = repo(&[trunk, "one", "two", "other"]);
            refs.trunk = Trunk::Assumed;
            refs.branches.on_origin.clear();
            assert_eq!(names(&listed_in(&refs, trunk, &pulls)), [trunk]);

            let stacked = listed_in(&refs, "two", &pulls);
            assert_eq!(names(&stacked), ["one", "two"]);
            let on_trunk = here(trunk);
            assert_eq!(stacked[0].standing, on(on_trunk.clone()));
            let tree = BranchTree::build(Some(&br("two")), &[], &refs, &HashSet::new(), &pulls);
            let whole = tree.whole_stack(&br("two")).expect("two are open").range;
            assert_eq!((whole.base, whole.head), (on_trunk, br("two")));
        }
    }

    #[test]
    fn only_what_was_on_a_branch_merged_and_deleted_has_to_move() {
        let develop = |since| pr(1, "develop", "main", PullRequestState::Merged(since));
        let fix = pr(2, "fix", "develop", OPEN);
        let mut fetched = repo(&["fix"]);
        fetched
            .branches
            .on_origin
            .push(remote_branch("develop", "a1"));
        let mut moved = repo(&["fix"]);
        moved.branches.local.push(local_branch("develop", "b2"));
        let local = here("develop");
        let moves = deleted(&["main"], "develop", origin("main"));
        for (refs, base) in [
            (fetched, origin("develop")),
            (repo(&["fix", "develop"]), local.clone()),
            (moved, local),
        ] {
            for (since, standing) in [
                (HeadSince::Gone, moves.clone()),
                (HeadSince::Unmoved, kept(&["main"], "develop", base.clone())),
                (HeadSince::Moved, on(base.clone())),
            ] {
                let listed = listed_in(&refs, "fix", &[develop(since), fix.clone()]);
                let fix = listed.into_iter().find(|b| b.is_head).expect("listed");
                assert_eq!(fix.standing, standing, "{since:?} on {base}");
            }
        }
        let gone = listed("fix", &["fix"], &[develop(HeadSince::Gone), fix]);
        assert_eq!(gone[0].standing, moves, "with no copy of it left");
    }

    #[test]
    fn a_branch_moves_no_further_than_a_merged_branch_that_is_still_there() {
        let merged = PullRequestState::Merged;
        for since in [HeadSince::Unmoved, HeadSince::Moved] {
            let pulls = [
                pr(3, "top", "mid", OPEN),
                pr(2, "mid", "develop", merged(HeadSince::Gone)),
                pr(1, "develop", "main", merged(since)),
            ];
            let listed = listed("top", &["top", "develop"], &pulls);
            let top = listed.iter().find(|b| b.is_head).expect("listed");
            let moves = deleted(&["main", "develop"], "mid", here("develop"));
            assert_eq!(top.standing, moves, "{since:?}");
        }
    }

    #[test]
    fn a_branch_whose_base_isnt_fetched_moves_only_when_what_it_was_on_is_deleted() {
        let merged = PullRequestState::Merged;
        let top = pr(3, "top", "mid", OPEN);
        let pulls = |since| {
            [
                top.clone(),
                pr(2, "mid", "develop", merged(since)),
                pr(1, "develop", "main", OPEN),
            ]
        };
        for (since, standing) in [
            (
                HeadSince::Gone,
                Standing {
                    base: Err(Unbased::Unfetched(br("develop"))),
                    lost: Some(lost(
                        &["main", "develop"],
                        "mid",
                        How::MergedAndDeleted {
                            into: Some(br("develop")),
                            onto: Some(br("develop")),
                        },
                    )),
                },
            ),
            (
                HeadSince::Unmoved,
                Standing {
                    base: Err(Unbased::Unfetched(br("mid"))),
                    lost: Some(lost(&["main", "develop"], "mid", How::Unfetched)),
                },
            ),
        ] {
            assert_eq!(
                listed("top", &["top"], &pulls(since))[0].standing,
                standing,
                "{since:?}"
            );
        }
    }

    /// The range of the stack of `one`, `two` and `three` that `one` is in.
    fn stack(pulls: &[BranchPullRequest]) -> Option<String> {
        let refs = repo(&["one", "two", "three"]);
        let created = [br("three")];
        let tree = BranchTree::build(Some(&br("one")), &created, &refs, &HashSet::new(), pulls);
        let whole = tree.whole_stack(&br("one")).ok()?;
        Some(whole.range.to_string())
    }

    fn chain(
        one: PullRequestState,
        two: PullRequestState,
        three: PullRequestState,
    ) -> Vec<BranchPullRequest> {
        vec![
            pr(1, "one", "main", one),
            pr(2, "two", "one", two),
            pr(3, "three", "two", three),
        ]
    }

    #[test]
    fn a_closed_branch_is_no_part_of_its_stack_and_breaks_none() {
        for (one, two, three, range) in [
            (OPEN, CLOSED, OPEN, Some("origin/main..three")),
            (OPEN, OPEN, CLOSED, Some("origin/main..two")),
            (CLOSED, OPEN, OPEN, Some("one..three")),
            (OPEN, CLOSED, CLOSED, None),
        ] {
            assert_eq!(stack(&chain(one, two, three)).as_deref(), range);
        }
    }

    #[test]
    fn a_closed_branch_beside_a_stack_is_no_part_of_it() {
        for (closed, open) in [("two", "three"), ("three", "two")] {
            let pulls = [
                pr(1, "one", "main", OPEN),
                pr(2, closed, "one", CLOSED),
                pr(3, open, "one", OPEN),
            ];
            let range = format!("origin/main..{open}");
            assert_eq!(stack(&pulls), Some(range), "{closed} closed");
        }
    }

    #[test]
    fn closed_branches_onto_each_other_are_under_no_stack() {
        let pulls = [
            pr(1, "one", "two", CLOSED),
            pr(2, "two", "one", CLOSED),
            pr(3, "three", "two", OPEN),
            pr(4, "four", "main", OPEN),
        ];
        let refs = repo(&["one", "two", "three", "four"]);
        let created = [br("four")];
        let tree = BranchTree::build(Some(&br("three")), &created, &refs, &HashSet::new(), &pulls);
        for name in ["one", "two", "three", "four"] {
            assert_eq!(tree.whole_stack(&br(name)), Err(NoStack::Single), "{name}");
        }
    }

    #[test]
    fn a_long_lived_branch_that_was_merged_and_moved_on_is_open_work() {
        let moved = PullRequestState::Merged(HeadSince::Moved);
        let pulls = [
            pr(1, "develop", "main", moved),
            pr(2, "fix", "develop", OPEN),
        ];
        let refs = repo(&["develop", "fix"]);
        let tree = BranchTree::build(Some(&br("fix")), &[], &refs, &HashSet::new(), &pulls);
        assert!(tree.whole_stack(&br("fix")).is_ok());
    }

    #[test]
    fn a_merged_pull_request_from_the_default_branch_lands_nothing() {
        let pulls = [
            pr(
                1,
                "main",
                "release",
                PullRequestState::Merged(HeadSince::Gone),
            ),
            pr(2, "fix", "main", OPEN),
        ];
        let listed = listed("fix", &["fix", "main", "release"], &pulls);
        assert_eq!(names(&listed), ["fix"]);
        assert_eq!(listed[0].standing, on(origin("main")));
    }

    #[test]
    fn the_default_branch_is_on_no_other_though_a_pull_request_merges_it_into_one() {
        for state in [OPEN, PullRequestState::Merged(HeadSince::Gone)] {
            let release = pr(1, "main", "release", state);
            let listed = listed("main", &["main", "release"], &[release]);
            assert_eq!(names(&listed), ["main"], "{state:?}");
            assert_eq!(listed[0].standing, on(origin("main")));
        }
    }

    #[test]
    fn a_forks_head_is_never_the_branch_of_the_same_name() {
        for state in [OPEN, PullRequestState::Merged(HeadSince::Gone)] {
            let mut from_fork = pr(7, "parent", "other", state);
            from_fork.head.cross_repository = true;
            let mut forks_main = pr(8, "main", "fix", state);
            forks_main.head.cross_repository = true;
            let pulls = [pr(1, "fix", "parent", OPEN), from_fork, forks_main];
            let listed = listed("fix", &["fix", "main", "other", "parent"], &pulls);
            assert_eq!(names(&listed), ["parent", "fix"], "{state:?}");
            assert_eq!(listed[1].standing, on(here("parent")));
        }
    }

    #[test]
    fn a_forks_branch_checked_out_for_review_has_its_pull_request() {
        let mut from_fork = pr(7, "main", "parent", OPEN);
        from_fork.head.cross_repository = true;
        let listed = listed("pr/7", &["pr/7", "main", "parent"], &[from_fork]);
        assert_eq!(names(&listed), ["parent", "pr/7"]);
    }

    #[test]
    fn a_checkout_on_the_default_branch_lists_no_pull_request_opened_onto_it() {
        let pulls = [
            pr(1, "one", "main", OPEN),
            pr(2, "two", "main", OPEN),
            pr(3, "three", "two", OPEN),
        ];
        let listed = listed("main", &["main", "one", "two", "three"], &pulls);
        assert_eq!(names(&listed), ["main"]);
        assert_eq!(listed[0].standing, on(origin("main")));
    }

    #[test]
    fn a_branch_moves_onto_the_next_one_down_that_was_neither_closed_nor_deleted() {
        let gone = PullRequestState::Closed(HeadSince::Gone);
        let merged = PullRequestState::Merged(HeadSince::Gone);
        for (mid, low, lowest, base, onto) in [
            (merged, OPEN, "main", "low", "low"),
            (merged, merged, "main", "origin/main", "main"),
            (merged, merged, "mid", "origin/main", "main"),
            (CLOSED, OPEN, "main", "mid", "low"),
            (CLOSED, CLOSED, "main", "mid", "main"),
            (gone, OPEN, "main", "low", "low"),
            (gone, CLOSED, "main", "low", "main"),
            (gone, gone, "main", "origin/main", "main"),
        ] {
            let pulls = [
                pr(3, "top", "mid", OPEN),
                pr(2, "mid", "low", mid),
                pr(1, "low", lowest, low),
            ];
            let listed = listed("top", &["low", "mid", "top"], &pulls);
            let top = listed.iter().find(|b| b.is_head).expect("listed");
            assert_eq!(top.standing.base().expect("compared").to_string(), base);
            let request = top.standing.lost().and_then(|lost| lost.request(&top.name));
            let text = request.expect("has to move").text;
            let moves = format!("Move top onto {onto}.");
            assert_eq!(text.as_str(), moves, "{mid:?} on {low:?}");
        }
    }

    #[test]
    fn a_branch_with_no_default_branch_and_no_pull_request_has_no_base() {
        let (one, two) = (br("one"), br("two"));
        let mut refs = locals(&[&one, &two]);
        refs.trunk = Trunk::Assumed;
        let created = std::slice::from_ref(&two);
        let tree = BranchTree::build(Some(&one), created, &refs, &HashSet::new(), &[]);
        let standings: Vec<_> = tree.branches().iter().map(|b| b.standing.clone()).collect();
        assert_eq!(
            standings,
            [unbased(Unbased::NoBase), unbased(Unbased::NoBase)]
        );
    }

    #[test]
    fn an_open_branch_onto_a_trunk_that_isnt_here_cant_be_compared() {
        let mut refs = repo(&["one", "two"]);
        refs.trunk = Trunk::Assumed;
        refs.branches.on_origin.clear();
        let pulls = [pr(1, "one", "main", OPEN), pr(2, "two", "main", CLOSED)];
        let created = [br("one"), br("two")];
        let tree = BranchTree::build(None, &created, &refs, &HashSet::new(), &pulls);
        let wrong = |name| tree.find(&br(name)).expect("listed").wrong();
        assert_eq!((wrong("one"), wrong("two")), (Some("can't compare"), None));
    }

    /// The rows of `tree` as they are drawn, with `>` on the cursor's.
    fn drawn(list: &BranchList) -> Vec<String> {
        let heading = list.heading.iter().map(|heading| match heading {
            Heading::Trunk(name) => format!("  {name}"),
            Heading::NoTrunk => "  ?".to_string(),
        });
        let rows = list.rows.iter().enumerate().map(|(i, row)| {
            let said = match row {
                BranchRow::Trunk(branch) => branch.name.to_string(),
                BranchRow::Branch(branch, lead) => {
                    let wrong = branch.wrong().map(|word| format!("  {word}"));
                    format!(
                        "{}{}{}",
                        lead.drawn(usize::MAX),
                        branch.name,
                        wrong.unwrap_or_default()
                    )
                }
                BranchRow::Listed(branch) => format!("  {}", branch.name),
                BranchRow::Missing(missing, lead) => {
                    format!("{}({missing})", lead.drawn(usize::MAX))
                }
                BranchRow::Stack { above, arm, .. } => {
                    let name = row.name().expect("named");
                    format!("{}{name} +{}", arm.folded(), above.len())
                }
                BranchRow::Finished { count, fold } => format!("{count} finished {fold:?}"),
            };
            format!("{} {said}", if i == list.at { ">" } else { " " })
        });
        heading.chain(rows).collect()
    }

    fn whole(tree: &BranchTree) -> Vec<String> {
        drawn(&tree.list(&BranchFolds::default(), None, Room::Any))
    }

    /// `cache-store` has `auth-types` and `forecast-cache` on top of it.
    fn split() -> Vec<BranchPullRequest> {
        vec![
            pr(39, "cache-key", "main", OPEN),
            pr(41, "cache-store", "cache-key", OPEN),
            pr(50, "auth-types", "cache-store", OPEN),
            pr(51, "auth-login", "auth-types", OPEN),
            pr(42, "forecast-cache", "cache-store", OPEN),
            pr(37, "fix-timezone", "main", OPEN),
        ]
    }

    #[test]
    fn a_split_hangs_from_the_name_of_the_branch_it_starts_from_however_it_is_listed() {
        let mut pulls = split();
        let mut names = [
            "auth-login",
            "auth-types",
            "cache-key",
            "cache-store",
            "fix-timezone",
            "forecast-cache",
        ];
        for turn in 0..names.len() {
            names.rotate_left(1);
            pulls.rotate_right(turn);
            pulls.swap(0, turn);
            let refs = repo(&names);
            let created: Vec<BranchName> = names.iter().map(|b| br(b)).collect();
            let head = br("forecast-cache");
            let tree = BranchTree::build(Some(&head), &created, &refs, &HashSet::new(), &pulls);
            assert_eq!(
                whole(&tree),
                [
                    "  main",
                    "  ├─┐ cache-key",
                    "  │ └ cache-store",
                    "  │   ├─┐ auth-types",
                    "  │   │ └ auth-login",
                    "> │   └── forecast-cache",
                    "  └── fix-timezone",
                ]
            );
        }
    }

    #[test]
    fn a_closed_branch_that_isnt_here_breaks_no_stack_and_no_order_does() {
        let pulls = chain(OPEN, PullRequestState::Closed(HeadSince::Gone), OPEN);
        for (head, created) in [("one", "three"), ("three", "one"), ("three", "three")] {
            let refs = repo(&["one", "three"]);
            let created = [br(created)];
            let head = br(head);
            let tree = BranchTree::build(Some(&head), &created, &refs, &HashSet::new(), &pulls);
            let rows: Vec<String> = whole(&tree).iter().map(|r| r[2..].to_string()).collect();
            assert_eq!(
                rows,
                [
                    "main",
                    "└─┐ one",
                    "  │ (two was closed and deleted)",
                    "  └ three  on deleted"
                ],
                "on {head}"
            );
            for name in ["one", "three"] {
                let range = tree.whole_stack(&br(name)).expect("two are open").range;
                assert_eq!(range.to_string(), "origin/main..three", "on {head}");
            }
            let three = tree.find(&br("three")).expect("listed");
            assert_eq!(three.standing.base(), Ok(&here("one")), "the next one down");
        }
    }

    #[test]
    fn what_is_under_a_branch_another_worktree_has_is_shown_and_not_the_agents() {
        let pulls = chain(OPEN, OPEN, OPEN);
        let refs = repo(&["one", "two", "three"]);
        let others = HashSet::from([br("two")]);
        let under = [
            "  main",
            "  └─┐ (one isn't one of this agent's branches)",
            "    │ (two isn't one of this agent's branches)",
            ">   └ three",
        ];
        for (head, rows) in [("one", &["  main", "> └── one"][..]), ("three", &under)] {
            let tree = BranchTree::build(Some(&br(head)), &[], &refs, &others, &pulls);
            assert_eq!(whole(&tree), rows);
            let names: Vec<_> = tree.branches().iter().map(|b| b.name.as_str()).collect();
            assert_eq!(names, [head]);
            assert_eq!(tree.whole_stack(&br(head)), Err(NoStack::Single));
            assert_eq!(tree.foldable(&at(head)), None);
        }
    }

    #[test]
    fn a_stack_goes_through_the_branch_it_is_asked_for_up_to_where_it_splits() {
        let refs = repo(&[
            "auth-login",
            "auth-types",
            "cache-key",
            "cache-store",
            "fix-timezone",
            "forecast-cache",
        ]);
        let head = br("cache-key");
        let tree = BranchTree::build(Some(&head), &[], &refs, &HashSet::new(), &split());
        for (name, range) in [
            ("cache-key", "origin/main..cache-store"),
            ("auth-types", "origin/main..auth-login"),
            ("forecast-cache", "origin/main..forecast-cache"),
        ] {
            let whole = tree.whole_stack(&br(name)).expect("a stack").range;
            assert_eq!(whole.to_string(), range, "{name}");
        }
    }

    #[test]
    fn separate_branches_are_no_stack_though_one_is_on_a_merged_one() {
        let pulls = [
            pr(1, "r1", "main", OPEN),
            pr(2, "r2", "main", PullRequestState::Merged(HeadSince::Gone)),
            pr(3, "c2", "r2", OPEN),
        ];
        let refs = repo(&["r1", "r2", "c2"]);
        let created = [br("r1"), br("r2"), br("c2")];
        let tree = BranchTree::build(Some(&br("r1")), &created, &refs, &HashSet::new(), &pulls);
        assert_eq!(
            whole(&tree),
            ["  main", "> ├── r1", "  └─┐ r2", "    └ c2  move"]
        );
        for name in ["r1", "r2", "c2"] {
            assert_eq!(tree.whole_stack(&br(name)), Err(NoStack::Single), "{name}");
        }
    }

    #[test]
    fn branches_onto_each_other_are_each_listed_once() {
        let pulls = [
            pr(1, "a", "b", OPEN),
            pr(2, "b", "a", OPEN),
            pr(3, "c", "b", OPEN),
            pr(4, "d", "gone", OPEN),
            pr(5, "gone", "d", CLOSED),
        ];
        let created = ["a", "b", "c", "d"].map(br);
        let refs = repo(&["a", "b", "c", "d"]);
        for head in ["a", "b", "c", "d"] {
            let tree = BranchTree::build(Some(&br(head)), &created, &refs, &HashSet::new(), &pulls);
            let mut names: Vec<_> = tree.branches().iter().map(|b| b.name.as_str()).collect();
            assert!(
                whole(&tree).iter().any(|row| row.contains("─┐ a")),
                "{head}: the first by name is the lowest"
            );
            names.sort_unstable();
            assert_eq!(names, ["a", "b", "c", "d"], "{head}");
        }
    }

    #[test]
    fn a_branch_moved_off_a_merged_one_isnt_said_to_be_on_top_of_it() {
        let merged = PullRequestState::Merged(HeadSince::Unmoved);
        let pulls = [pr(1, "mid", "main", merged), pr(2, "top", "mid", OPEN)];
        let listed = listed("top", &["top", "mid"], &pulls);
        let lost = listed.iter().find_map(|b| b.standing.lost());
        let said = |base: &str| lost.expect("merged").said(Some(&br(base)));
        assert_eq!(
            said("mid"),
            ["mid was merged into main. This branch is still on top of it."]
        );
        assert_eq!(
            said("main"),
            ["mid was merged into main. The pull request still goes into mid."]
        );
    }

    #[test]
    fn a_branch_in_a_round_is_never_read_against_itself() {
        let gone = PullRequestState::Merged(HeadSince::Gone);
        let pulls = [pr(1, "mid", "top", gone), pr(2, "top", "mid", OPEN)];
        let top = &listed("top", &["top"], &pulls)[0];
        assert_eq!(top.standing.base(), Ok(&origin("main")));
        let request = top.standing.lost().and_then(|lost| lost.request(&top.name));
        let asked = request.expect("has to move").text.as_str().to_string();
        assert_eq!(asked, "Move top onto main.");
    }

    /// Two stacks, a branch of its own and three finished ones.
    fn many() -> BranchTree {
        let merged = PullRequestState::Merged(HeadSince::Gone);
        let pulls = [
            pr(41, "key", "main", OPEN),
            pr(42, "store", "key", OPEN),
            pr(50, "types", "main", OPEN),
            pr(51, "login", "types", OPEN),
            pr(37, "zone", "main", OPEN),
            pr(29, "old", "main", CLOSED),
            pr(31, "retry", "main", merged),
            pr(30, "bump", "retry", merged),
        ];
        let names = [
            "key", "store", "types", "login", "zone", "old", "retry", "bump",
        ];
        BranchTree::build(
            Some(&br("store")),
            &names.map(br),
            &repo(&names),
            &HashSet::new(),
            &pulls,
        )
    }

    fn at(name: &str) -> BranchSpot {
        BranchSpot::Branch(br(name))
    }

    #[test]
    fn with_no_room_the_stack_the_cursor_goes_to_is_the_one_that_isnt_folded() {
        let list = many().list(&BranchFolds::default(), Some(&at("types")), Room::Rows(6));
        assert_eq!(
            drawn(&list),
            [
                "  main",
                "  ├─▸ key +1",
                "> ├─┐ types",
                "  │ └ login",
                "  └── zone",
                "  3 finished Closed",
            ]
        );
    }

    #[test]
    fn branches_on_one_that_isnt_the_agents_fold_into_it_and_stay_so_once_it_is() {
        let pulls = ["a", "b", "c"].map(|b| pr(1, b, "develop", OPEN));
        let mut refs = repo(&["a", "b", "c"]);
        refs.branches.on_origin.push(remote_branch("develop", "a1"));
        let mut created = ["a", "b", "c"].map(br).to_vec();
        let build = |refs: &RepoRefs, created: &[BranchName]| {
            BranchTree::build(Some(&br("a")), created, refs, &HashSet::new(), &pulls)
        };
        let tree = build(&refs, &created);
        let Some(Foldable::Stack(root)) = tree.foldable(&at("b")) else {
            panic!("a stack");
        };
        assert_eq!(root, br("develop"));
        let folds = BranchFolds {
            stacks: HashSet::from([root]),
            ..BranchFolds::default()
        };
        let folded = ["  main", "> └─▸ develop +3"];
        let list = tree.list(&folds, Some(&at("b")), Room::Any);
        assert_eq!(drawn(&list), folded);

        refs.branches.local.push(local_branch("develop", "a1"));
        created.push(br("develop"));
        let list = build(&refs, &created).list(&folds, Some(&at("b")), Room::Any);
        assert_eq!(drawn(&list), folded);
    }

    #[test]
    fn finished_branches_stay_open_while_the_cursor_is_on_one() {
        let list = many().list(&BranchFolds::default(), Some(&at("bump")), Room::Any);
        let finished = drawn(&list).split_off(6);
        let opened = ["  3 finished Open", "    retry", ">   bump", "    old"];
        assert_eq!(finished, opened);
    }

    #[test]
    fn a_cursor_on_a_branch_that_is_gone_goes_to_what_is_checked_out() {
        let list = many().list(&BranchFolds::default(), Some(&at("gone")), Room::Any);
        assert_eq!(list.selected().map(BranchRow::spot), Some(at("store")));
    }

    #[test]
    fn what_is_checked_out_stays_in_the_tree_once_it_is_merged() {
        let pulls = [pr(
            1,
            "fix",
            "main",
            PullRequestState::Merged(HeadSince::Gone),
        )];
        let tree = BranchTree::build(
            Some(&br("fix")),
            &[],
            &repo(&["fix"]),
            &HashSet::new(),
            &pulls,
        );
        assert_eq!(whole(&tree), ["  main", "> └── fix"]);
    }

    #[test]
    fn the_trunk_is_a_row_of_its_own_when_it_is_checked_out() {
        let pulls = [pr(1, "fix", "main", OPEN)];
        let refs = repo(&["fix", "main"]);
        let created = [br("fix")];
        let tree = BranchTree::build(Some(&br("main")), &created, &refs, &HashSet::new(), &pulls);
        assert_eq!(whole(&tree), ["> main", "  └── fix"]);
    }
}
