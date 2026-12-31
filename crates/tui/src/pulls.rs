//! Why a pull request has the mark it has.

use std::num::NonZeroUsize;

use agent_core::ports::{BranchPullRequest, CheckState, ChecksRollup, ReviewDecision};

use crate::model::ChecksLoad;

/// Checks are counted once they were read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Failing(Option<NonZeroUsize>),
    ChangesRequested,
    ThreadsOpen(NonZeroUsize),
    Running(Option<NonZeroUsize>),
    /// Only when none fails or runs. Skipped and neutral ones count.
    Passing(Option<NonZeroUsize>),
    Approved,
    ReviewRequired,
}

/// The mark in [3] and what [0] says both come from these. The forge's rollup
/// stands in for checks that weren't read, and for those left out of a read.
pub fn reasons(pr: &BranchPullRequest, load: Option<&ChecksLoad>) -> Vec<Reason> {
    let read = load.and_then(ChecksLoad::read);
    let rollup = pr
        .checks
        .filter(|_| read.is_none_or(|pc| pc.checks.left_out > 0));
    let checks = |state, rolled_up| {
        let count = read.map_or(0, |pc| {
            pc.checks.read.iter().filter(|c| c.state == state).count()
        });
        let count = NonZeroUsize::new(count);
        (count.is_some() || rollup == Some(rolled_up)).then_some(count)
    };
    let failing = checks(CheckState::Failing, ChecksRollup::Failing);
    let running = checks(CheckState::Pending, ChecksRollup::Pending);
    let count = NonZeroUsize::new(read.map_or(0, |pc| pc.checks.read.len()));
    let complete = count.is_some() && read.is_some_and(|pc| pc.checks.left_out == 0);
    let passes = complete || rollup == Some(ChecksRollup::Passing);
    let passing = (failing.is_none() && running.is_none() && passes).then_some(count);
    let unresolved = read.map_or(0, |pc| {
        pc.threads.read.iter().filter(|t| !t.resolved).count()
    });
    let review = |of, reason| (pr.review == Some(of)).then_some(reason);
    [
        failing.map(Reason::Failing),
        review(ReviewDecision::ChangesRequested, Reason::ChangesRequested),
        NonZeroUsize::new(unresolved).map(Reason::ThreadsOpen),
        running.map(Reason::Running),
        passing.map(Reason::Passing),
        review(ReviewDecision::Approved, Reason::Approved),
        review(ReviewDecision::ReviewRequired, Reason::ReviewRequired),
    ]
    .into_iter()
    .flatten()
    .collect()
}
