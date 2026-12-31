//! Agent-owned branches and `gh stack` topology for `[3] Branches`.

use std::collections::{BTreeSet, HashMap, HashSet};

use agent_core::names::BranchName;
use agent_core::ports::{BranchPullRequest, HeadSince, LocalBranch, PullRequestState, Trunk};
use agent_core::revision::{BranchBase, BranchRange};

use crate::model::RepoRefs;

/// What a branch's work is read against, and what became of its parent.
/// Only [`build_rows`] makes one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Standing {
    base: Result<BranchBase, Unbased>,
    /// None once the branch's own pull request isn't open.
    merged: Option<Merged>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Merged {
    /// The branch `base` is, or would be if it was fetched.
    Kept,
    Deleted(BranchName),
}

/// The branch another is stacked on, once it was merged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergedParent<'a> {
    /// Still there, where it was then.
    Kept(&'a BranchName),
    /// Deleted, so what was stacked on it is to be restacked onto its base.
    Deleted(&'a BranchName),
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
            Fate::Closed | Fate::Merged | Fate::Deleted => Self::Finished,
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
    /// Merged, and still there with nothing pushed since.
    Merged,
    /// Merged and deleted.
    Deleted,
}

impl Fate {
    fn of(pull: Option<&BranchPullRequest>) -> Self {
        let Some(pull) = pull else {
            return Self::Live;
        };
        match pull.state {
            PullRequestState::Open(_) | PullRequestState::Merged(HeadSince::Moved) => Self::Live,
            PullRequestState::Closed => Self::Closed,
            PullRequestState::Merged(HeadSince::Unmoved) => Self::Merged,
            PullRequestState::Merged(HeadSince::Gone) => Self::Deleted,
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

    pub fn merged_parent(&self) -> Option<MergedParent<'_>> {
        match (self.merged.as_ref()?, &self.base) {
            (Merged::Deleted(parent), _) => Some(MergedParent::Deleted(parent)),
            (Merged::Kept, Ok(parent)) => Some(MergedParent::Kept(parent.branch())),
            (Merged::Kept, Err(Unbased::Unfetched(parent))) => Some(MergedParent::Kept(parent)),
            (Merged::Kept, Err(Unbased::NoBase)) => None,
        }
    }

    pub fn needs_restack(&self) -> bool {
        matches!(self.merged, Some(Merged::Deleted(_)))
    }
}

/// One branch owned by (or chained into the stack of) an agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedBranch {
    pub name: BranchName,
    pub is_head: bool,
    /// Visual stack depth (`0` for root, `1` for direct child, ...).
    pub indent: usize,
    pub standing: Standing,
}

/// One selectable row in `[3] Branches`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchRow {
    /// Combined diff across all branches with open work in a linear stack:
    /// its tip against what the lowest of them sits on.
    Stack {
        open_count: usize,
        range: BranchRange,
    },
    Branch(OwnedBranch),
}

/// What a repo's refs and pull requests say of how its branches stack.
struct Stacks<'a> {
    refs: &'a RepoRefs,
    local: HashMap<&'a BranchName, &'a LocalBranch>,
    /// By [`BranchPullRequest::local_branch`], so a fork's head is never the
    /// branch of this repo that has its name.
    pulls: HashMap<BranchName, &'a BranchPullRequest>,
}

impl<'a> Stacks<'a> {
    fn new(refs: &'a RepoRefs, pulls: &'a [BranchPullRequest]) -> Self {
        let local = refs.branches.local.iter();
        Self {
            refs,
            local: local.map(|branch| (branch.name(), branch)).collect(),
            pulls: pulls.iter().map(|p| (p.local_branch(), p)).collect(),
        }
    }

    fn is_trunk(&self, branch: &BranchName) -> bool {
        self.refs.trunk.is(branch)
    }

