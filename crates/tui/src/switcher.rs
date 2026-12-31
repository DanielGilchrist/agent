//! The switcher: what an agent is found by, the pull requests of the agents'
//! branches it is found through, and what a pasted pull request link
//! resolves to.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_core::model::{Called, Entry, EntryKind, Repo};
use agent_core::names::{BranchName, Checkout, PullRequest, SessionName, Title};
use agent_core::paths::RepoRoot;
use agent_core::ports::{BranchPullRequest, Unlisted};

use crate::cause::Cause;
use crate::model::{Enter, HeadLookup, Model, Query, fuzzy_match};

/// How old a repo's pull requests may be before opening the switcher asks
/// for them again.
pub const PULLS_STALE_ON_OPEN: Duration = Duration::from_mins(2);
/// How often a repo's pull requests are asked for while the switcher is shut.
pub const PULLS_REFRESH: Duration = Duration::from_mins(5);

/// What an agent can be found by. A field is added here and in the matches
/// below, which the compiler keeps complete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchField {
    Name,
    /// What an agent with no repo is called.
    Title,
    /// What was typed to start it, where its title is another.
    Typed,
    Repo,
    Branch,
    /// The number of the pull request from its branch, `#` optional.
    Number,
    PullTitle,
    /// Also how a pasted link to the pull request matches.
    Url,
}

/// Better matches list first. Within a rank the switcher's order holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Rank {
    Identity,
    Work,
    Detail,
}

/// How a field's text is compared with the query.
enum Matcher {
    /// The query's characters in order, ignoring case.
    Fuzzy,
    /// The query's digits start the number.
    Number,
    /// The query appears whole, ignoring case. Long text holds almost any
    /// short query as a subsequence, so fuzzy would match nearly everything.
    Contains,
}

impl SearchField {
    const ALL: [Self; 8] = [
        Self::Name,
        Self::Title,
        Self::Typed,
        Self::Repo,
        Self::Branch,
        Self::Number,
        Self::PullTitle,
        Self::Url,
    ];

    fn rank(self) -> Rank {
        match self {
            Self::Name | Self::Title | Self::Repo => Rank::Identity,
            Self::Typed | Self::Branch | Self::Number => Rank::Work,
            Self::PullTitle | Self::Url => Rank::Detail,
        }
    }

    fn matcher(self) -> Matcher {
        match self {
            Self::Name | Self::Repo | Self::Branch => Matcher::Fuzzy,
            Self::Number => Matcher::Number,
            Self::Title | Self::Typed | Self::PullTitle | Self::Url => Matcher::Contains,
        }
    }

    fn text<'a>(self, of: &Searchable<'a>) -> Option<Cow<'a, str>> {
        match self {
            Self::Name => Some(Cow::Borrowed(of.name)),
            Self::Repo => of.repo.clone(),
            Self::Branch => of.branch.map(|b| Cow::Borrowed(b.as_str())),
            Self::Number => of.pull.map(|p| Cow::Owned(p.pr.number.to_string())),
            Self::Title => of.title.map(|t| Cow::Borrowed(t.as_str())),
            Self::Typed => of.typed.map(|t| Cow::Borrowed(t.as_str())),
            Self::PullTitle => of.pull.map(|p| Cow::Borrowed(p.title.as_str())),
            Self::Url => of.pull.map(|p| Cow::Borrowed(p.url.as_str())),
        }
    }
}

impl Matcher {
    fn matches(&self, query: &str, text: &str) -> bool {
        match self {
            Self::Fuzzy => fuzzy_match(query, text).is_some(),
            Self::Number => {
                let digits = query.strip_prefix('#').unwrap_or(query);
                !digits.is_empty()
                    && digits.chars().all(|c| c.is_ascii_digit())
                    && text.starts_with(digits)
            }
            Self::Contains => query.is_empty() || !found_in(query, text).is_empty(),
        }
    }
}

/// The byte offsets of the characters in `text` that `query` is, ignoring
/// case. Empty when it isn't there whole.
pub fn found_in(query: &str, text: &str) -> Vec<usize> {
    let wanted: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    let folded: Vec<(usize, char)> = text
        .char_indices()
        .flat_map(|(at, c)| c.to_lowercase().map(move |c| (at, c)))
        .collect();
    (0..folded.len())
        .filter_map(|from| folded.get(from..from + wanted.len()))
        .find(|found| found.iter().map(|(_, c)| c).eq(&wanted))
        .map(|found| found.iter().map(|(at, _)| *at).collect())
        .unwrap_or_default()
}

