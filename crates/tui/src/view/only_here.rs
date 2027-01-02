//! What of a branch is on this machine alone: one mark on its row in [3], and
//! the words for it in [0].

use std::num::NonZeroUsize;

use agent_core::branches::Unpushed;
use agent_core::changes::WorktreeFacts;
use agent_core::model::Entry;
use agent_core::paths::RepoRoot;
use ratatui::text::{Line, Span};

use super::warning;
use crate::branches::{OwnedBranch, Work};
use crate::model::Model;
use agent_core::contents::plural;

const MARK: &str = "↑";

#[derive(Clone, Copy)]
pub(super) struct OnlyHere {
    unpushed: Option<Unpushed>,
    uncommitted: Option<NonZeroUsize>,
}

impl OnlyHere {
    pub fn of(
        m: &Model,
        root: Option<&RepoRoot>,
        entry: &Entry,
        branch: &OwnedBranch,
    ) -> Option<Self> {
        let unpushed = root.and_then(|root| {
            let unpushed = *m.repo_refs(root)?.branches().unpushed.get(&branch.name)?;
            // Its pull request shows it was pushed, to a remote that wasn't
            // fetched.
            let elsewhere = m.pulls.for_branch(root, &branch.name).is_some();
            (unpushed != Unpushed::Never || !elsewhere).then_some(unpushed)
        });
        let facts = m.facts(entry.name()).filter(|_| branch.is_head);
        let of = Self {
            unpushed: unpushed.filter(|_| branch.work == Work::Open),
            uncommitted: facts.map(WorktreeFacts::dirty).and_then(NonZeroUsize::new),
        };
        (of.unpushed.is_some() || of.uncommitted.is_some()).then_some(of)
    }

    pub fn mark() -> Span<'static> {
        Span::styled(MARK, warning())
    }

    pub fn words(self) -> String {
        let uncommitted = self
            .uncommitted
            .map(|n| plural(n, "uncommitted file", "uncommitted files"));
        let said: Vec<_> = self
            .unpushed
            .map(unpushed)
            .into_iter()
            .chain(uncommitted)
            .collect();
        said.join(", ")
    }

    pub fn row(self) -> Line<'static> {
        let words = Span::raw(format!(" {}", self.words()));
        Line::from(vec![Span::raw(" "), Self::mark(), words])
    }
}

pub(super) fn unpushed(unpushed: Unpushed) -> String {
    match unpushed {
        Unpushed::Never => "never pushed".to_string(),
        Unpushed::Commits(n) => format!("{n} unpushed"),
    }
}