    fn found(&self, branch: &BranchName) -> Result<BranchBase, Unbased> {
        let local = self.local.get(branch).copied().map(BranchBase::from);
        let mut on_origin = self.refs.branches.on_origin.iter();
        local
            .or_else(|| on_origin.find(|b| b.name() == branch).map(BranchBase::from))
            .ok_or_else(|| Unbased::Unfetched(branch.clone()))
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

    /// The trunk, which a pull request calls `named`. Origin's copy of it
    /// when that is known.
    fn trunk(&self, named: Option<&BranchName>) -> Result<BranchBase, Unbased> {
        match &self.refs.trunk {
            Trunk::OnOrigin(default) => Ok(default.into()),
            Trunk::Assumed => self.found(named.ok_or(Unbased::NoBase)?),
        }
    }

    fn standing(&self, branch: &BranchName) -> Standing {
        let Some(parent) = self.parent(branch) else {
            return Standing {
                base: self.trunk(self.onto(branch)),
                merged: None,
            };
        };
        let (base, merged) = match self.fate(parent) {
            Fate::Live | Fate::Closed => (self.found(parent), None),
            Fate::Merged => (self.found(parent), Some(Merged::Kept)),
            Fate::Deleted => (
                self.under_deleted(parent),
                Some(Merged::Deleted(parent.clone())),
            ),
        };
        let open = self.pulls.get(branch).is_some_and(|pr| pr.state.is_open());
        Standing {
            base,
            merged: merged.filter(|_| open),
        }
    }

    /// The first branch under `branch` that wasn't closed.
    fn under_closed(&self, branch: &BranchName) -> Option<&'a BranchName> {
        std::iter::successors(self.parent(branch), |b| self.parent(b))
            // Closed ones can be onto each other in a round.
            .take(self.pulls.len())
            .find(|b| self.fate(b) != Fate::Closed)
    }

    /// What `deleted` and any deleted branches under it were merged into.
    fn under_deleted(&self, deleted: &'a BranchName) -> Result<BranchBase, Unbased> {
        let mut seen = HashSet::from([deleted]);
        let mut lowest = deleted;
        while let Some(next) = self.parent(lowest) {
            if !seen.insert(next) {
                return self.trunk(None);
            }
            match self.fate(next) {
                Fate::Deleted => lowest = next,
                Fate::Live | Fate::Closed | Fate::Merged => return self.found(next),
            }
        }
        self.trunk(self.onto(lowest))
    }
}

/// Builds the ordered list of rows for `[3] Branches` from:
/// - `head`: the checkout's current `HEAD` branch (always included when present)
/// - `created`: branches created in this worktree (from reflogs)
/// - `refs`: the repo's branches (for PR `baseRefName` chaining) and its trunk
/// - `other_heads`: branches checked out in other worktrees of the same repo
/// - `repo_pulls`: all known PRs for this repo
pub fn build_rows(
    head: Option<&BranchName>,
    created: &[BranchName],
    refs: &RepoRefs,
    other_heads: &HashSet<BranchName>,
    repo_pulls: &[BranchPullRequest],
) -> Vec<BranchRow> {
    let stacks = Stacks::new(refs, repo_pulls);

    let mut owned: BTreeSet<BranchName> = head.into_iter().cloned().collect();
    owned.extend(
        created
            .iter()
            .filter(|b| !stacks.is_trunk(b) && !other_heads.contains(*b))
            .cloned(),
    );
    expand_pr_chain(&mut owned, &stacks, other_heads);

    if owned.is_empty() {
        return Vec::new();
    }

    let mut children_of: HashMap<BranchName, Vec<BranchName>> = HashMap::new();
    let mut roots: Vec<BranchName> = Vec::new();
    for b in &owned {
        match stacks.parent(b).filter(|parent| owned.contains(*parent)) {
            Some(parent) => children_of
                .entry(parent.clone())
                .or_default()
                .push(b.clone()),
            None => roots.push(b.clone()),
        }
    }
    // If a cycle left no roots, seed with `head` or the first branch.
    if roots.is_empty() {
        roots.extend(head.or(owned.first()).cloned());
    }
    // Order roots so the tree containing `head` comes first.
    roots.sort_by(|a, b| {
        let a_has_head = head.is_some_and(|h| subtree_contains(a, h, &children_of));
        let b_has_head = head.is_some_and(|h| subtree_contains(b, h, &children_of));
        b_has_head.cmp(&a_has_head).then_with(|| a.cmp(b))
    });

    let ctx = OrderCtx {
        head,
        stacks: &stacks,
        children_of: &children_of,
    };
    let mut ordered: Vec<OwnedBranch> = Vec::with_capacity(owned.len());
    let mut visited: HashSet<BranchName> = HashSet::new();
    for root in roots.iter().chain(&owned) {
        ctx.visit(root, 0, &mut visited, &mut ordered);
    }

    let mut rows = Vec::with_capacity(ordered.len() + 1);
    rows.extend(linear_stack_row(&ordered, &stacks));
    rows.extend(ordered.into_iter().map(BranchRow::Branch));
    rows
}