/// Everything an agent is found by.
pub struct Searchable<'a> {
    pub name: &'a str,
    pub title: Option<&'a Title>,
    pub typed: Option<&'a Title>,
    pub repo: Option<Cow<'a, str>>,
    pub branch: Option<&'a BranchName>,
    pub pull: Option<&'a BranchPullRequest>,
}

impl<'a> Searchable<'a> {
    pub fn of(m: &'a Model, repo: &'a Repo, entry: &'a Entry) -> Self {
        let branch = entry.head().and_then(|h| h.branch());
        Self {
            name: entry.name().as_str(),
            title: match entry.called() {
                Called::Title(title) => Some(title),
                Called::Name(_) => None,
            },
            typed: match entry.kind() {
                EntryKind::NoRepo { about, .. } => about.typed_beside(),
                _ => None,
            },
            repo: repo.name(),
            branch,
            pull: repo
                .key()
                .root()
                .zip(branch)
                .and_then(|(root, branch)| m.pulls.for_branch(root, branch)),
        }
    }

    /// The best ranked field `query` matches, the first of [`SearchField::ALL`]
    /// among equals.
    pub fn best(&self, query: &str) -> Option<SearchField> {
        SearchField::ALL
            .into_iter()
            .filter(|field| {
                field
                    .text(self)
                    .is_some_and(|text| field.matcher().matches(query, &text))
            })
            .min_by_key(|field| field.rank())
    }
}

/// A row of the switcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchRow {
    /// An agent, found by `field`.
    Agent {
        name: SessionName,
        field: SearchField,
    },
    /// A linked pull request whose branch is still being asked for.
    Finding(PullRequest),
    /// A linked pull request no agent is on: ⏎ opens the checkout form.
    Checkout(PullRequest),
}

impl SwitchRow {
    /// What ⏎ does with it, for the hint.
    pub fn verb(&self, m: &Model) -> Option<&'static str> {
        match self {
            Self::Agent { name, .. } => {
                let (_, entry) = m.snapshot()?.entry(name)?;
                match m.reach(entry).enter() {
                    Some(enter @ (Enter::Restart(_) | Enter::Resurrect | Enter::Start(_))) => {
                        enter.verb()
                    }
                    Some(Enter::Attach | Enter::Await(_) | Enter::Refused(_)) | None => {
                        Some("switch")
                    }
                }
            }
            Self::Checkout(_) => Some("check out"),
            Self::Finding(_) => None,
        }
    }
}

/// The switcher overlay: the query, and the lookup of the branch of a pull
/// request it links that no repo's list knows.
#[derive(Debug, Clone, Default)]
pub struct Switcher {
    pub query: Query,
    pub head: HeadLookup,
}

/// The pull request the query links, if it is a link to one.
pub fn linked(query: &str) -> Option<PullRequest> {
    match query.trim().parse() {
        Ok(Checkout::PullRequest(pr)) => Some(pr),
        Ok(Checkout::Branch(_)) | Err(_) => None,
    }
}

/// The switcher's rows: for a link, the agents on its pull request's branch
/// (or a row saying why there are none), else every agent `query` matches,
/// best ranked first.
pub fn rows(m: &Model, switcher: &Switcher) -> Vec<SwitchRow> {
    if let Some(pr) = linked(&switcher.query.text) {
        return link_rows(m, &pr, &switcher.head);
    }
    let query = switcher.query.text.as_str();
    let mut found: Vec<_> = m
        .switcher_items()
        .into_iter()
        .filter_map(|(repo, entry)| {
            let field = Searchable::of(m, repo, entry).best(query)?;
            Some(SwitchRow::Agent {
                name: entry.name().clone(),
                field,
            })
        })
        .collect();
    found.sort_by_key(|row| match row {
        SwitchRow::Agent { field, .. } => Some(field.rank()),
        SwitchRow::Finding(_) | SwitchRow::Checkout(_) => None,
    });
    found
}

