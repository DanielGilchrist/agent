use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::time::{Duration, Instant};

use agent_core::names::PullRequest;
use agent_core::pulls::{BranchPullRequest, CheckState, ChecksRollup, PullChecks};
use agent_core::revision::CommitSha;

use crate::model::Receipt;
use crate::track::{Ask, Reread};

/// A thread is resolved or a check run again without the listing changing.
pub const TTL: Duration = Duration::from_mins(2);
pub const PENDING_TTL: Duration = Duration::from_secs(30);
pub const ERROR_TTL: Duration = Duration::from_secs(15);
/// Pull requests whose checks are asked for at a time. The rest aren't until
/// one is answered, so what the cursor left never waits before what it is on.
pub const AT_ONCE: NonZeroUsize = NonZeroUsize::MIN.saturating_add(1);

/// A pull request's checks and review threads.
pub type ChecksLoad = Reread<PullChecks, ListedAs, String>;

/// What a pull request was listed with when its checks were asked for. They are
/// out of date once it is listed with something else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedAs {
    head: CommitSha,
    rollup: Option<ChecksRollup>,
}

impl ListedAs {
    pub fn of(pull: &BranchPullRequest) -> Self {
        Self {
            head: pull.head_sha.clone(),
            rollup: pull.checks,
        }
    }
}

impl Ask for ListedAs {}

#[derive(Debug, Default)]
pub struct PullChecksReads(HashMap<PullRequest, ChecksLoad>);

impl PullChecksReads {
    pub fn get(&self, pr: &PullRequest) -> Option<&ChecksLoad> {
        self.0.get(pr)
    }

    #[cfg(test)]
    pub fn insert(&mut self, pr: PullRequest, load: ChecksLoad) {
        self.0.insert(pr, load);
    }

    pub fn retain(&mut self, keep: impl Fn(&PullRequest) -> bool) {
        self.0.retain(|pr, _| keep(pr));
    }

    /// Those of `shown` to ask for at `now`, the longest unread first, which are
    /// then taken as asked for.
    #[must_use]
    pub fn due(
        &mut self,
        mut shown: Vec<(PullRequest, ListedAs)>,
        now: Instant,
    ) -> Vec<(PullRequest, ListedAs)> {
        shown.retain(|(pr, listed)| self.needs(pr, listed, now));
        shown.sort_by_key(|(pr, _)| self.get(pr).and_then(ChecksLoad::at));
        let asking = |load: &&ChecksLoad| matches!(load, ChecksLoad::Asking { .. });
        let asking = self.0.values().filter(asking).count();
        shown.truncate(AT_ONCE.get().saturating_sub(asking));
        for (pr, listed) in &shown {
            let load = ChecksLoad::asking(self.0.remove(pr), listed.clone());
            self.0.insert(pr.clone(), load);
        }
        shown
    }

    fn needs(&self, pr: &PullRequest, listed: &ListedAs, now: Instant) -> bool {
        let Some(load) = self.get(pr) else {
            return true;
        };
        let (at, lasts) = match load {
            ChecksLoad::Asking { .. } => return false,
            ChecksLoad::Failed { at, .. } => (at, ERROR_TTL),
            ChecksLoad::Read { at, found, .. } if found.threads.failure().is_some() => {
                (at, ERROR_TTL)
            }
            ChecksLoad::Read { at, found, .. } if has_pending(found) => (at, PENDING_TTL),
            ChecksLoad::Read { at, .. } => (at, TTL),
        };
        load.ask() != listed || now.saturating_duration_since(*at) >= lasts
    }

    /// An answer that isn't to the last ask is dropped.
    pub fn answer(
        &mut self,
        pr: &PullRequest,
        listed: ListedAs,
        at: Instant,
        result: Result<PullChecks, String>,
    ) -> Receipt {
        if !matches!(self.get(pr), Some(ChecksLoad::Asking { ask, .. }) if *ask == listed) {
            return Receipt::Stale;
        }
        ChecksLoad::answer(&mut self.0, pr.clone(), listed, at, result);
        Receipt::Awaited
    }

    /// `found` were listed again. The rollup can be the same once running checks
    /// finish, so those are dropped, but for the ones `on_screen`, which are
    /// read again.
    pub fn listed<'a>(
        &mut self,
        found: impl Iterator<Item = &'a PullRequest>,
        on_screen: &[(PullRequest, ListedAs)],
    ) {
        for pr in found.filter(|pr| !on_screen.iter().any(|(shown, _)| shown == *pr)) {
            if matches!(self.get(pr), Some(ChecksLoad::Read { found, .. }) if has_pending(found)) {
                self.0.remove(pr);
            }
        }
    }
}

fn has_pending(pc: &PullChecks) -> bool {
    let mut checks = pc.checks.read().iter();
    checks.any(|c| c.state == CheckState::Pending)
}