/// Adds the local branches `owned` is stacked on and those with an open pull
/// request stacked on it, but for the ones another worktree has.
fn expand_pr_chain(
    owned: &mut BTreeSet<BranchName>,
    stacks: &Stacks<'_>,
    other_heads: &HashSet<BranchName>,
) {
    loop {
        let parents = owned.iter().filter_map(|b| stacks.parent(b));
        let children = stacks.pulls.iter().filter_map(|(child, pr)| {
            let on_owned = stacks.parent(child).is_some_and(|p| owned.contains(p));
            (pr.state.is_open() && on_owned).then_some(child)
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

fn subtree_contains(
    root: &BranchName,
    target: &BranchName,
    children_of: &HashMap<BranchName, Vec<BranchName>>,
) -> bool {
    let mut stack = vec![root];
    let mut seen = HashSet::new();
    while let Some(cur) = stack.pop() {
        if !seen.insert(cur) {
            continue;
        }
        if cur == target {
            return true;
        }
        if let Some(kids) = children_of.get(cur) {
            stack.extend(kids.iter());
        }
    }
    false
}

struct OrderCtx<'a> {
    head: Option<&'a BranchName>,
    stacks: &'a Stacks<'a>,
    children_of: &'a HashMap<BranchName, Vec<BranchName>>,
}

impl OrderCtx<'_> {
    fn visit(
        &self,
        branch: &BranchName,
        indent: usize,
        visited: &mut HashSet<BranchName>,
        out: &mut Vec<OwnedBranch>,
    ) {
        if !visited.insert(branch.clone()) {
            return;
        }
        out.push(OwnedBranch {
            name: branch.clone(),
            is_head: self.head == Some(branch),
            indent,
            standing: self.stacks.standing(branch),
        });
        for kid in self.children_of.get(branch).into_iter().flatten() {
            self.visit(kid, indent + 1, visited, out);
        }
    }
}

/// Returns `BranchRow::Stack` when there are at least 2 branches with open
/// work, the trunk aside, forming a single linear chain. Closed ones may be
/// between them.
fn linear_stack_row(ordered: &[OwnedBranch], stacks: &Stacks<'_>) -> Option<BranchRow> {
    let open: Vec<&OwnedBranch> = ordered
        .iter()
        .filter(|b| !stacks.is_trunk(&b.name) && stacks.fate(&b.name) == Fate::Live)
        .collect();
    let [lowest, .., tip] = open.as_slice() else {
        return None;
    };
    let linear = open
        .windows(2)
        .all(|w| stacks.under_closed(&w[1].name) == Some(&w[0].name));
    if !linear {
        return None;
    }
    Some(BranchRow::Stack {
        open_count: open.len(),
        range: BranchRange {
            base: lowest.standing.base.clone().ok()?,
            head: tip.name.clone(),
        },
    })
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
            merged: None,
        }
    }

    fn unbased(why: Unbased) -> Standing {
        Standing {
            base: Err(why),
            merged: None,
        }
    }

    fn kept(base: BranchBase) -> Standing {
        Standing {
            base: Ok(base),
            merged: Some(Merged::Kept),
        }
    }

    fn deleted(parent: &str, onto: BranchBase) -> Standing {
        Standing {
            base: Ok(onto),
            merged: Some(Merged::Deleted(br(parent))),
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

    /// The branches listed for `head`, with every branch of `local` in the
    /// repo and `origin/main` its default branch.
    fn listed(head: &str, local: &[&str], pulls: &[BranchPullRequest]) -> Vec<OwnedBranch> {
        listed_in(&repo(local), head, pulls)
    }

    fn listed_in(refs: &RepoRefs, head: &str, pulls: &[BranchPullRequest]) -> Vec<OwnedBranch> {
        build_rows(Some(&br(head)), &[], refs, &HashSet::new(), pulls)
            .into_iter()
            .filter_map(|row| match row {
                BranchRow::Branch(b) => Some(b),
                BranchRow::Stack { .. } => None,
            })
            .collect()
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
        }
    }

    #[test]
    fn single_branch_has_no_stack_row() {
        let head = br("feat/login");
        let rows = build_rows(
            Some(&head),
            std::slice::from_ref(&head),
            &locals(&[&head]),
            &HashSet::new(),
            &[pr(
                10,
                "feat/login",
                "main",
                PullRequestState::Open(Maturity::Ready),
            )],
        );
        assert_eq!(rows.len(), 1);
        assert!(
            matches!(&rows[0], BranchRow::Branch(b) if b.name == head && b.is_head && b.standing == on(origin("main")))
        );
    }

    #[test]
    fn three_branch_gh_stack_chains_pr_children_and_flags_restack() {
        let base = br("feat/auth-base");
        let oauth = br("feat/oauth");
        let pkce = br("feat/pkce");
        let pulls = vec![
            pr(
                101,
                "feat/auth-base",
                "main",
                PullRequestState::Merged(HeadSince::Gone),
            ),
            pr(
                102,
                "feat/oauth",
                "feat/auth-base",
                PullRequestState::Open(Maturity::Ready),
            ),
            pr(
                103,
                "feat/pkce",
                "feat/oauth",
                PullRequestState::Open(Maturity::Draft),
            ),
        ];
        // Even if only `oauth` is HEAD and `created` is empty, PR chaining discovers `base` and `pkce`.
        let rows = build_rows(
            Some(&oauth),
            &[],
            &locals(&[&base, &oauth, &pkce]),
            &HashSet::new(),
            &pulls,
        );
        assert_eq!(rows.len(), 4);
        let on_main = origin("main");
        assert_eq!(
            rows[0],
            BranchRow::Stack {
                open_count: 2,
                range: BranchRange {
                    base: on_main.clone(),
                    head: pkce.clone()
                }
            }
        );
        let expected = [
            (&base, 0, on(origin("main"))),
            (&oauth, 1, deleted("feat/auth-base", on_main)),
            (&pkce, 2, on(here("feat/oauth"))),
        ];
        for (row, (name, indent, standing)) in rows[1..].iter().zip(expected) {
            assert_eq!(
                *row,
                BranchRow::Branch(OwnedBranch {
                    name: name.clone(),
                    is_head: *name == oauth,
                    indent,
                    standing
                })
            );
        }
    }

    #[test]
    fn a_base_with_no_local_branch_is_the_one_on_origin_once_it_is_fetched() {
        let pulls = [pr(1, "child", "parent", OPEN)];
        let mut refs = repo(&["child"]);
        let before = listed_in(&refs, "child", &pulls);
        assert_eq!(
            before[0].standing,
            unbased(Unbased::Unfetched(br("parent")))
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
            let rows = build_rows(Some(&br("two")), &[], &refs, &HashSet::new(), &pulls);
            assert_eq!(
                rows[0],
                BranchRow::Stack {
                    open_count: 2,
                    range: BranchRange {
                        base: on_trunk,
                        head: br("two")
                    }
                }
            );
        }
    }

    #[test]
    fn only_a_parent_that_was_deleted_once_merged_asks_for_a_restack() {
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
        let restack = deleted("develop", origin("main"));
        for (refs, base) in [
            (fetched, origin("develop")),
            (repo(&["fix", "develop"]), local.clone()),
            (moved, local),
        ] {
            for (since, standing) in [
                (HeadSince::Gone, restack.clone()),
                (HeadSince::Unmoved, kept(base.clone())),
                (HeadSince::Moved, on(base.clone())),
            ] {
                let listed = listed_in(&refs, "fix", &[develop(since), fix.clone()]);
                let fix = listed.into_iter().find(|b| b.is_head).expect("listed");
                assert_eq!(fix.standing, standing, "{since:?} on {base}");
            }
        }
        let gone = listed("fix", &["fix"], &[develop(HeadSince::Gone), fix]);
        assert_eq!(gone[0].standing, restack, "with no copy of it left");
    }

    #[test]
    fn a_restack_goes_no_further_than_a_merged_branch_that_is_still_there() {
        let merged = PullRequestState::Merged;
        for since in [HeadSince::Unmoved, HeadSince::Moved] {
            let pulls = [
                pr(3, "top", "mid", OPEN),
                pr(2, "mid", "develop", merged(HeadSince::Gone)),
                pr(1, "develop", "main", merged(since)),
            ];
            let listed = listed("top", &["top", "develop"], &pulls);
            assert_eq!(
                listed[0].standing,
                deleted("mid", here("develop")),
                "{since:?}"
            );
        }
    }

    #[test]
    fn a_merged_parent_is_said_whether_or_not_what_is_left_to_read_against_is_fetched() {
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
                    merged: Some(Merged::Deleted(br("mid"))),
                },
            ),
            (
                HeadSince::Unmoved,
                Standing {
                    base: Err(Unbased::Unfetched(br("mid"))),
                    merged: Some(Merged::Kept),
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

    #[test]
    fn a_branch_whose_pull_request_was_closed_is_no_open_work() {
        let pulls = [
            pr(1, "one", "main", OPEN),
            pr(2, "two", "one", PullRequestState::Closed),
        ];
        let refs = repo(&["one", "two"]);
        let rows = build_rows(Some(&br("two")), &[], &refs, &HashSet::new(), &pulls);
        assert!(matches!(
            rows[..],
            [BranchRow::Branch(_), BranchRow::Branch(_)]
        ));
    }

    /// How many open branches the stack of `one`, `two` and `three` says it
    /// has, and its range.
    fn stack(pulls: &[BranchPullRequest]) -> Option<(usize, String)> {
        let refs = repo(&["one", "two", "three"]);
        let rows = build_rows(
            Some(&br("one")),
            &[br("three")],
            &refs,
            &HashSet::new(),
            pulls,
        );
        rows.into_iter().find_map(|row| match row {
            BranchRow::Stack { open_count, range } => Some((open_count, range.to_string())),
            BranchRow::Branch(_) => None,
        })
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
    fn a_closed_branch_in_the_middle_of_a_stack_keeps_it_and_isnt_counted() {
        let pulls = chain(OPEN, PullRequestState::Closed, OPEN);
        assert_eq!(stack(&pulls), Some((2, "origin/main..three".into())));
    }

    #[test]
    fn a_closed_tip_is_left_out_of_its_stack() {
        let pulls = chain(OPEN, OPEN, PullRequestState::Closed);
        assert_eq!(stack(&pulls), Some((2, "origin/main..two".into())));
    }

    #[test]
    fn a_stack_on_a_closed_branch_is_read_against_it() {
        let pulls = chain(PullRequestState::Closed, OPEN, OPEN);
        assert_eq!(stack(&pulls), Some((2, "one..three".into())));
    }

    #[test]
    fn a_closed_branch_beside_a_stack_is_no_part_of_it() {
        for (closed, open) in [("two", "three"), ("three", "two")] {
            let pulls = [
                pr(1, "one", "main", OPEN),
                pr(2, closed, "one", PullRequestState::Closed),
                pr(3, open, "one", OPEN),
            ];
            let range = format!("origin/main..{open}");
            assert_eq!(stack(&pulls), Some((2, range)), "{closed} closed");
        }
    }

    #[test]
    fn closed_branches_onto_each_other_are_under_no_stack() {
        let pulls = [
            pr(1, "one", "two", PullRequestState::Closed),
            pr(2, "two", "one", PullRequestState::Closed),
            pr(3, "three", "two", OPEN),
            pr(4, "four", "main", OPEN),
        ];
        let refs = repo(&["one", "two", "three", "four"]);
        let rows = build_rows(
            Some(&br("three")),
            &[br("four")],
            &refs,
            &HashSet::new(),
            &pulls,
        );
        assert!(
            !rows
                .iter()
                .any(|row| matches!(row, BranchRow::Stack { .. }))
        );
    }

    #[test]
    fn a_long_lived_branch_that_was_merged_and_moved_on_is_open_work() {
        let moved = PullRequestState::Merged(HeadSince::Moved);
        let pulls = [
            pr(1, "develop", "main", moved),
            pr(2, "fix", "develop", OPEN),
        ];
        let refs = repo(&["develop", "fix"]);
        let rows = build_rows(Some(&br("fix")), &[], &refs, &HashSet::new(), &pulls);
        assert!(matches!(rows[0], BranchRow::Stack { open_count: 2, .. }));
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
    fn a_landed_branch_restacks_onto_where_its_parent_was_merged() {
        let merged = PullRequestState::Merged(HeadSince::Gone);
        let onto = |pulls: &[BranchPullRequest]| {
            let listed = listed("top", &["low", "mid", "top"], pulls);
            let top = listed.into_iter().find(|b| b.is_head).expect("listed");
            match (top.standing.merged_parent(), top.standing.base()) {
                (Some(MergedParent::Deleted(parent)), Ok(onto)) => {
                    (parent.to_string(), onto.to_string())
                }
                other => panic!("{other:?}"),
            }
        };
        let top = pr(3, "top", "mid", OPEN);
        let mid = pr(2, "mid", "low", merged);
        let low = |state| pr(1, "low", "main", state);
        let into = |base: &str| ("mid".to_string(), base.to_string());
        assert_eq!(onto(&[top.clone(), mid.clone(), low(OPEN)]), into("low"));
        assert_eq!(onto(&[top.clone(), mid, low(merged)]), into("origin/main"));
        let round = [
            top,
            pr(2, "mid", "low", merged),
            pr(1, "low", "mid", merged),
        ];
        assert_eq!(onto(&round), into("origin/main"));
    }

    #[test]
    fn a_branch_with_no_default_branch_and_no_pull_request_has_no_base() {
        let (one, two) = (br("one"), br("two"));
        let mut refs = locals(&[&one, &two]);
        refs.trunk = Trunk::Assumed;
        let rows = build_rows(
            Some(&one),
            std::slice::from_ref(&two),
            &refs,
            &HashSet::new(),
            &[],
        );
        let standing = |row: &BranchRow| match row {
            BranchRow::Branch(b) => b.standing.clone(),
            BranchRow::Stack { .. } => panic!("no stack"),
        };
        assert_eq!(
            rows.iter().map(standing).collect::<Vec<_>>(),
            [unbased(Unbased::NoBase), unbased(Unbased::NoBase)]
        );
    }

    #[test]
    fn sibling_subtrees_and_separate_roots_do_not_produce_stack_row() {
        let r1 = br("feat/r1");
        let r2 = br("feat/r2");
        let c2 = br("feat/c2");
        let pulls = vec![
            pr(
                1,
                "feat/r1",
                "main",
                PullRequestState::Open(Maturity::Ready),
            ),
            pr(
                2,
                "feat/r2",
                "main",
                PullRequestState::Merged(HeadSince::Gone),
            ),
            pr(
                3,
                "feat/c2",
                "feat/r2",
                PullRequestState::Open(Maturity::Ready),
            ),
        ];
        let rows = build_rows(
            Some(&r1),
            &[r1.clone(), r2.clone(), c2.clone()],
            &locals(&[&r1, &r2, &c2]),
            &HashSet::new(),
            &pulls,
        );
        assert!(
            !rows.iter().any(|r| matches!(r, BranchRow::Stack { .. })),
            "r1 (indent 0) and c2 (indent 1 under merged r2) are not parent-child"
        );
    }

    #[test]
    fn cycle_in_pr_bases_terminates() {
        let a = br("feat/a");
        let b = br("feat/b");
        let pulls = vec![
            pr(
                1,
                "feat/a",
                "feat/b",
                PullRequestState::Open(Maturity::Ready),
            ),
            pr(
                2,
                "feat/b",
                "feat/a",
                PullRequestState::Open(Maturity::Ready),
            ),
        ];
        let rows = build_rows(
            Some(&a),
            &[a.clone(), b.clone()],
            &locals(&[&a, &b]),
            &HashSet::new(),
            &pulls,
        );
        assert!(
            rows.iter()
                .any(|r| matches!(r, BranchRow::Branch(x) if x.name == a))
        );
        assert!(
            rows.iter()
                .any(|r| matches!(r, BranchRow::Branch(x) if x.name == b))
        );
    }
}