fn link_rows(m: &Model, pr: &PullRequest, head: &HeadLookup) -> Vec<SwitchRow> {
    if !m.pulls.is_enabled() {
        return vec![SwitchRow::Checkout(pr.clone())];
    }
    let (branch, repos) = if let Some((root, found)) = m.pulls.find(pr) {
        (found.local_branch(), Repos::Only(root))
    } else {
        match head {
            HeadLookup::Found { pr: asked, head } if asked == pr => {
                (head.fetch(pr.number).branch(), Repos::Hosting(pr))
            }
            HeadLookup::Failed { pr: asked, .. } if asked == pr => {
                return vec![SwitchRow::Checkout(pr.clone())];
            }
            HeadLookup::Unasked
            | HeadLookup::Asking { .. }
            | HeadLookup::Found { .. }
            | HeadLookup::Failed { .. } => return vec![SwitchRow::Finding(pr.clone())],
        }
    };
    let on_branch: Vec<(&Repo, &Entry)> = m
        .switcher_items()
        .into_iter()
        .filter(|(_, e)| e.head().and_then(|h| h.branch()) == Some(&branch))
        .collect();
    let chosen: Vec<SessionName> = match repos {
        Repos::Only(root) => on_branch
            .iter()
            .filter(|(repo, _)| repo.key().root() == Some(root))
            .map(|(_, e)| e.name().clone())
            .collect(),
        Repos::Hosting(pr) => {
            let hosted: Vec<SessionName> = on_branch
                .iter()
                .filter(|(repo, _)| {
                    repo.key()
                        .root()
                        .is_some_and(|root| m.pulls.hosts(root, pr))
                })
                .map(|(_, e)| e.name().clone())
                .collect();
            if hosted.is_empty() {
                on_branch.iter().map(|(_, e)| e.name().clone()).collect()
            } else {
                hosted
            }
        }
    };
    if chosen.is_empty() {
        return vec![SwitchRow::Checkout(pr.clone())];
    }
    chosen
        .into_iter()
        .map(|name| SwitchRow::Agent {
            name,
            field: SearchField::Url,
        })
        .collect()
}

