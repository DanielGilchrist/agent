//! Why a pull request has the mark it has.

use std::num::NonZeroUsize;

use agent_core::pulls::{BranchPullRequest, CheckState, Checks, ChecksRollup, ReviewDecision};

use crate::pull_checks::{ChecksLoad, ListedAs};

/// Checks are counted once they were read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Failing(Option<NonZeroUsize>),
    ChangesRequested,
    ThreadsOpen(NonZeroUsize),
    Running(Option<NonZeroUsize>),
    /// Only when none fails or runs. Skipped and neutral ones count.
    Passing(Option<NonZeroUsize>),
    /// The user may not read them.
    ChecksForbidden,
    Approved,
    ReviewRequired,
}

/// The mark in [3] and what [0] says both come from these. The forge's rollup
/// stands in for checks that weren't or can't be read, that are out of date, and
/// that were left out of a read.
pub fn reasons(pr: &BranchPullRequest, load: Option<&ChecksLoad>) -> Vec<Reason> {
    let read = load.and_then(|load| load.read_for(&ListedAs::of(pr)));
    let complete = matches!(
        read.map(|pc| &pc.checks),
        Some(Checks::Listed { left_out: 0, .. })
    );
    let rollup = pr.checks.filter(|_| !complete);
    let listed = read.map_or(&[][..], |pc| pc.checks.read());
    let checks = |state, rolled_up| {
        let count = listed.iter().filter(|c| c.state == state).count();
        let count = NonZeroUsize::new(count);
        (count.is_some() || rollup == Some(rolled_up)).then_some(count)
    };
    let failing = checks(CheckState::Failing, ChecksRollup::Failing);
    let running = checks(CheckState::Pending, ChecksRollup::Pending);
    let count = NonZeroUsize::new(listed.len());
    let passes = (complete && count.is_some()) || rollup == Some(ChecksRollup::Passing);
    let passing = (failing.is_none() && running.is_none() && passes).then_some(count);
    let forbidden = match read.map(|pc| &pc.checks) {
        Some(checks) => *checks == Checks::Forbidden,
        None => pr.checks == Some(ChecksRollup::Forbidden),
    };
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
        forbidden.then_some(Reason::ChecksForbidden),
        review(ReviewDecision::Approved, Reason::Approved),
        review(ReviewDecision::ReviewRequired, Reason::ReviewRequired),
    ]
    .into_iter()
    .flatten()
    .collect()
}
