//! Agent-owned branches and `gh stack` topology for `[3] Branches`.

use std::collections::{BTreeSet, HashMap, HashSet};

use agent_core::names::BranchName;
use agent_core::ports::{BranchPullRequest, PullRequestState};

/// One branch owned by (or chained into the stack of) an agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedBranch {
    pub name: BranchName,
    pub is_head: bool,
    /// Visual stack depth (`0` for root, `1` for direct child, ...).
    pub indent: usize,
    /// Effective base ref to diff against (PR `baseRefName` when unmerged and
    /// not trunk, else `None` to fall back to origin's default branch).
    pub diff_base: Option<BranchName>,
    /// True when the branch's PR base was merged.
    pub needs_restack: bool,
}

/// One selectable row in `[3] Branches`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchRow {
    /// Combined diff across all open (unmerged) branches in a linear stack.
    Stack {
        open_count: usize,
        /// Effective base ref of the lowest unmerged branch (`origin/main` or
        /// the lowest unmerged PR's `baseRefName`).
        base: String,
        /// Tip branch of the open stack.
        tip: BranchName,
    },
    Branch(OwnedBranch),
}

/// Builds the ordered list of rows for `[3] Branches` from:
/// - `head`: the checkout's current `HEAD` branch (always included when present)
/// - `created`: branches created in this worktree (from reflogs)
/// - `local`: all local branches in the repo (for PR `baseRefName` chaining)
/// - `other_heads`: branches checked out in other worktrees of the same repo
/// - `trunk`: short name of origin's default branch (e.g. `"main"`)
/// - `repo_pulls`: all known PRs for this repo
fn is_trunk(b: &BranchName, trunk: Option<&str>) -> bool {
    trunk.map_or_else(
        || matches!(b.as_str(), "main" | "master"),
        |t| b.as_str() == t,
    )
}

pub fn build_rows(
    head: Option<&BranchName>,
    created: &[BranchName],
    local: &[BranchName],
    other_heads: &HashSet<BranchName>,
    trunk: Option<&str>,
    repo_pulls: &[BranchPullRequest],
) -> Vec<BranchRow> {
    let pr_by_branch: HashMap<&BranchName, &BranchPullRequest> =
        repo_pulls.iter().map(|p| (&p.head.branch, p)).collect();
    let local_set: HashSet<&BranchName> = local.iter().collect();

    let mut owned: BTreeSet<BranchName> = BTreeSet::new();
    if let Some(h) = head {
        owned.insert(h.clone());
    }
    for b in created {
        if !is_trunk(b, trunk) && !other_heads.contains(b) {
            owned.insert(b.clone());
        }
    }

    expand_pr_chain(
        &mut owned,
        local,
        &local_set,
        other_heads,
        trunk,
        repo_pulls,
        &pr_by_branch,
    );

    if owned.is_empty() {
        return Vec::new();
    }

    // Build parent -> children map within `owned`.
    let mut parent_of: HashMap<BranchName, BranchName> = HashMap::new();
    let mut children_of: HashMap<BranchName, Vec<BranchName>> = HashMap::new();
    for b in &owned {
        if let Some(pr) = pr_by_branch.get(b)
            && let Some(base) = &pr.base
            && base != b
            && owned.contains(base)
        {
            parent_of.insert(b.clone(), base.clone());
            children_of.entry(base.clone()).or_default().push(b.clone());
        }
    }
    for kids in children_of.values_mut() {
        kids.sort();
    }

    let mut roots: Vec<BranchName> = owned
        .iter()
        .filter(|b| !parent_of.contains_key(*b))
        .cloned()
        .collect();
    // If a cycle left no roots, seed with `head` or the first branch.
    if roots.is_empty() {
        if let Some(h) = head {
            roots.push(h.clone());
        } else if let Some(first) = owned.iter().next() {
            roots.push(first.clone());
        }
    }
    // Order roots so the tree containing `head` comes first.
    roots.sort_by(|a, b| {
        let a_has_head = head.is_some_and(|h| subtree_contains(a, h, &children_of));
        let b_has_head = head.is_some_and(|h| subtree_contains(b, h, &children_of));
        b_has_head.cmp(&a_has_head).then_with(|| a.cmp(b))
    });

    let ctx = OrderCtx {
        head,
        trunk,
        children_of: &children_of,
        pr_by_branch: &pr_by_branch,
    };
    let mut ordered: Vec<OwnedBranch> = Vec::with_capacity(owned.len());
    let mut visited: HashSet<BranchName> = HashSet::new();
    for root in &roots {
        ctx.visit(root, 0, &mut visited, &mut ordered);
    }
    for b in &owned {
        if !visited.contains(b) {
            ctx.visit(b, 0, &mut visited, &mut ordered);
        }
    }

    let mut rows = Vec::with_capacity(ordered.len() + 1);
    if let Some(stack_row) = linear_stack_row(&ordered, &parent_of, &pr_by_branch, trunk) {
        rows.push(stack_row);
    }
    rows.extend(ordered.into_iter().map(BranchRow::Branch));
    rows
}