/// Which repos an agent on the linked pull request's branch may be in.
enum Repos<'a> {
    /// The repo whose list has the pull request.
    Only(&'a RepoRoot),
    /// Those whose lists show they are the pull request's repo, or any when
    /// none do, since a repo whose agents have no pull requests can't be told.
    Hosting(&'a PullRequest),
}

/// Pull request index when forge integration is enabled, or [`Self::Disabled`]
/// when disabled in config.
#[derive(Debug)]
pub enum ForgeIndex {
    Disabled,
    Enabled(PullIndex),
}

impl Default for ForgeIndex {
    fn default() -> Self {
        Self::Enabled(PullIndex::default())
    }
}

impl ForgeIndex {
    pub fn is_enabled(&self) -> bool {
        matches!(self, Self::Enabled(_))
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        match (self, enabled) {
            (Self::Enabled(_), true) | (Self::Disabled, false) => {}
            (slot @ Self::Disabled, true) => *slot = Self::Enabled(PullIndex::default()),
            (slot @ Self::Enabled(_), false) => *slot = Self::Disabled,
        }
    }

    pub fn as_enabled(&self) -> Option<&PullIndex> {
        match self {
            Self::Disabled => None,
            Self::Enabled(pulls) => Some(pulls),
        }
    }

    pub fn as_enabled_mut(&mut self) -> Option<&mut PullIndex> {
        match self {
            Self::Disabled => None,
            Self::Enabled(pulls) => Some(pulls),
        }
    }

    pub fn due(
        &mut self,
        wanted: impl IntoIterator<Item = PullAsk>,
        now: Instant,
        max_age: Duration,
    ) -> Vec<PullAsk> {
        self.as_enabled_mut()
            .map_or_else(Vec::new, |pulls| pulls.due(wanted, now, max_age))
    }

    pub fn answered(
        &mut self,
        root: RepoRoot,
        now: Instant,
        result: Result<Vec<BranchPullRequest>, Unavailable>,
    ) -> Option<Unavailable> {
        self.as_enabled_mut()?.answered(root, now, result)
    }

    pub fn all_for_repo(&self, root: &RepoRoot) -> Arc<[BranchPullRequest]> {
        self.as_enabled()
            .map_or_else(Arc::default, |pulls| pulls.all_for_repo(root))
    }

    pub fn unlisted(&self, root: &RepoRoot) -> Option<Unlisted> {
        self.as_enabled()?.unlisted(root)
    }

    pub fn retain(&mut self, keep: &HashSet<RepoRoot>) {
        if let Some(pulls) = self.as_enabled_mut() {
            pulls.retain(keep);
        }
    }

    pub fn for_branch(&self, root: &RepoRoot, branch: &BranchName) -> Option<&BranchPullRequest> {
        self.as_enabled()?.for_branch(root, branch)
    }

    pub fn has_none_for(&self, root: &RepoRoot, branch: &BranchName) -> bool {
        self.as_enabled()
            .is_some_and(|pulls| pulls.has_none_for(root, branch))
    }

    pub fn find(&self, pr: &PullRequest) -> Option<(&RepoRoot, &BranchPullRequest)> {
        self.as_enabled()?.find(pr)
    }

    pub fn hosts(&self, root: &RepoRoot, pr: &PullRequest) -> bool {
        self.as_enabled().is_some_and(|p| p.hosts(root, pr))
    }
}

/// The pull requests of each repo's agent branches, as last asked for, and
/// when to ask again. A repo still being asked about keeps what it had.
#[derive(Debug, Default)]
pub struct PullIndex {
    repos: HashMap<RepoRoot, Listing>,
    /// The kinds of failure already said, so each is said once.
    told: HashSet<Unlisted>,
}

#[derive(Debug)]
enum Listing {
    Asking {
        branches: BTreeSet<BranchName>,
        last: Option<Listed>,
    },
    Listed(Listed),
}

#[derive(Debug)]
struct Listed {
    at: Instant,
    /// The branches last asked about, whether or not that was answered.
    asked: BTreeSet<BranchName>,
    answer: Result<Answer, Unlisted>,
}

/// A failed ask leaves the last one that found any.
#[derive(Debug)]
struct Answer {
    about: BTreeSet<BranchName>,
    found: Arc<[BranchPullRequest]>,
}

impl Listing {
    fn listed(&self) -> Option<&Listed> {
        match self {
            Self::Asking { last, .. } => last.as_ref(),
            Self::Listed(listed) => Some(listed),
        }
    }

    fn answer(&self) -> Option<&Answer> {
        self.listed()?.answer.as_ref().ok()
    }

    fn found(&self) -> &[BranchPullRequest] {
        self.answer().map_or(&[], |answer| &answer.found)
    }
}

/// A repo whose agents' branches are due to be asked about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullAsk {
    pub repo: RepoRoot,
    pub branches: BTreeSet<BranchName>,
}

/// An ask that failed, to say once per kind.
pub struct Unavailable {
    pub kind: Unlisted,
    pub cause: Cause,
}

impl PullIndex {
    /// The repos in `wanted` last answered longer ago than `max_age`, about
    /// other branches than the ones its agents are on now, or never, now
    /// marked as being asked about. One already being asked about isn't
    /// asked again, since every ask is answered.
    pub fn due(
        &mut self,
        wanted: impl IntoIterator<Item = PullAsk>,
        now: Instant,
        max_age: Duration,
    ) -> Vec<PullAsk> {
        let mut due = Vec::new();
        for ask in wanted {
            let stale = match self.repos.get(&ask.repo) {
                None => true,
                Some(Listing::Asking { .. }) => false,
                Some(Listing::Listed(listed)) => {
                    now >= listed.at + max_age || listed.asked != ask.branches
                }
            };
            if stale {
                let last = match self.repos.remove(&ask.repo) {
                    Some(Listing::Listed(listed)) => Some(listed),
                    Some(Listing::Asking { last, .. }) => last,
                    None => None,
                };
                self.repos.insert(
                    ask.repo.clone(),
                    Listing::Asking {
                        branches: ask.branches.clone(),
                        last,
                    },
                );
                due.push(ask);
            }
        }
        due
    }

