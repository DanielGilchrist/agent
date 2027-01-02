//! Deletes a repo's local branches, never ones on a remote.

use std::num::NonZeroUsize;

use super::{Result, Services};
use crate::paths::RepoRoot;
use crate::ports::{Backing, LocalBranch};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Selected {
    Yes,
    No,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stake {
    Work,
    Nothing,
}

#[derive(Debug)]
pub struct Row {
    pub branch: LocalBranch,
    pub backing: Backing,
    pub selected: Selected,
}

/// At least one branch. Only [`list_branches`] makes one.
#[derive(Debug)]
pub struct BranchChoices {
    repo: RepoRoot,
    branches: Vec<Row>,
}

impl BranchChoices {
    pub fn rows(&self) -> &[Row] {
        &self.branches
    }

    fn chosen(&self) -> impl Iterator<Item = &Row> {
        self.branches.iter().filter(|r| r.selected == Selected::Yes)
    }

    pub fn selected(&self) -> Option<NonZeroUsize> {
        NonZeroUsize::new(self.chosen().count())
    }

    pub fn at_stake(&self) -> Stake {
        let only_here = |row: &Row| match row.backing {
            Backing::NeverPushed | Backing::Unpushed(_) => true,
            Backing::RemoteGone | Backing::Merged | Backing::New | Backing::Pushed => false,
        };
        if self.chosen().any(only_here) {
            Stake::Work
        } else {
            Stake::Nothing
        }
    }

    pub fn are_all_selected(&self) -> bool {
        self.branches
            .iter()
            .all(|row| row.selected == Selected::Yes)
    }

    pub fn toggle(&mut self, at: usize) {
        if let Some(row) = self.branches.get_mut(at) {
            row.selected = match row.selected {
                Selected::Yes => Selected::No,
                Selected::No => Selected::Yes,
            };
        }
    }

    pub fn toggle_all(&mut self) {
        let to = if self.are_all_selected() {
            Selected::No
        } else {
            Selected::Yes
        };
        for row in &mut self.branches {
            row.selected = to;
        }
    }
}

#[derive(Debug)]
pub struct ListedBranches {
    /// `None` when there is none to delete.
    pub choices: Option<BranchChoices>,
    /// Why origin couldn't be asked what it deleted.
    pub warning: Option<String>,
}

pub fn list_branches(svc: Services<'_>, repo: RepoRoot) -> Result<ListedBranches> {
    let pruned = svc.vcs.prune(&repo);
    let warning = pruned.err().map(|e| format!("couldn't ask origin: {e}"));
    let rows = svc.vcs.deletable(&repo)?.into_iter();
    let mut branches: Vec<_> = rows
        .map(|(branch, backing)| Row {
            branch,
            backing,
            selected: match backing {
                Backing::RemoteGone | Backing::Merged => Selected::Yes,
                Backing::New | Backing::NeverPushed | Backing::Unpushed(_) | Backing::Pushed => {
                    Selected::No
                }
            },
        })
        .collect();
    branches.sort_by_key(|row| match row.backing {
        Backing::RemoteGone => 0,
        Backing::Merged => 1,
        Backing::New | Backing::NeverPushed | Backing::Unpushed(_) | Backing::Pushed => 2,
    });
    let choices = (!branches.is_empty()).then_some(BranchChoices { repo, branches });
    Ok(ListedBranches { choices, warning })
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeletedBranches {
    pub count: Option<NonZeroUsize>,
    /// Why selected ones were kept.
    pub warnings: Vec<String>,
}

/// One that changed since it was listed is kept.
pub fn delete_selected(svc: Services<'_>, agreed: BranchChoices) -> DeletedBranches {
    let mut deleted = DeletedBranches::default();
    if agreed.selected().is_none() {
        return deleted;
    }
    let BranchChoices { repo, branches } = agreed;
    let now = match svc.vcs.deletable(&repo) {
        Ok(now) => now,
        Err(e) => {
            deleted.warnings.push(format!("kept the branches: {e}"));
            return deleted;
        }
    };
    let mut count = 0;
    for row in branches.into_iter().filter(|r| r.selected == Selected::Yes) {
        let name = row.branch.name().clone();
        let listed = (row.branch, row.backing);
        if !now.contains(&listed) {
            deleted.warnings.push(format!("kept {name}, changed since"));
            continue;
        }
        match svc.vcs.delete_branch(&repo, listed.0) {
            Ok(()) => count += 1,
            Err(e) => deleted.warnings.push(format!("kept {name}: {e}")),
        }
    }
    deleted.count = NonZeroUsize::new(count);
    deleted
}