fn expand_pr_chain(
    owned: &mut BTreeSet<BranchName>,
    local: &[BranchName],
    local_set: &HashSet<&BranchName>,
    other_heads: &HashSet<BranchName>,
    trunk: Option<&str>,
    repo_pulls: &[BranchPullRequest],
    pr_by_branch: &HashMap<&BranchName, &BranchPullRequest>,
) {
    for _ in 0..=local.len() {
        let mut added = Vec::new();
        for b in owned.iter() {
            if let Some(pr) = pr_by_branch.get(b)
                && let Some(base) = &pr.base
                && !is_trunk(base, trunk)
                && local_set.contains(base)
                && !other_heads.contains(base)
                && !owned.contains(base)
            {
                added.push(base.clone());
            }
        }
        for pr in repo_pulls {
            if pr.state.is_open()
                && let Some(base) = &pr.base
                && owned.contains(base)
                && !is_trunk(&pr.head.branch, trunk)
                && local_set.contains(&pr.head.branch)
                && !other_heads.contains(&pr.head.branch)
                && !owned.contains(&pr.head.branch)
            {
                added.push(pr.head.branch.clone());
            }
        }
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
    trunk: Option<&'a str>,
    children_of: &'a HashMap<BranchName, Vec<BranchName>>,
    pr_by_branch: &'a HashMap<&'a BranchName, &'a BranchPullRequest>,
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
        let pr = self.pr_by_branch.get(branch).copied();
        let base_merged = pr
            .and_then(|p| p.base.as_ref())
            .and_then(|base| self.pr_by_branch.get(base))
            .is_some_and(|base_pr| base_pr.state == PullRequestState::Merged);
        let diff_base = pr.and_then(|p| p.base.as_ref()).and_then(|base| {
            if base_merged || is_trunk(base, self.trunk) {
                None
            } else {
                Some(base.clone())
            }
        });
        let needs_restack = pr.is_none_or(|p| p.state.is_open()) && base_merged;
        out.push(OwnedBranch {
            name: branch.clone(),
            is_head: self.head == Some(branch),
            indent,
            diff_base,
            needs_restack,
        });
        if let Some(kids) = self.children_of.get(branch) {
            for kid in kids {
                self.visit(kid, indent + 1, visited, out);
            }
        }
    }
}

/// Returns `BranchRow::Stack` when there are at least 2 open (unmerged,
/// non-trunk) branches forming a single linear chain.
fn linear_stack_row(
    ordered: &[OwnedBranch],
    parent_of: &HashMap<BranchName, BranchName>,
    pr_by_branch: &HashMap<&BranchName, &BranchPullRequest>,
    trunk: Option<&str>,
) -> Option<BranchRow> {
    let open: Vec<&OwnedBranch> = ordered
        .iter()
        .filter(|b| {
            trunk.is_none_or(|t| b.name.as_str() != t)
                && pr_by_branch
                    .get(&b.name)
                    .is_none_or(|p| p.state != PullRequestState::Merged)
        })
        .collect();
    if open.len() < 2 {
        return None;
    }
    let linear = open
        .windows(2)
        .all(|w| parent_of.get(&w[1].name) == Some(&w[0].name));
    if !linear {
        return None;
    }
    let lowest = open.first()?;
    let tip = open.last()?.name.clone();
    let base = lowest.diff_base.as_ref().map_or_else(
        || trunk.map_or_else(|| "origin/main".to_string(), |t| format!("origin/{t}")),
        |b| b.as_str().to_string(),
    );
    Some(BranchRow::Stack {
        open_count: open.len(),
        base,
        tip,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_core::ports::{Maturity, PullRequestHead};

    fn br(name: &str) -> BranchName {
        name.parse().expect("valid branch")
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
            base: Some(br(base)),
            state,
            checks: None,
            review: None,
            title: format!("PR {number}"),
            url: format!("https://github.com/acme/api/pull/{number}"),
        }
    }

    #[test]
    fn single_branch_has_no_stack_row() {
        let head = br("feat/login");
        let rows = build_rows(
            Some(&head),
            std::slice::from_ref(&head),
            std::slice::from_ref(&head),
            &HashSet::new(),
            Some("main"),
            &[pr(
                10,
                "feat/login",
                "main",
                PullRequestState::Open(Maturity::Ready),
            )],
        );
        assert_eq!(rows.len(), 1);
        assert!(
            matches!(&rows[0], BranchRow::Branch(b) if b.name == head && b.is_head && b.diff_base.is_none())
        );
    }

    #[test]
    fn three_branch_gh_stack_chains_pr_children_and_flags_restack() {
        let base = br("feat/auth-base");
        let oauth = br("feat/oauth");
        let pkce = br("feat/pkce");
        let pulls = vec![
            pr(101, "feat/auth-base", "main", PullRequestState::Merged),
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
            &[base.clone(), oauth.clone(), pkce.clone()],
            &HashSet::new(),
            Some("main"),
            &pulls,
        );
        assert_eq!(rows.len(), 4);
        assert!(matches!(
            &rows[0],
            BranchRow::Stack { open_count: 2, base, tip } if base == "origin/main" && *tip == pkce
        ));
        assert!(
            matches!(&rows[1], BranchRow::Branch(b) if b.name == base && b.indent == 0 && !b.needs_restack && b.diff_base.is_none())
        );
        assert!(
            matches!(&rows[2], BranchRow::Branch(b) if b.name == oauth && b.indent == 1 && b.is_head && b.needs_restack && b.diff_base.is_none())
        );
        assert!(
            matches!(&rows[3], BranchRow::Branch(b) if b.name == pkce && b.indent == 2 && !b.needs_restack && b.diff_base.as_ref() == Some(&oauth))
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
            pr(2, "feat/r2", "main", PullRequestState::Merged),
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
            &[r1.clone(), r2.clone(), c2.clone()],
            &HashSet::new(),
            Some("main"),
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
            &[a.clone(), b.clone()],
            &HashSet::new(),
            Some("main"),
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