    /// The forge answered for `root`. A failure is returned the first time
    /// its kind is heard, so the status bar says it once, while preserving
    /// any previously listed pull requests across transient failures.
    pub fn answered(
        &mut self,
        root: RepoRoot,
        now: Instant,
        result: Result<Vec<BranchPullRequest>, Unavailable>,
    ) -> Option<Unavailable> {
        let Some(Listing::Asking { branches, last }) = self.repos.remove(&root) else {
            return None;
        };
        let (answer, failed) = match result {
            Ok(found) => {
                let about = branches.clone();
                let found = found.into();
                (Ok(Answer { about, found }), None)
            }
            Err(failed) => {
                let kept = match last.map(|l| l.answer) {
                    Some(Ok(prev)) if !prev.found.is_empty() => Ok(prev),
                    _ => Err(failed.kind),
                };
                (kept, self.told.insert(failed.kind).then_some(failed))
            }
        };
        self.repos.insert(
            root,
            Listing::Listed(Listed {
                at: now,
                asked: branches,
                answer,
            }),
        );
        failed
    }

    /// Every pull request known for `root`.
    pub fn all_for_repo(&self, root: &RepoRoot) -> Arc<[BranchPullRequest]> {
        let answer = self.repos.get(root).and_then(Listing::answer);
        answer.map_or_else(Arc::default, |answer| answer.found.clone())
    }

    /// Whether the forge answered about `branch` and has no pull request from
    /// it.
    pub fn has_none_for(&self, root: &RepoRoot, branch: &BranchName) -> bool {
        let answer = self.repos.get(root).and_then(Listing::answer);
        answer.is_some_and(|answer| answer.about.contains(branch))
            && self.for_branch(root, branch).is_none()
    }

    /// Why `root`'s pull requests are unavailable, when the latest check failed
    /// with no cached pull requests.
    pub fn unlisted(&self, root: &RepoRoot) -> Option<Unlisted> {
        self.repos
            .get(root)?
            .listed()?
            .answer
            .as_ref()
            .err()
            .copied()
    }

    /// Forgets the repos `keep` doesn't name.
    pub fn retain(&mut self, keep: &HashSet<RepoRoot>) {
        self.repos.retain(|root, _| keep.contains(root));
    }

    /// The pull request `branch` is checked out for in `root`.
    pub fn for_branch(&self, root: &RepoRoot, branch: &BranchName) -> Option<&BranchPullRequest> {
        self.repos
            .get(root)?
            .found()
            .iter()
            .find(|found| &found.local_branch() == branch)
    }

    /// The repo whose agents have `pr`, and its entry there.
    pub fn find(&self, pr: &PullRequest) -> Option<(&RepoRoot, &BranchPullRequest)> {
        self.repos.iter().find_map(|(root, listing)| {
            listing
                .found()
                .iter()
                .find(|found| found.pr.same_as(pr))
                .map(|found| (root, found))
        })
    }

    /// Whether `root`'s pull requests show it is the repo `pr` is in.
    pub fn hosts(&self, root: &RepoRoot, pr: &PullRequest) -> bool {
        self.repos.get(root).is_some_and(|listing| {
            listing
                .found()
                .iter()
                .any(|found| found.pr.is_in(&pr.owner, &pr.repo))
        })
    }
}

#[cfg(test)]
mod tests {
    use agent_core::model::OneOff;

    use super::*;

    fn searchable<'a>(
        name: &'a str,
        branch: Option<&'a BranchName>,
        pull: Option<&'a BranchPullRequest>,
    ) -> Searchable<'a> {
        Searchable {
            name,
            title: None,
            typed: None,
            repo: Some(Cow::Borrowed("api")),
            branch,
            pull,
        }
    }

    fn open(number: u64, branch: &str, title: &str) -> BranchPullRequest {
        BranchPullRequest {
            pr: PullRequest {
                owner: "acme".into(),
                repo: "api".into(),
                number,
            },
            head: agent_core::ports::PullRequestHead {
                branch: branch.parse().expect("parses"),
                cross_repository: false,
            },
            head_sha: agent_core::testing::sha("a1"),
            base: None,
            state: agent_core::ports::PullRequestState::Open(agent_core::ports::Maturity::Ready),
            checks: None,
            review: None,
            title: title.into(),
            url: crate::fixtures::link(&format!("https://github.com/acme/api/pull/{number}")),
            stack: None,
        }
    }

    #[test]
    fn a_name_match_outranks_a_branch_match_and_a_title_match_ranks_last() {
        let branch: BranchName = "fix-login".parse().expect("parses");
        let pull = open(69181, "fix-login", "Refresh tokens on 401");
        let s = searchable("auth", Some(&branch), Some(&pull));
        assert_eq!(s.best("auth"), Some(SearchField::Name));
        assert_eq!(s.best("api"), Some(SearchField::Repo));
        assert_eq!(s.best("login"), Some(SearchField::Branch));
        assert_eq!(s.best("tokens on"), Some(SearchField::PullTitle));
        assert_eq!(s.best("refresh"), Some(SearchField::PullTitle));
        assert_eq!(s.best("zzz"), None);
    }

    #[test]
    fn a_number_matches_with_or_without_its_hash_from_its_start() {
        let pull = open(69181, "fix", "t");
        let s = searchable("auth", None, Some(&pull));
        assert_eq!(s.best("69181"), Some(SearchField::Number));
        assert_eq!(s.best("#69181"), Some(SearchField::Number));
        assert_eq!(s.best("#691"), Some(SearchField::Number));
        assert_eq!(s.best("181"), Some(SearchField::Url), "not a number match");
        assert_eq!(s.best("#"), None);
    }

    #[test]
    fn an_agent_with_no_pull_request_is_found_by_its_local_fields_only() {
        let s = searchable("auth", None, None);
        assert_eq!(s.best("69181"), None);
        assert_eq!(s.best("au"), Some(SearchField::Name));
    }

    #[test]
    fn an_agent_with_no_repo_is_found_by_its_name_and_its_title() {
        let m = crate::fixtures::fleet_doing(1, &[("stats", Some("Pull last week's PRs"))]);
        let (repo, entry) = m
            .snapshot()
            .and_then(|s| s.entry(&crate::fixtures::name("stats")))
            .expect("listed");
        let s = Searchable::of(&m, repo, entry);
        assert_eq!(s.best("stats"), Some(SearchField::Name));
        assert_eq!(s.best("LAST week"), Some(SearchField::Title));
        assert_eq!(s.best("no repo"), None);
        assert_eq!(s.best("plwk"), None, "a title matches whole words");
    }

    #[test]
    fn what_was_typed_finds_an_agent_with_another_title_after_every_title() {
        let about = |typed: &str, given: &str| OneOff {
            typed: Title::of(&typed.parse().expect("parses")),
            given: given.parse().ok(),
            made: None,
        };
        let best = |about, query: &str| {
            let m = crate::fixtures::exited_one_off("x", about);
            let (repo, entry) = m.snapshot()?.entries().next()?;
            Searchable::of(&m, repo, entry).best(query)
        };
        let titled = || about("count the PRs", "Merged PRs graph");
        assert_eq!(best(titled(), "count the"), Some(SearchField::Typed));
        assert_eq!(best(titled(), "prs"), Some(SearchField::Title));
        assert_eq!(best(about("count", ""), "count"), Some(SearchField::Title));
        assert!(SearchField::Title.rank() < SearchField::Typed.rank());
    }

    #[test]
    fn a_failed_ask_says_nothing_of_the_branches_it_added() {
        let mut pulls = PullIndex::default();
        let root = RepoRoot::new("/r/api".into()).expect("absolute");
        let now = Instant::now();
        let [fix, tidy, base] = ["fix", "tidy", "base"].map(|b| b.parse().expect("parses"));
        let mut ask = |branches: &[&BranchName], result| {
            let branches = branches.iter().copied().cloned().collect();
            let repo = root.clone();
            let _ = pulls.due([PullAsk { repo, branches }], now, Duration::ZERO);
            pulls.answered(root.clone(), now, result);
            [&fix, &tidy, &base].map(|b| pulls.has_none_for(&root, b))
        };
        let found = vec![open(1, "fix", "t")];
        assert_eq!(ask(&[&fix, &tidy], Ok(found)), [false, true, false]);
        let failed = Unavailable {
            kind: Unlisted::Unreachable,
            cause: Cause::message("offline".into()),
        };
        let after = ask(&[&fix, &tidy, &base], Err(failed));
        assert_eq!(after, [false, true, false]);
    }

    #[test]
    fn what_is_found_is_marked_where_it_is_whole_whatever_its_case_or_width() {
        assert_eq!(found_in("last", "Pull LAST"), [5, 6, 7, 8]);
        assert_eq!(found_in("x", "週İx"), [5]);
        assert_eq!(found_in("last", "l a s t"), [0; 0]);
    }
}
