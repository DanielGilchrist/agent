//! In-memory ports for exercising use cases without git, a session host or a disk store.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use crate::activity::{
    Activity, AgentId, Current, Event, InConversation, Input, Launched, MainEvent, Move, Reported,
    Standing, Talk, TaskId, ToolId, TranscriptRef,
};
use crate::branches::{
    Backing, Base, BranchAge, BranchState, Branches, Checkout, LocalBranch, RemoteBranch, RepoRefs,
    RepoWorktrees, Trunk, WorktreeStart,
};
use crate::changes::{BranchLog, Change, Compared, DiffBase, FileDiff, RangeFiles, WorktreeFacts};
use crate::contents::own_repo::Stage;
use crate::contents::{NestedRepo, Unsaved, Work};
use crate::conversation::OwnConversation;
use crate::model::{
    self, Group, Head, HostedWorktree, ListedSession, Running, Startable, Worktree,
};
use crate::names::{
    BranchName, GivenTitle, HarnessId, HostName, NameLimit, Prompt, PullRequest, SessionName,
};
use crate::ops::{Backend, Services};
use crate::paths::{AgentWorktree, Layout, OwnFolder, RepoRoot, Searchable};
use crate::ports::{
    ClientControl, ConfigFile, Conversations, Diffs, Forge, Handover, Harness, HarnessError,
    Harnesses, Hint, HostError, LaunchCtx, Launching, Listing, Lookup, Maker, NestedRepos,
    OtherCase, Profile, Program, Refs, ReplaceError, Replaced, Reports, Reserved, SessionHost,
    Startup, Stop, Store, StoreError, Survivor, SurvivorState, Unlisting, Worktrees,
};
use crate::process::{CommandError, LaunchSpec};
use crate::pulls::{
    BranchPullRequest, Fetch, Heard, ListError, PullChecks, PullRequestHead, Unlisted,
};
use crate::record::{AgentRecord, PendingPrompt, Seen};
use crate::revision::{BranchBase, BranchRange, Commit, CommitSha, DiffRange, ReadRange};
use crate::sessions::{
    Attachment, Began, Extent, Identity, LaunchId, Liveness, Observation, PaneCommand, Rendering,
    SessionInfo, SessionStatus, WhenDown, Word,
};
use crate::tenancy::{Deletable, DeletableSession, Now, OwnName, SessionListing};
use crate::transcript::{
    ActivityDetail, CallSeen, CallsSeen, CommandOutput, Log, Probe, ReadTo, TitleRead,
    TranscriptStamp,
};

/// What the fakes did to the world, in order, so a test can assert that one
/// port was used before another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Kill(SessionName),
    Delete(SessionName),
    Stop(PathBuf),
    Report(SessionName),
    Create(SessionName),
    Detach(SessionName),
}

/// Shared by the fakes of one test.
#[derive(Debug, Clone, Default)]
pub struct Journal {
    steps: Arc<Mutex<Vec<Step>>>,
    due: Arc<Mutex<Option<(usize, Mishap)>>>,
    meanwhile: Meanwhile,
    changes: Arc<Mutex<usize>>,
}

/// What someone else does, told each time which change is about to be made.
#[derive(Clone, Default)]
struct Meanwhile(Arc<Mutex<Option<Does>>>);

type Does = Box<dyn FnMut(usize) + Send>;

impl std::fmt::Debug for Meanwhile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Meanwhile")
    }
}

/// What goes wrong as a fake is about to change something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mishap {
    /// The change fails.
    Fails,
    /// The process is killed, which unwinds with this. Nothing it holds is
    /// kept, and nothing more is done.
    CutShort,
}

impl Journal {
    pub fn push(&self, step: Step) {
        self.steps.lock().expect("lock").push(step);
    }

    pub fn steps(&self) -> Vec<Step> {
        self.steps.lock().expect("lock").clone()
    }

    /// `mishap` befalls the change after the next `changes`.
    pub fn goes_wrong_after(&self, changes: usize, mishap: Mishap) {
        *self.due.lock().expect("lock") = Some((changes, mishap));
    }

    /// `does` is called before each change from here on, with how many were
    /// made since.
    pub fn meanwhile(&self, does: impl FnMut(usize) + Send + 'static) {
        *self.meanwhile.0.lock().expect("lock") = Some(Box::new(does));
        *self.changes.lock().expect("lock") = 0;
    }

    /// Nobody does anything [`meanwhile`](Self::meanwhile) any more.
    pub fn alone(&self) {
        self.meanwhile.0.clear_poison();
        let does = self.meanwhile.0.lock().expect("lock").take();
        drop(does);
    }

    /// Whether what was to go wrong hasn't yet, which it then won't.
    pub fn went_well(&self) -> bool {
        self.due.lock().expect("lock").take().is_some()
    }

    fn change(&self) -> std::io::Result<()> {
        let nth = {
            let mut changes = self.changes.lock().expect("lock");
            *changes += 1;
            *changes - 1
        };
        if let Some(does) = &mut *self.meanwhile.0.lock().expect("lock") {
            does(nth);
        }
        let mut due = self.due.lock().expect("lock");
        match due.take() {
            None => Ok(()),
            Some((0, mishap)) => {
                drop(due);
                match mishap {
                    Mishap::Fails => Err(std::io::Error::other("a mishap")),
                    Mishap::CutShort => std::panic::resume_unwind(Box::new(mishap)),
                }
            }
            Some((left, mishap)) => {
                *due = Some((left - 1, mishap));
                Ok(())
            }
        }
    }

    fn change_store(&self) -> Result<(), StoreError> {
        self.change().map_err(|source| StoreError::Io {
            path: "/state".into(),
            source,
        })
    }

    fn change_host(&self) -> Result<(), HostError> {
        self.change().map_err(|source| HostError::Io {
            context: "asking the host".into(),
            source,
        })
    }
}

/// The commit sha that starts with `short`.
pub fn sha(short: &str) -> CommitSha {
    format!("{short:0<40}").parse().expect("hex")
}

pub fn commit(short: &str, subject: &str) -> Commit {
    Commit {
        sha: sha(short),
        subject: subject.into(),
    }
}

pub fn local_branch(name: &str, tip: &str) -> LocalBranch {
    LocalBranch::found(name.parse().expect("a branch name"), sha(tip))
}

pub fn remote_branch(name: &str, tip: &str) -> RemoteBranch {
    RemoteBranch::found(name.parse().expect("a branch name"), sha(tip))
}

/// `refs` with its branches changed by `edit`. The default stays the same
/// branch, and isn't known once that is gone.
pub fn edited_refs(refs: &RepoRefs, edit: impl FnOnce(&mut Branches)) -> RepoRefs {
    let mut branches = refs.branches().clone();
    edit(&mut branches);
    let default = match refs.trunk() {
        Trunk::OnOrigin(default) => Some(default.name()),
        Trunk::Assumed => None,
    };
    RepoRefs::new(branches, default)
}

/// One repo whose agent worktrees are real directories (so `Layout::scan`
/// finds them) with heads and branch states set by the test.
pub struct FakeVcs {
    pub root: RepoRoot,
    pub heads: Mutex<HashMap<PathBuf, Head>>,
    pub states: Mutex<HashMap<BranchName, BranchState>>,
    pub dirty: Mutex<HashMap<PathBuf, usize>>,
    /// What a nested repo would lose, `None` when git can't read it.
    pub nested: Mutex<HashMap<PathBuf, Option<Work>>>,
    /// The repos [`NestedRepos::unsaved`] was asked about.
    pub asked_unsaved: Mutex<Vec<NestedRepo>>,
    /// A worktree this has a harness process stopped in has a file that
    /// process left uncommitted.
    pub dirtied_by_stop: Mutex<Option<Journal>>,
    pub detached_commits: Mutex<HashMap<PathBuf, usize>>,
    pub deleted: Mutex<Vec<BranchName>>,
    /// The branches each worktree created, as its reflogs would show.
    pub created: Mutex<HashMap<PathBuf, Vec<BranchName>>>,
    /// The branches each worktree's reflogs prove existed before it.
    pub older: Mutex<HashMap<PathBuf, Vec<BranchName>>>,
    /// Paths that aren't inside any repo.
    pub not_repos: Mutex<Vec<PathBuf>>,
    /// Paths inside some other repo than `root`.
    pub other_repos: Mutex<HashMap<PathBuf, RepoRoot>>,
    /// Every directory whose repo was asked for.
    pub asked_of: Mutex<Vec<PathBuf>>,
    /// Branches on origin that a fetch would bring in.
    pub on_origin: Mutex<Vec<BranchName>>,
    pub fetched: Mutex<Vec<BranchName>>,
    /// Pull request numbers origin has a `refs/pull/N/head` for.
    pub pull_requests: Mutex<Vec<u64>>,
    /// Every fetch fails, as with no network.
    pub offline: Mutex<bool>,
    /// Listing the worktrees fails, as when git can't run.
    pub listing_fails: Mutex<bool>,
    pub branch_names: Mutex<Branches>,
    pub deletable: Mutex<Vec<(LocalBranch, Backing)>>,
    /// Origin's default branch.
    pub trunk: Mutex<Option<RemoteBranch>>,
    /// No repo has a commit.
    pub unborn: Mutex<bool>,
    pub journal: Journal,
}

impl FakeVcs {
    pub fn new(root: &Path) -> Self {
        Self {
            root: RepoRoot::new(root.to_path_buf()).expect("absolute"),
            heads: Mutex::default(),
            states: Mutex::default(),
            dirty: Mutex::default(),
            nested: Mutex::default(),
            asked_unsaved: Mutex::default(),
            dirtied_by_stop: Mutex::default(),
            detached_commits: Mutex::default(),
            deleted: Mutex::default(),
            created: Mutex::default(),
            older: Mutex::default(),
            not_repos: Mutex::default(),
            other_repos: Mutex::default(),
            asked_of: Mutex::default(),
            on_origin: Mutex::default(),
            fetched: Mutex::default(),
            pull_requests: Mutex::default(),
            offline: Mutex::default(),
            listing_fails: Mutex::default(),
            branch_names: Mutex::default(),
            deletable: Mutex::default(),
            trunk: Mutex::default(),
            unborn: Mutex::default(),
            journal: Journal::default(),
        }
    }

    pub fn set_head(&self, path: &Path, head: Head) {
        self.heads
            .lock()
            .expect("lock")
            .insert(path.to_path_buf(), head);
    }

    pub fn set_created(&self, worktree: &Path, branches: &[BranchName]) {
        self.created
            .lock()
            .expect("lock")
            .insert(worktree.to_path_buf(), branches.to_vec());
    }

    pub fn set_older(&self, worktree: &Path, branches: &[BranchName]) {
        self.older
            .lock()
            .expect("lock")
            .insert(worktree.to_path_buf(), branches.to_vec());
    }

    pub fn set_state(&self, branch: &BranchName, state: BranchState) {
        self.states
            .lock()
            .expect("lock")
            .insert(branch.clone(), state);
    }
}

impl Worktrees for FakeVcs {
    fn repo_of(&self, dir: Searchable<'_>) -> Result<Option<RepoRoot>, CommandError> {
        let dir = dir.path();
        self.asked_of.lock().expect("lock").push(dir.into());
        if self
            .not_repos
            .lock()
            .expect("lock")
            .iter()
            .any(|p| p == dir)
        {
            return Ok(None);
        }
        if let Some(other) = self.other_repos.lock().expect("lock").get(dir) {
            return Ok(dir.is_dir().then(|| other.clone()));
        }
        Ok(Some(self.root.clone()))
    }

    fn worktrees(&self, repo: &RepoRoot) -> Result<RepoWorktrees, CommandError> {
        if *self.listing_fails.lock().expect("lock") {
            return Err(CommandError::Failed {
                command: "git worktree list".into(),
                status: "exit status: 128".into(),
                stderr: "fatal".into(),
            });
        }
        let heads = self.heads.lock().expect("lock");
        let others = self.other_repos.lock().expect("lock");
        let linked = heads
            .iter()
            .filter(|(p, _)| p.as_path() != self.root.path())
            .filter(|(p, _)| others.get(p.as_path()).unwrap_or(&self.root) == repo)
            .map(|(path, head)| Worktree {
                path: path.clone(),
                head: head.clone(),
            })
            .collect();
        Ok(RepoWorktrees {
            main: Worktree {
                path: repo.path().into(),
                head: Head::Detached,
            },
            linked,
        })
    }

    fn head(&self, checkout: &model::Checkout) -> Result<Head, CommandError> {
        Ok(self
            .heads
            .lock()
            .expect("succeeds")
            .get(checkout.path())
            .cloned()
            .unwrap_or(Head::Detached))
    }

    fn base(&self, _: &RepoRoot) -> Result<Option<Base>, CommandError> {
        let unborn = *self.unborn.lock().expect("lock");
        Ok((!unborn).then_some(Base::Head))
    }

    fn add_worktree(
        &self,
        _: &RepoRoot,
        at: &AgentWorktree,
        start: &WorktreeStart,
    ) -> Result<(), CommandError> {
        std::fs::create_dir_all(at.path()).expect("creates");
        let admin = self
            .root
            .path()
            .join(".git/worktrees")
            .join(at.name().as_str());
        std::fs::create_dir_all(&admin).expect("creates");
        std::fs::write(
            at.path().join(".git"),
            format!("gitdir: {}\n", admin.display()),
        )
        .expect("writes");
        let head = match start {
            WorktreeStart::DefaultBase(_) => Head::Detached,
            WorktreeStart::Branch(local) => Head::Branch(local.name().clone()),
            WorktreeStart::TrackRemote(remote) | WorktreeStart::AtRemote(remote) => {
                Head::Branch(remote.name().clone())
            }
        };
        self.set_head(at.path(), head);
        Ok(())
    }

    fn prune_worktrees(&self, _: &RepoRoot) -> Result<(), CommandError> {
        Ok(())
    }

    fn dirty_files(&self, checkout: &model::Checkout) -> Result<usize, CommandError> {
        let worktree = checkout.path();
        let left = |journal: &Journal| {
            journal
                .steps()
                .contains(&Step::Stop(worktree.to_path_buf()))
        };
        if self
            .dirtied_by_stop
            .lock()
            .expect("lock")
            .as_ref()
            .is_some_and(left)
        {
            return Ok(1);
        }
        Ok(self
            .dirty
            .lock()
            .expect("succeeds")
            .get(worktree)
            .copied()
            .unwrap_or(0))
    }

    fn unreachable_commits(&self, checkout: &model::Checkout) -> Result<usize, CommandError> {
        Ok(self
            .detached_commits
            .lock()
            .expect("succeeds")
            .get(checkout.path())
            .copied()
            .unwrap_or(0))
    }

    fn created_branches(&self, worktree: &AgentWorktree) -> Result<Vec<LocalBranch>, CommandError> {
        let deleted = self.deleted.lock().expect("lock");
        Ok(self
            .created
            .lock()
            .expect("lock")
            .get(worktree.path())
            .into_iter()
            .flatten()
            .filter(|b| !deleted.contains(b))
            .cloned()
            .map(|branch| LocalBranch::found(branch, sha("1")))
            .collect())
    }

    fn branch_age(
        &self,
        worktree: &AgentWorktree,
        branch: &BranchName,
    ) -> Result<BranchAge, CommandError> {
        let older = self
            .older
            .lock()
            .expect("lock")
            .get(worktree.path())
            .is_some_and(|older| older.contains(branch));
        Ok(if older {
            BranchAge::PredatesWorktree
        } else {
            BranchAge::Unproven
        })
    }
}

impl Refs for FakeVcs {
    fn refs(&self, _: &RepoRoot) -> Result<RepoRefs, CommandError> {
        let branches = self.branch_names.lock().expect("lock").clone();
        let default = self.trunk.lock().expect("lock");
        let default = default.as_ref().map(RemoteBranch::name);
        Ok(RepoRefs::new(branches, default))
    }

    fn local_branch(
        &self,
        _: &RepoRoot,
        branch: &BranchName,
    ) -> Result<Option<LocalBranch>, CommandError> {
        let deleted = self.deleted.lock().expect("lock").contains(branch);
        Ok((!deleted).then(|| LocalBranch::found(branch.clone(), sha("1"))))
    }

    fn remote_branch(
        &self,
        _: &RepoRoot,
        branch: &BranchName,
    ) -> Result<Option<RemoteBranch>, CommandError> {
        let fetched = self.fetched.lock().expect("lock").contains(branch);
        Ok(fetched.then(|| RemoteBranch::found(branch.clone(), sha("1"))))
    }

    fn fetch(&self, _: &RepoRoot, what: &Fetch) -> Result<(), CommandError> {
        if *self.offline.lock().expect("lock") {
            return Err(CommandError::Failed {
                command: "git fetch".into(),
                status: "exit status: 128".into(),
                stderr: "fatal: unable to access origin: Could not resolve host".into(),
            });
        }
        let known = match what {
            Fetch::Branch(branch) => self.on_origin.lock().expect("lock").contains(branch),
            Fetch::PullRequest(number) => self.pull_requests.lock().expect("lock").contains(number),
        };
        if known {
            self.fetched.lock().expect("lock").push(what.branch());
        }
        Ok(())
    }

    fn branch_state(&self, _: &RepoRoot, branch: &BranchName) -> Result<BranchState, CommandError> {
        Ok(self
            .states
            .lock()
            .expect("succeeds")
            .get(branch)
            .copied()
            .unwrap_or(BranchState::Safe))
    }

    fn delete_branch(&self, _: &RepoRoot, branch: LocalBranch) -> Result<(), CommandError> {
        self.deleted
            .lock()
            .expect("lock")
            .push(branch.name().clone());
        Ok(())
    }

    fn prune(&self, _: &RepoRoot) -> Result<(), CommandError> {
        Ok(())
    }

    fn deletable(&self, _: &RepoRoot) -> Result<Vec<(LocalBranch, Backing)>, CommandError> {
        Ok(self.deletable.lock().expect("lock").clone())
    }

    fn trunk(&self, _: &RepoRoot) -> Result<Trunk, CommandError> {
        Ok(self.trunk.lock().expect("lock").clone().into())
    }
}

impl NestedRepos for FakeVcs {
    fn unsaved(&self, repo: &NestedRepo) -> Result<Option<Unsaved>, CommandError> {
        self.asked_unsaved.lock().expect("lock").push(repo.clone());
        match self.nested.lock().expect("lock").get(repo.path()) {
            Some(Some(work)) => Ok(Unsaved::of(*work)),
            Some(None) => Err(CommandError::Parse {
                command: "git status".into(),
                detail: "not a git repository".into(),
            }),
            None => Ok(None),
        }
    }

    fn check_whole(&self, repo: &NestedRepo) -> Result<(), CommandError> {
        match self.nested.lock().expect("lock").get(repo.path()) {
            Some(None) => Err(CommandError::Parse {
                command: "git rev-parse".into(),
                detail: "not a git repository".into(),
            }),
            Some(Some(_)) | None => Ok(()),
        }
    }

    fn init(&self, at: &Stage) -> Result<(), CommandError> {
        self.journal
            .change()
            .map_err(|source| CommandError::Spawn {
                command: "git init".into(),
                source,
            })?;
        std::fs::create_dir(at.path().join(".git")).expect("creates");
        Ok(())
    }
}

impl Diffs for FakeVcs {
    fn facts(
        &self,
        _: &model::Checkout,
        _: &BTreeMap<BranchName, BranchBase>,
    ) -> Result<WorktreeFacts, CommandError> {
        Ok(WorktreeFacts::unchanged(Compared::NoBase {
            checkout: Checkout::Detached("0000000".into()),
        }))
    }

    fn branch_log(&self, _: &model::Checkout, _: &Compared) -> Result<BranchLog, CommandError> {
        Ok(BranchLog::default())
    }

    fn commit_diff(
        &self,
        _: &model::Checkout,
        _: &CommitSha,
    ) -> Result<Vec<(Change, FileDiff)>, CommandError> {
        Ok(Vec::new())
    }

    fn file_diff(
        &self,
        _: &model::Checkout,
        _: &Change,
        _: &DiffBase,
    ) -> Result<FileDiff, CommandError> {
        Ok(FileDiff::Text {
            lines: Vec::new(),
            more: 0,
        })
    }

    fn range_changes(&self, _: &RepoRoot, range: &DiffRange) -> Result<RangeFiles, CommandError> {
        Ok(RangeFiles {
            read: ReadRange::found(range.clone()),
            files: Vec::new(),
        })
    }

    fn range_file_diff(
        &self,
        _: &RepoRoot,
        read: &ReadRange,
        _: &Change,
    ) -> Result<FileDiff, CommandError> {
        Ok(FileDiff::Text {
            lines: vec![read.range().to_string()],
            more: 0,
        })
    }

    fn range_log(&self, _: &RepoRoot, _: &BranchRange) -> Result<BranchLog, CommandError> {
        Ok(BranchLog::default())
    }
}

#[derive(Default)]
/// Pull requests and the heads behind them, and each repo's pull requests by
/// branch. A repo with none set isn't hosted.
pub struct FakeForge {
    pub heads: Mutex<HashMap<PullRequest, PullRequestHead>>,
    pub by_branch: Mutex<HashMap<RepoRoot, Vec<BranchPullRequest>>>,
    /// The branches each ask was for, in order.
    pub asked: Mutex<Vec<Vec<BranchName>>>,
}

impl Forge for FakeForge {
    fn pull_request_head(&self, pr: &PullRequest) -> Result<PullRequestHead, CommandError> {
        self.heads
            .lock()
            .expect("lock")
            .get(pr)
            .cloned()
            .ok_or_else(|| CommandError::Failed {
                command: "gh pr view".into(),
                status: "exit status: 1".into(),
                stderr: format!("no pull request {pr}"),
            })
    }

    fn branch_pull_requests(&self, repo: &RepoRoot, branches: &[BranchName]) -> Heard {
        self.asked.lock().expect("lock").push(branches.to_vec());
        let known = self.by_branch.lock().expect("lock");
        let Some(prs) = known.get(repo) else {
            return Heard {
                failed: Some(ListError {
                    kind: Unlisted::NotHosted,
                    error: CommandError::Failed {
                        command: "gh api graphql".into(),
                        status: "exit status: 1".into(),
                        stderr: "no git remotes found".into(),
                    },
                }),
                ..Heard::default()
            };
        };
        let mine = prs
            .iter()
            .filter(|pr| branches.contains(&pr.local_branch()));
        Heard {
            about: branches.iter().cloned().collect(),
            found: mine.cloned().collect(),
            failed: None,
        }
    }

    fn pull_request_checks(
        &self,
        _: &RepoRoot,
        _: &PullRequest,
    ) -> Result<PullChecks, CommandError> {
        Ok(PullChecks::default())
    }
}

#[derive(Default)]
pub struct FakeHost {
    pub sessions: Mutex<Vec<SessionInfo>>,
    /// The panes sessions were created with. The journal says when.
    pub created: Mutex<Vec<Created>>,
    pub deleted: Mutex<Vec<SessionName>>,
    pub written: Mutex<Vec<(SessionName, Vec<u8>)>>,
    /// Creating a session fails, as when the host can't be reached.
    pub create_fails: Mutex<bool>,
    /// A session someone starts once the sessions were listed this many more
    /// times.
    pub appears: Mutex<Option<(usize, SessionInfo)>>,
    /// Killing a session fails.
    pub kill_fails: Mutex<bool>,
    /// The file the next session killed writes as it ends.
    pub writes_when_killed: Mutex<Option<PathBuf>>,
    /// What another checkout starts under the name of the next session
    /// killed, before anything can look again.
    pub taken_over: Mutex<Option<SessionStatus>>,
    /// Starting a session detached fails.
    pub start_fails: Mutex<bool>,
    /// What is heard of the program of the next session started.
    word: Mutex<Option<Word>>,
    /// Listing the sessions fails.
    pub list_fails: Mutex<bool>,
    /// Asking which sessions are alive fails, as when the host can't be reached.
    pub liveness_fails: Mutex<bool>,
    /// How many listings still show a killed session running.
    pub kill_lag: Mutex<usize>,
    /// How many listings go by before a session started detached shows.
    pub start_lag: Mutex<usize>,
    lagging: Mutex<Vec<Lag>>,
    /// Another start gets in just before the next session is reserved.
    pub started_first: AtomicBool,
    reserved: Mutex<Vec<SessionName>>,
    /// How many starts were given an identity.
    launches: AtomicUsize,
    records: Records,
    pub journal: Journal,
}

type Records = Arc<Mutex<HashMap<SessionName, AgentRecord>>>;

/// A session a [`FakeHost`] created.
#[derive(Debug, Clone)]
pub struct Created {
    pub pane: PaneCommand,
    /// What the store held for the session as it was created, which its
    /// `agent exec` reads. Only a [`World`] wires the host to its store.
    pub record: Option<AgentRecord>,
}

/// A pane running any command, for tests of a session host.
pub fn pane(program: &str, args: &[&str], cwd: &Path) -> PaneCommand {
    PaneCommand::new(program, args.iter().map(ToString::to_string).collect(), cwd)
}

/// A program whose test says how it got on, when it does. It never is
/// [`Began::Unknown`] by itself, however long it has.
#[derive(Debug)]
struct Told(Mutex<Receiver<Began>>);

impl Handover for Told {
    fn wait(self: Box<Self>, _: Duration) -> Began {
        self.0
            .into_inner()
            .expect("lock")
            .recv()
            .expect("the test says how the program got on")
    }
}

/// A session the host lists as it was for a few more listings.
struct Lag {
    name: SessionName,
    listings: usize,
    shown: Option<SessionInfo>,
}

impl FakeHost {
    pub fn with(journal: Journal) -> Self {
        Self {
            journal,
            ..Self::default()
        }
    }

    /// Sessions killed, in order.
    pub fn killed(&self) -> Vec<SessionName> {
        self.named(|step| match step {
            Step::Kill(name) => Some(name),
            _ => None,
        })
    }

    /// Sessions started detached, in order.
    pub fn detached(&self) -> Vec<SessionName> {
        self.named(|step| match step {
            Step::Detach(name) => Some(name),
            _ => None,
        })
    }

    /// The next session started is waited for until the sender
    /// says how its program got on.
    pub fn listens(&self) -> Sender<Began> {
        let (tell, told) = channel();
        let word = Word::Awaited(Box::new(Told(Mutex::new(told))));
        *self.word.lock().expect("lock") = Some(word);
        tell
    }

    fn word(&self) -> Word {
        let next = self.word.lock().expect("lock").take();
        next.unwrap_or(Word::Never)
    }

    fn status(&self, name: &SessionName) -> Option<SessionStatus> {
        self.listed(name).map(|s| s.status)
    }

    fn next_start(&self) -> Identity {
        let n = self.launches.fetch_add(1, Ordering::SeqCst);
        Identity::Start(LaunchId::new(format!("start-{n}")))
    }

    fn listed(&self, name: &SessionName) -> Option<SessionInfo> {
        let sessions = self.sessions.lock().expect("lock");
        sessions.iter().find(|s| &s.name == name).cloned()
    }

    fn is_reserved(&self, name: &SessionName) -> bool {
        self.reserved.lock().expect("lock").contains(name)
    }

    fn refuse_reserved(&self, name: &SessionName) -> Result<(), HostError> {
        if self.is_reserved(name) {
            return Err(HostError::Io {
                context: format!("starting {name}").into(),
                source: std::io::Error::other("the session is being removed"),
            });
        }
        Ok(())
    }

    /// Lists `name` as live, once the listings it lags by have gone by.
    fn brings_up(&self, name: &SessionName, cwd: Option<PathBuf>) {
        let mut sessions = self.sessions.lock().expect("lock");
        sessions.retain(|s| &s.name != name);
        sessions.push(SessionInfo {
            name: name.clone(),
            status: SessionStatus::Live { cwd },
            identity: self.next_start(),
        });
        let listings = std::mem::take(&mut *self.start_lag.lock().expect("lock"));
        if listings > 0 {
            self.lagging.lock().expect("lock").push(Lag {
                name: name.clone(),
                listings,
                shown: None,
            });
        }
    }

    fn named(&self, pick: impl Fn(Step) -> Option<SessionName>) -> Vec<SessionName> {
        self.journal.steps().into_iter().filter_map(pick).collect()
    }
}

/// The sessions as seen while every directory they were launched in is there,
/// for an [`Observation`](crate::discover::Observation) of made-up paths.
pub fn standing(sessions: Vec<SessionInfo>) -> SessionListing {
    SessionListing::made_up(sessions.into_iter().map(|session| (session, Now::Standing)))
}

pub const NAME_LIMIT: NameLimit = NameLimit::new(NonZeroUsize::new(20).expect("nonzero"));

impl SessionHost for FakeHost {
    fn name_limit(&self) -> NameLimit {
        NAME_LIMIT
    }

    fn sessions(&self) -> Result<Vec<SessionInfo>, HostError> {
        let mut appears = self.appears.lock().expect("lock");
        *appears = match appears.take() {
            Some((0, session)) => {
                self.sessions.lock().expect("lock").push(session);
                None
            }
            Some((left, session)) => Some((left - 1, session)),
            None => None,
        };
        drop(appears);
        if *self.list_fails.lock().expect("lock") {
            return Err(HostError::Io {
                context: "listing sessions".into(),
                source: std::io::Error::other("host unreadable"),
            });
        }
        let mut listed = self.sessions.lock().expect("lock").clone();
        let mut lagging = self.lagging.lock().expect("lock");
        for lag in lagging.iter_mut().filter(|lag| lag.listings > 0) {
            lag.listings -= 1;
            listed.retain(|s| s.name != lag.name);
            listed.extend(lag.shown.clone());
        }
        lagging.retain(|lag| lag.listings > 0);
        Ok(listed)
    }

    fn liveness(&self, _: Duration) -> Result<Vec<(SessionName, Liveness)>, HostError> {
        if *self.liveness_fails.lock().expect("lock") {
            return Err(HostError::Io {
                context: "listing sessions".into(),
                source: std::io::Error::other("host unreachable"),
            });
        }
        Ok(self
            .sessions()?
            .into_iter()
            .map(|s| {
                let liveness = match s.status {
                    SessionStatus::Live { .. } => Liveness::Live,
                    SessionStatus::Exited { .. } => Liveness::Exited,
                };
                (s.name, liveness)
            })
            .collect())
    }

    fn attach(&self, name: &SessionName, _: Attachment, _: WhenDown) -> LaunchSpec {
        LaunchSpec::new("attach").arg(name.as_str())
    }

    fn observe(&self, name: &SessionName) -> Result<Observation, HostError> {
        Ok(Observation {
            spec: LaunchSpec::new("observe").arg(name.as_str()),
            size: crate::size::TermSize {
                cols: std::num::NonZeroU16::new(80).expect("nonzero"),
                rows: std::num::NonZeroU16::new(24).expect("nonzero"),
            },
        })
    }

    fn create(&self, name: &HostName, pane: &PaneCommand) -> Result<Word, HostError> {
        if *self.create_fails.lock().expect("lock") {
            return Err(HostError::Io {
                context: "creating a session".into(),
                source: std::io::Error::other("no host"),
            });
        }
        self.journal.change_host()?;
        let name = name.session();
        if let Some(SessionStatus::Live { .. }) = self.status(name) {
            return Err(HostError::Live(name.clone()));
        }
        self.refuse_reserved(name)?;
        self.journal.push(Step::Create(name.clone()));
        self.created.lock().expect("succeeds").push(Created {
            pane: pane.clone(),
            record: self.records.lock().expect("lock").get(name).cloned(),
        });
        self.brings_up(name, Some(pane.cwd().to_path_buf()));
        Ok(self.word())
    }

    fn start_detached(&self, name: &SessionName) -> Result<Word, HostError> {
        self.journal.push(Step::Detach(name.clone()));
        if *self.start_fails.lock().expect("lock") {
            return Err(HostError::Io {
                context: format!("starting {name} detached").into(),
                source: std::io::Error::other("no host"),
            });
        }
        self.refuse_reserved(name)?;
        match self.status(name) {
            Some(SessionStatus::Live { .. }) => return Ok(Word::Never),
            Some(SessionStatus::Exited { cwd }) => self.brings_up(name, cwd),
            None => self.brings_up(name, None),
        }
        Ok(self.word())
    }

    fn kill(&self, session: &Running) -> Result<(), HostError> {
        let name = session.name();
        match self.listed(name) {
            None => return Ok(()),
            Some(now) => match (&now.status, &now.identity) {
                (SessionStatus::Exited { .. }, _) => return Ok(()),
                (SessionStatus::Live { .. }, Identity::Unreadable) => {
                    return Err(HostError::Io {
                        context: format!("reading the record of {name}").into(),
                        source: std::io::Error::other("not a record"),
                    });
                }
                (SessionStatus::Live { .. }, _)
                    if ListedSession::from(&now) != *session.listed() =>
                {
                    return Err(HostError::Replaced(name.clone()));
                }
                (SessionStatus::Live { .. }, _) => {}
            },
        }
        self.journal.change_host()?;
        self.journal.push(Step::Kill(name.clone()));
        if *self.kill_fails.lock().expect("lock") {
            return Err(HostError::Io {
                context: format!("killing {name}").into(),
                source: std::io::Error::other("no host"),
            });
        }
        if let Some(file) = self.writes_when_killed.lock().expect("lock").take() {
            std::fs::write(file, "last words").expect("writes");
        }
        let listings = std::mem::take(&mut *self.kill_lag.lock().expect("lock"));
        if listings > 0 {
            let shown = self.listed(name);
            self.lagging.lock().expect("lock").push(Lag {
                name: name.clone(),
                listings,
                shown,
            });
        }
        for s in self
            .sessions
            .lock()
            .expect("succeeds")
            .iter_mut()
            .filter(|s| &s.name == name)
        {
            let cwd = s.cwd().map(Path::to_path_buf);
            let taken_over = self.taken_over.lock().expect("lock").take();
            if taken_over.is_some() {
                s.identity = self.next_start();
            }
            s.status = taken_over.unwrap_or(SessionStatus::Exited { cwd });
        }
        Ok(())
    }

    fn reserve(&self, session: &DeletableSession) -> Result<Box<dyn Reserved + '_>, HostError> {
        let name = &session.listed().name;
        if self.started_first.swap(false, Ordering::SeqCst) {
            self.brings_up(name, session.listed().cwd.clone());
        }
        let meant = |now: &SessionInfo| match now.status {
            SessionStatus::Live { .. } => false,
            SessionStatus::Exited { .. } => ListedSession::from(now) == *session.listed(),
        };
        if self.is_reserved(name) || !self.listed(name).is_some_and(|now| meant(&now)) {
            return Err(HostError::Replaced(name.clone()));
        }
        self.reserved.lock().expect("lock").push(name.clone());
        Ok(Box::new(FakeReserved {
            host: self,
            name: name.clone(),
        }))
    }

    fn write(&self, name: &SessionName, bytes: &[u8]) -> Result<(), HostError> {
        self.written
            .lock()
            .expect("succeeds")
            .push((name.clone(), bytes.to_vec()));
        Ok(())
    }

    fn screen(&self, _: &SessionName, _: Extent, _: Rendering) -> Result<String, HostError> {
        Ok(String::new())
    }

    fn clients(&self) -> Option<&dyn ClientControl> {
        None
    }

    fn own_session(&self, _: &dyn Fn(&str) -> Option<String>) -> Option<SessionName> {
        None
    }

    fn nesting_env(&self) -> Vec<String> {
        Vec::new()
    }
}

struct FakeReserved<'a> {
    host: &'a FakeHost,
    name: SessionName,
}

impl Reserved for FakeReserved<'_> {
    fn delete(self: Box<Self>) -> Result<(), HostError> {
        let Self { host, name } = &*self;
        host.journal.change_host()?;
        host.journal.push(Step::Delete(name.clone()));
        host.deleted.lock().expect("lock").push(name.clone());
        host.sessions
            .lock()
            .expect("lock")
            .retain(|s| &s.name != name);
        Ok(())
    }
}

impl Drop for FakeReserved<'_> {
    fn drop(&mut self) {
        let mut reserved = self.host.reserved.lock().expect("lock");
        reserved.retain(|name| name != &self.name);
    }
}

/// What every [`SessionHost`] does with a session once another start has its
/// name, or while it is reserved. `name` is running.
pub fn another_start_is_left_alone(host: &dyn SessionHost, name: &SessionName) {
    let now = || {
        let listed = host.sessions().expect("lists");
        listed.into_iter().find(|s| &s.name == name)
    };
    let kill = |s: &SessionInfo| host.kill(&Running::for_testing(s.into()));
    let reserve = |s: &SessionInfo| host.reserve(&DeletableSession::for_testing(s.into()));
    let refused = |done: Result<(), HostError>| {
        assert!(matches!(done, Err(HostError::Replaced(_))), "{done:?}");
    };
    let first = now().expect("listed");
    kill(&first).expect("kills");
    assert_eq!(now().map(|s| s.identity), Some(first.identity.clone()));
    assert!(host.start_detached(name).is_ok());
    let live = now().expect("listed");
    assert_ne!(live.identity, first.identity);
    let unidentified = SessionInfo {
        identity: Identity::Unidentified,
        ..first.clone()
    };
    for other in [&first, &unidentified] {
        refused(kill(other));
        refused(reserve(other).map(drop));
        assert_eq!(now().as_ref(), Some(&live));
    }
    refused(reserve(&live).map(drop));

    kill(&live).expect("kills");
    let exited = now();
    for other in [&first, &unidentified] {
        kill(other).expect("has nothing to stop");
        refused(reserve(other).map(drop));
        assert_eq!(now(), exited);
    }

    let reserved = reserve(&live).expect("nothing runs it");
    assert_eq!(now(), exited, "it is listed as it was");
    let started = host.start_detached(name).map_err(|e| e.to_string());
    assert!(
        matches!(&started, Err(why) if why.contains("is being removed")),
        "{started:?}"
    );
    refused(reserve(&live).map(drop));
    drop(reserved);
    assert_eq!(now(), exited, "nothing started it");
    let reserved = reserve(&live).expect("nothing runs it");
    reserved.delete().expect("deletes");
    assert_eq!(now(), None);
    refused(reserve(&live).map(drop));
}

#[derive(Default)]
pub struct MemConfigFile {
    pub text: Mutex<Option<String>>,
}

impl ConfigFile for MemConfigFile {
    fn path(&self) -> &Path {
        Path::new("/config/config.toml")
    }

    fn text(&self) -> std::io::Result<Option<String>> {
        Ok(self.text.lock().expect("lock").clone())
    }

    fn replace(&self, seen: Option<&str>, text: &str) -> Result<(), ReplaceError> {
        let mut held = self.text.lock().expect("lock");
        if held.as_deref() != seen {
            return Err(ReplaceError::Changed(self.path().to_path_buf()));
        }
        *held = Some(text.to_string());
        Ok(())
    }
}

#[derive(Default)]
pub struct MemStore {
    pub pins: Mutex<Vec<SessionName>>,
    pub records: Records,
    /// Whose records were read, in order.
    pub record_reads: Mutex<Vec<SessionName>>,
    /// Reading a record fails, as when it is damaged.
    pub record_fails: AtomicBool,
    /// Another writer's record for the same agent, which lands just before
    /// the next replace.
    pub overtaking: Mutex<Option<AgentRecord>>,
    /// Another writer's record for an agent, which lands once there is
    /// something at the path.
    pub once_there: Mutex<Option<(PathBuf, SessionName, AgentRecord)>>,
    pub last_selected: Mutex<Option<SessionName>>,
    pub activities: Mutex<HashMap<SessionName, Activity>>,
    pub repos: Mutex<Vec<RepoRoot>>,
    pub closed: Mutex<HashSet<Group>>,
    pub hints_shown: Mutex<Vec<Hint>>,
    /// Applying a report fails, as when the state directory can't be written.
    pub report_fails: Mutex<bool>,
    /// Applying only the report that a launch is about to happen fails.
    pub mark_fails: Mutex<bool>,
    pub notes: Mutex<Vec<String>>,
    /// The sessions with a scratch directory.
    pub scratches: Mutex<Vec<SessionName>>,
    /// Where they are on disk, for a test that puts files in them.
    pub scratches_in: Mutex<Option<PathBuf>>,
    /// Deleting a scratch directory fails.
    pub scratch_fails: AtomicBool,
    /// It is kept on a disk that ignores case.
    pub ignores_case: AtomicBool,
    pub journal: Journal,
}

impl MemStore {
    /// Where [`Store::scratch`] says `name`'s scratch directory is.
    pub fn scratch_path(name: &SessionName) -> std::path::PathBuf {
        std::path::Path::new("/state/scratch").join(name.as_str())
    }
}

impl MemStore {
    pub fn with(journal: Journal) -> Self {
        Self {
            journal,
            ..Self::default()
        }
    }

    fn refuse_other_case<'a>(
        &self,
        name: &SessionName,
        kept: impl IntoIterator<Item = &'a SessionName>,
    ) -> Result<(), StoreError> {
        let ignored = self.ignores_case.load(Ordering::SeqCst);
        let mut kept = kept.into_iter();
        match kept.find(|other| ignored && other.is_other_case_of(name)) {
            Some(other) => Err(OtherCase::Agent(other.clone()).into()),
            None => Ok(()),
        }
    }

    fn refuse_any_other_case(&self, name: &SessionName) -> Result<(), StoreError> {
        self.refuse_other_case(name, self.records.lock().expect("lock").keys())?;
        self.refuse_other_case(name, self.activities.lock().expect("lock").keys())?;
        match self.refuse_other_case(name, &*self.scratches.lock().expect("lock")) {
            Err(StoreError::OtherCase(OtherCase::Agent(other))) => {
                Err(OtherCase::Scratch(Self::scratch_path(&other)).into())
            }
            refused => refused,
        }
    }

    fn land_once_there(&self) {
        let mut waiting = self.once_there.lock().expect("lock");
        if let Some((_, name, theirs)) = waiting.take_if(|(path, _, _)| path.exists()) {
            self.records.lock().expect("lock").insert(name, theirs);
        }
    }
}

impl Store for MemStore {
    fn closed_groups(&self) -> Result<HashSet<Group>, StoreError> {
        Ok(self.closed.lock().expect("lock").clone())
    }

    fn close_group(&self, group: &Group) -> Result<(), StoreError> {
        self.journal.change_store()?;
        self.closed.lock().expect("lock").insert(group.clone());
        Ok(())
    }

    fn open_group(&self, group: &Group) -> Result<(), StoreError> {
        self.journal.change_store()?;
        self.closed.lock().expect("lock").remove(group);
        Ok(())
    }

    fn hint_shown(&self, hint: Hint) -> Result<bool, StoreError> {
        Ok(self.hints_shown.lock().expect("lock").contains(&hint))
    }

    fn mark_hint_shown(&self, hint: Hint) -> Result<(), StoreError> {
        self.hints_shown.lock().expect("lock").push(hint);
        Ok(())
    }

    fn note(&self, message: &str) {
        self.notes.lock().expect("lock").push(message.to_string());
    }

    fn pinned(&self) -> Result<Vec<SessionName>, StoreError> {
        Ok(self.pins.lock().expect("lock").clone())
    }

    fn pin(&self, name: &SessionName) -> Result<(), StoreError> {
        self.journal.change_store()?;
        let mut pins = self.pins.lock().expect("lock");
        if !pins.contains(name) {
            pins.push(name.clone());
        }
        Ok(())
    }

    fn unpin(&self, name: &SessionName) -> Result<(), StoreError> {
        self.pins.lock().expect("lock").retain(|p| p != name);
        Ok(())
    }

    fn record(&self, name: &SessionName) -> Result<Option<AgentRecord>, StoreError> {
        self.land_once_there();
        self.record_reads.lock().expect("lock").push(name.clone());
        if self.record_fails.load(Ordering::SeqCst) {
            return Err(StoreError::Corrupt {
                path: name.as_str().into(),
                detail: "not a record".into(),
            });
        }
        Ok(self.records.lock().expect("lock").get(name).cloned())
    }

    fn replace_record(
        &self,
        name: &SessionName,
        before: Option<&AgentRecord>,
        record: &AgentRecord,
    ) -> Result<Replaced, StoreError> {
        self.journal.change_store()?;
        self.land_once_there();
        self.refuse_any_other_case(name)?;
        let mut records = self.records.lock().expect("lock");
        if let Some(theirs) = self.overtaking.lock().expect("lock").take() {
            records.insert(name.clone(), theirs);
        }
        if records.get(name) != before {
            return Ok(Replaced::Changed);
        }
        records.insert(name.clone(), record.clone());
        Ok(Replaced::Done)
    }

    fn replace_record_from(
        &self,
        from: &Deletable,
        name: &SessionName,
        before: Option<&AgentRecord>,
        record: &AgentRecord,
    ) -> Result<Replaced, StoreError> {
        self.journal.change_store()?;
        self.refuse_any_other_case(name)?;
        let mut records = self.records.lock().expect("lock");
        if records.get(from.name()) != from.record() || records.get(name) != before {
            return Ok(Replaced::Changed);
        }
        records.insert(name.clone(), record.clone());
        Ok(Replaced::Done)
    }

    fn other_case(&self, name: &SessionName) -> Option<OtherCase> {
        match self.refuse_any_other_case(name) {
            Err(StoreError::OtherCase(other)) => Some(other),
            Err(_) | Ok(()) => None,
        }
    }

    fn recorded(&self) -> Result<Vec<SessionName>, StoreError> {
        Ok(self.records.lock().expect("lock").keys().cloned().collect())
    }

    fn forget(&self, session: &Deletable) -> Result<Replaced, StoreError> {
        self.journal.change_store()?;
        let name = session.name();
        let mut records = self.records.lock().expect("lock");
        if session.record().is_some() {
            self.refuse_other_case(name, records.keys())?;
        }
        if let Some(theirs) = self.overtaking.lock().expect("lock").take() {
            records.insert(name.clone(), theirs);
        }
        if records.get(name) != session.record() {
            return Ok(Replaced::Changed);
        }
        records.remove(name);
        self.activities.lock().expect("lock").remove(name);
        self.unpin(name)?;
        Ok(Replaced::Done)
    }

    fn scratch(&self, name: &SessionName) -> Result<std::path::PathBuf, StoreError> {
        let mut scratches = self.scratches.lock().expect("lock");
        self.refuse_other_case(name, &*scratches)?;
        if !scratches.contains(name) {
            scratches.push(name.clone());
        }
        Ok(Self::scratch_path(name))
    }

    fn save_handoff(
        &self,
        name: &SessionName,
        _markdown: &str,
    ) -> Result<std::path::PathBuf, StoreError> {
        Ok(self.scratch(name)?.join("handoff.md"))
    }

    fn existing_scratch(
        &self,
        name: &SessionName,
    ) -> Result<Option<std::path::PathBuf>, StoreError> {
        Ok(self
            .scratches
            .lock()
            .expect("lock")
            .contains(name)
            .then(|| match &*self.scratches_in.lock().expect("lock") {
                Some(root) => root.join(name.as_str()),
                None => Self::scratch_path(name),
            }))
    }

    fn move_scratch(&self, from: &Deletable, to: &SessionName) -> Result<(), StoreError> {
        self.journal.change_store()?;
        self.refuse_other_case(to, &*self.scratches.lock().expect("lock"))?;
        let Some(path) = self.existing_scratch(from.name())? else {
            return Ok(());
        };
        if self.scratches_in.lock().expect("lock").is_some() {
            std::fs::rename(&path, path.with_file_name(to.as_str())).expect("renames");
        }
        let mut scratches = self.scratches.lock().expect("lock");
        scratches.retain(|name| name != from.name());
        scratches.push(to.clone());
        Ok(())
    }

    fn remove_scratch(&self, own: &OwnName) -> Result<(), StoreError> {
        if self.scratch_fails.load(Ordering::SeqCst) {
            return Err(StoreError::Io {
                path: Self::scratch_path(own.name()),
                source: std::io::Error::other("read-only"),
            });
        }
        let mut scratches = self.scratches.lock().expect("lock");
        self.refuse_other_case(own.name(), &*scratches)?;
        scratches.retain(|s| s != own.name());
        Ok(())
    }

    fn report(&self, name: &SessionName, event: Reported) -> Result<(), StoreError> {
        self.journal.change_store()?;
        self.journal.push(Step::Report(name.clone()));
        let marking = matches!(
            event.event,
            Event::Main(MainEvent::Launched(Launched::Marked))
        );
        if *self.report_fails.lock().expect("lock")
            || (marking && *self.mark_fails.lock().expect("lock"))
        {
            return Err(StoreError::Io {
                path: std::path::PathBuf::from("/state"),
                source: std::io::Error::other("read-only"),
            });
        }
        let mut activities = self.activities.lock().expect("lock");
        self.refuse_other_case(name, activities.keys())?;
        let next = Activity::next(activities.remove(name), event, SystemTime::now());
        activities.insert(name.clone(), next);
        Ok(())
    }

    fn acknowledge(&self, name: &SessionName) -> Result<(), StoreError> {
        let mut activities = self.activities.lock().expect("lock");
        if let Some(activity) = activities.remove(name) {
            activities.insert(name.clone(), activity.acknowledged(SystemTime::now()));
        }
        Ok(())
    }

    fn apply(&self, name: &SessionName, to: &Move) -> Result<(), StoreError> {
        if let Some(activity) = self.activities.lock().expect("lock").get_mut(name) {
            *activity = activity.clone().moved(to, SystemTime::now());
        }
        Ok(())
    }

    fn entitle(
        &self,
        name: &SessionName,
        at: &TranscriptRef,
        title: &GivenTitle,
    ) -> Result<(), StoreError> {
        if let Some(activity) = self.activities.lock().expect("lock").get_mut(name) {
            *activity = activity.clone().entitled(at, title.clone());
        }
        Ok(())
    }

    fn activity(&self, name: &SessionName) -> Result<Option<Activity>, StoreError> {
        Ok(self.activities.lock().expect("lock").get(name).cloned())
    }

    fn activities(&self) -> Result<HashMap<SessionName, Activity>, StoreError> {
        Ok(self.activities.lock().expect("lock").clone())
    }

    fn repos(&self) -> Result<Vec<RepoRoot>, StoreError> {
        Ok(self.repos.lock().expect("lock").clone())
    }

    fn list_repo(&self, repo: &RepoRoot) -> Result<Listing, StoreError> {
        self.journal.change_store()?;
        let mut repos = self.repos.lock().expect("lock");
        if repos.contains(repo) {
            return Ok(Listing::AlreadyListed);
        }
        repos.push(repo.clone());
        Ok(Listing::Added)
    }

    fn unlist_repo(&self, repo: &RepoRoot) -> Result<Unlisting, StoreError> {
        let mut repos = self.repos.lock().expect("lock");
        let before = repos.len();
        repos.retain(|r| r != repo);
        Ok(if repos.len() < before {
            Unlisting::Dropped
        } else {
            Unlisting::NotListed
        })
    }

    fn last_selected(&self) -> Result<Option<SessionName>, StoreError> {
        Ok(self.last_selected.lock().expect("lock").clone())
    }

    fn set_last_selected(&self, name: &SessionName) -> Result<(), StoreError> {
        *self.last_selected.lock().expect("lock") = Some(name.clone());
        Ok(())
    }
}

/// What stopping a fake's survivor does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stopping {
    Works,
    /// It reports an error and the process keeps running.
    Fails,
    /// It reports success and the process keeps running.
    Ignored,
    /// It works, and the conversation is open in another directory's terminal.
    LeavesElsewhere,
}

/// A process a fake harness left running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lurking {
    /// Stoppable at once.
    Survivor(SurvivorState),
    /// Alive but not stoppable for this many more lookups.
    Appears { after: usize, state: SurvivorState },
    /// Alive and never stoppable, like a process still in its terminal.
    Interactive(SurvivorState),
    /// Alive in a terminal in another directory.
    Elsewhere,
}

type Lurkers = Arc<Mutex<HashMap<PathBuf, Lurking>>>;

/// An agent never launched, for the tests of a harness.
pub fn never_launched() -> OwnConversation {
    OwnConversation::NotYet
}

pub fn last_in(
    current: Current,
    earlier: impl IntoIterator<Item = (TranscriptRef, SystemTime)>,
) -> OwnConversation {
    OwnConversation::Last {
        current: current.into(),
        earlier: earlier.into_iter().collect(),
    }
}

/// An agent only an older binary launched, beside agents in `others`.
pub fn unrecorded(others: impl IntoIterator<Item = TranscriptRef>) -> OwnConversation {
    OwnConversation::Unrecorded {
        others: others.into_iter().collect(),
    }
}

pub const FAKE_NOTICE: &str = "fake asks to trust the new folder";

/// Launches `fake [bootstrap]`. Submits a prompt followed by a carriage
/// return. Reports activity when told to.
pub struct FakeHarness {
    id: HarnessId,
    /// It says a prompt was seen in any conversation the agent was launched
    /// into. Otherwise it misses that, whatever `conversation` has.
    pub active: AtomicBool,
    /// What a probe of a transcript finds, unless it asks about any of the
    /// calls in `calls`.
    pub probe: Mutex<Probe>,
    /// What the agent's conversation has once it was launched, or the one it
    /// would find when its own isn't known.
    pub conversation: Mutex<Option<crate::transcript::ConversationHistory>>,
    /// Reading the conversation fails.
    pub conversation_fails: AtomicBool,
    /// What someone else does while the conversation is next read.
    pub while_read: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// The title every conversation is given.
    pub title: Mutex<Option<GivenTitle>>,
    /// The calls its transcript shows, and how far they got.
    pub calls: Mutex<BTreeMap<ToolId, CallSeen>>,
    /// Processes left running after their session was killed, by workdir.
    pub survivors: Lurkers,
    pub stop: Arc<Mutex<Stopping>>,
    /// Looking for a survivor fails, as when its registry can't be read.
    pub lookup_fails: AtomicBool,
    /// The harness has no key for pasting an image.
    pub no_image_paste: AtomicBool,
    /// Its program isn't installed.
    pub missing: AtomicBool,
    /// The scratch directory each read of a command's output was given.
    pub outputs_read_in: Mutex<Vec<Option<PathBuf>>>,
    /// What each launch was told is the agent's conversation. One it isn't
    /// told of starts at `/t/<session>-<how many launches so far>`.
    pub launched_in: Mutex<Vec<OwnConversation>>,
    /// What it opens when the agent's own conversation can't be resumed.
    pub opens: Mutex<Option<TranscriptRef>>,
    /// What it goes on in when it isn't told which conversation is the agent's.
    pub finds: Mutex<Option<TranscriptRef>>,
    /// The conversation each look for a survivor was for.
    pub looked_for: Mutex<Vec<OwnConversation>>,
    pub journal: Journal,
}

impl Default for FakeHarness {
    fn default() -> Self {
        Self::with(Journal::default())
    }
}

impl FakeHarness {
    #[must_use]
    pub fn with_id(mut self, id: HarnessId) -> Self {
        self.id = id;
        self
    }

    pub fn with(journal: Journal) -> Self {
        Self {
            id: "fake".parse().expect("parses"),
            active: AtomicBool::new(false),
            probe: Mutex::new(Probe::NoTranscript),
            conversation: Mutex::new(None),
            conversation_fails: AtomicBool::new(false),
            while_read: Mutex::default(),
            title: Mutex::default(),
            calls: Mutex::default(),
            survivors: Lurkers::default(),
            stop: Arc::new(Mutex::new(Stopping::Works)),
            lookup_fails: AtomicBool::new(false),
            no_image_paste: AtomicBool::new(false),
            missing: AtomicBool::new(false),
            outputs_read_in: Mutex::new(Vec::new()),
            launched_in: Mutex::new(Vec::new()),
            opens: Mutex::new(None),
            finds: Mutex::new(None),
            looked_for: Mutex::new(Vec::new()),
            journal,
        }
    }

    pub fn lurk(&self, workdir: &Path, lurking: Lurking) {
        self.survivors
            .lock()
            .expect("lock")
            .insert(workdir.to_path_buf(), lurking);
    }
}

struct FakeProcess {
    workdir: PathBuf,
    survivors: Lurkers,
    stop: Arc<Mutex<Stopping>>,
    journal: Journal,
}

impl Stop for FakeProcess {
    fn stop(self: Box<Self>) -> Result<(), HarnessError> {
        self.journal.push(Step::Stop(self.workdir.clone()));
        let stopping = *self.stop.lock().expect("lock");
        match stopping {
            Stopping::Works => {
                self.survivors.lock().expect("lock").remove(&self.workdir);
                Ok(())
            }
            Stopping::Fails => Err(HarnessError {
                context: "stopping the fake".into(),
                source: std::io::Error::other("still running"),
            }),
            Stopping::Ignored => Ok(()),
            Stopping::LeavesElsewhere => {
                let mut survivors = self.survivors.lock().expect("lock");
                survivors.insert(self.workdir.clone(), Lurking::Elsewhere);
                Ok(())
            }
        }
    }
}

impl Profile for FakeHarness {
    fn id(&self) -> &HarnessId {
        &self.id
    }

    fn label(&self) -> &'static str {
        "fake"
    }
}

impl Program for FakeHarness {
    fn new_repo_notice(&self) -> Option<&'static str> {
        Some(FAKE_NOTICE)
    }

    fn program(&self) -> &OsStr {
        OsStr::new(if self.missing.load(Ordering::SeqCst) {
            "/nonexistent/fake"
        } else {
            "/bin/sh"
        })
    }

    fn launch(&self, ctx: &LaunchCtx<'_>) -> Result<Launching, HarnessError> {
        let mut launched = self.launched_in.lock().expect("lock");
        launched.push(ctx.conversation.clone());
        let opens = match ctx.conversation {
            OwnConversation::Last {
                current: InConversation { current, .. },
                ..
            } => Current {
                at: self
                    .opens
                    .lock()
                    .expect("lock")
                    .clone()
                    .unwrap_or_else(|| current.at.clone()),
                talk: current.talk,
            },
            OwnConversation::NotYet | OwnConversation::Unrecorded { .. } => {
                let found = self.finds.lock().expect("lock").clone();
                match found.filter(|_| *ctx.conversation != OwnConversation::NotYet) {
                    Some(at) => Current {
                        at,
                        talk: Talk::Spoken,
                    },
                    None => Current {
                        at: TranscriptRef::new(format!("/t/{}-{}", ctx.session, launched.len())),
                        talk: Talk::Unspoken,
                    },
                }
            }
        };
        let spec = LaunchSpec::new("fake").args(ctx.bootstrap.map(Prompt::as_str));
        Ok(Launching::new(spec, opens, Startup::Reports))
    }

    fn submit(&self, prompt: &Prompt) -> Vec<u8> {
        format!("{prompt}\r").into_bytes()
    }

    fn paste_image(&self) -> Option<Vec<u8>> {
        (!self.no_image_paste.load(Ordering::SeqCst)).then(|| b"<image>".to_vec())
    }

    fn ask(&self, _: &Prompt) -> Result<Option<String>, HarnessError> {
        Ok(None)
    }

    fn maker(&self, inside: &Path) -> Maker {
        if inside.starts_with("harness") {
            Maker::Harness
        } else {
            Maker::Agent
        }
    }

    fn survivor(
        &self,
        workdir: Option<&Path>,
        own: &OwnConversation,
    ) -> Result<Lookup, HarnessError> {
        self.looked_for.lock().expect("lock").push(own.clone());
        if self.lookup_fails.load(Ordering::SeqCst) {
            return Err(HarnessError {
                context: "reading the registry".into(),
                source: std::io::Error::other("unreadable"),
            });
        }
        let mut lurkers = self.survivors.lock().expect("lock");
        let workdir = match (workdir, own) {
            (Some(workdir), _) => Some(workdir.to_path_buf()),
            (None, OwnConversation::Last { .. }) => lurkers.keys().next().cloned(),
            (None, OwnConversation::NotYet | OwnConversation::Unrecorded { .. }) => None,
        };
        let Some(workdir) = workdir else {
            return Ok(Lookup::Gone);
        };
        let process = || {
            Box::new(FakeProcess {
                workdir: workdir.clone(),
                survivors: Arc::clone(&self.survivors),
                stop: Arc::clone(&self.stop),
                journal: self.journal.clone(),
            })
        };
        Ok(match lurkers.get_mut(&workdir) {
            None => Lookup::Gone,
            Some(Lurking::Survivor(state)) => Lookup::Survivor(Survivor::new(*state, process())),
            Some(Lurking::Appears { after, state }) if *after == 0 => {
                Lookup::Survivor(Survivor::new(*state, process()))
            }
            Some(Lurking::Appears { after, state }) => {
                *after -= 1;
                Lookup::NotYet(*state)
            }
            Some(Lurking::Interactive(state)) => Lookup::NotYet(*state),
            Some(Lurking::Elsewhere) => Lookup::Elsewhere,
        })
    }
}

impl Reports for FakeHarness {
    fn event(&self, _: &str, _: &[&TranscriptRef]) -> Option<Reported> {
        None
    }

    fn acknowledged(
        &self,
        _: &Path,
        own: &OwnConversation,
        _: &PendingPrompt,
    ) -> Result<Option<Seen>, HarnessError> {
        let seen = self.active.load(Ordering::SeqCst) && *own != OwnConversation::NotYet;
        Ok(seen.then(|| Seen::at(SystemTime::now())))
    }

    fn probe(
        &self,
        _: &TranscriptRef,
        standing: &Standing,
        _: Option<&TranscriptStamp>,
    ) -> Result<Probe, HarnessError> {
        let all = self.calls.lock().expect("lock");
        let asked = standing
            .calls()
            .filter_map(|call| Some((call.clone(), *all.get(call)?)));
        Ok(match CallsSeen::of(asked) {
            Some(seen) => Probe::Calls(TranscriptStamp::new(10, None), seen),
            None => self.probe.lock().expect("lock").clone(),
        })
    }
}

impl Conversations for FakeHarness {
    fn continued(&self, _: &TranscriptRef, _: &TranscriptRef) -> bool {
        false
    }

    fn conversation(
        &self,
        _workdir: &Path,
        own: &OwnConversation,
    ) -> Result<Option<crate::transcript::ConversationHistory>, HarnessError> {
        if let Some(does) = self.while_read.lock().expect("lock").take() {
            does();
        }
        if self.conversation_fails.load(Ordering::SeqCst) {
            return Err(HarnessError {
                context: "reading the conversation".into(),
                source: std::io::Error::other("unreadable"),
            });
        }
        let read = self.conversation.lock().expect("lock").clone();
        Ok(read.filter(|_| *own != OwnConversation::NotYet))
    }

    fn activity_detail(
        &self,
        _: &Path,
        _: &OwnConversation,
    ) -> Result<Option<ActivityDetail>, HarnessError> {
        Ok(None)
    }

    fn title(
        &self,
        at: &TranscriptRef,
        _: Option<&ReadTo>,
    ) -> Result<Option<TitleRead>, HarnessError> {
        let newest = self.title.lock().expect("lock").clone();
        let to = ReadTo::Offset {
            file: at.path().into(),
            bytes: 10,
        };
        Ok(Some(TitleRead { newest, to }))
    }

    fn subagent(
        &self,
        _: &Path,
        _: &OwnConversation,
        _: &AgentId,
    ) -> Result<Option<Log>, HarnessError> {
        Ok(None)
    }

    fn command_output(
        &self,
        _: &Path,
        scratch: Option<&Path>,
        _: &OwnConversation,
        _: &TaskId,
    ) -> Result<CommandOutput, HarnessError> {
        self.outputs_read_in
            .lock()
            .expect("lock")
            .push(scratch.map(Path::to_path_buf));
        Ok(CommandOutput::Unlocated)
    }
}

/// The default harness, and those an agent can be switched to.
#[derive(Default)]
pub struct FakeHarnesses(pub FakeHarness, pub Vec<FakeHarness>);

impl Harnesses for FakeHarnesses {
    fn get(&self, id: &HarnessId) -> Option<&dyn Harness> {
        self.all().into_iter().find(|harness| harness.id() == id)
    }

    fn default_harness(&self) -> &dyn Harness {
        &self.0
    }

    fn all(&self) -> Vec<&dyn Harness> {
        let mut all: Vec<&dyn Harness> = vec![&self.0];
        all.extend(self.1.iter().map(|other| other as &dyn Harness));
        all
    }
}

/// What an agent in a [`World`] is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Doing {
    Idle,
    Working,
}

/// Every in-memory port, wired to one [`Journal`], with a temp directory for
/// the agent worktrees.
pub struct World {
    dir: tempfile::TempDir,
    pub vcs: FakeVcs,
    pub forge: FakeForge,
    pub host: FakeHost,
    pub store: MemStore,
    pub harnesses: FakeHarnesses,
    pub layout: Layout,
    pub exe: PathBuf,
    pub own: Option<SessionName>,
}

impl World {
    /// Its paths have no links in them, as git reports a repo's.
    pub fn new() -> Self {
        let dir = tempfile::tempdir().expect("a temp dir");
        let base = dir.path().canonicalize().expect("exists");
        let root = base.join("src/api");
        std::fs::create_dir_all(&root).expect("creates");
        let journal = Journal::default();
        let store = MemStore::with(journal.clone());
        Self {
            host: FakeHost {
                records: store.records.clone(),
                ..FakeHost::with(journal.clone())
            },
            store,
            harnesses: FakeHarnesses(FakeHarness::with(journal.clone()), Vec::new()),
            vcs: FakeVcs {
                journal,
                ..FakeVcs::new(&root)
            },
            forge: FakeForge::default(),
            layout: Layout::new(base.join("w")).expect("absolute"),
            exe: "/bin/agent".into(),
            own: None,
            dir,
        }
    }

    pub fn svc(&self) -> Services<'_> {
        Services {
            vcs: &self.vcs,
            forge: &self.forge,
            host: &self.host,
            store: &self.store,
            harnesses: &self.harnesses,
            layout: &self.layout,
            exe: &self.exe,
            own: self.own.as_ref(),
            attachment: Attachment::Window,
        }
    }

    /// Its paths go when the directory given with it is dropped.
    pub fn into_backend(self) -> (Backend, tempfile::TempDir) {
        let backend = Backend {
            vcs: Box::new(self.vcs),
            forge: Box::new(self.forge),
            host: Box::new(self.host),
            store: Box::new(self.store),
            harnesses: Box::new(self.harnesses),
            config: Box::new(MemConfigFile::default()),
            layout: self.layout,
            exe: self.exe,
            own: self.own,
            attachment: Attachment::Window,
        };
        (backend, self.dir)
    }

    pub fn harness(&self) -> &dyn Harness {
        &self.harnesses.0
    }

    /// Registers a harness called `id` beside the default one.
    pub fn add_harness(&mut self, id: &str) -> HarnessId {
        let id: HarnessId = id.parse().expect("parses");
        let journal = self.journal().clone();
        let other = FakeHarness::with(journal).with_id(id.clone());
        self.harnesses.1.push(other);
        id
    }

    pub fn journal(&self) -> &Journal {
        &self.host.journal
    }

    pub fn add_session(&self, name: &str, status: SessionStatus) {
        self.host.sessions.lock().expect("lock").push(SessionInfo {
            name: name.parse().expect("parses"),
            status,
            identity: Identity::Unidentified,
        });
    }

    /// `name`'s session is live, and was launched in `cwd` if that is known.
    pub fn launched_in(&self, name: &str, cwd: Option<&Path>) {
        for session in self.host.sessions.lock().expect("lock").iter_mut() {
            if session.name.as_str() == name {
                let cwd = cwd.map(Path::to_path_buf);
                session.status = SessionStatus::Live { cwd };
            }
        }
    }

    pub fn existing_worktree(&self, name: &str) -> AgentWorktree {
        let wt = self
            .layout
            .worktree(&self.vcs.root, name.parse().expect("parses"));
        self.vcs
            .add_worktree(&self.vcs.root, &wt, &WorktreeStart::DefaultBase(Base::Head))
            .expect("succeeds");
        wt
    }

    /// The empty folder of the agent with no repo `name`.
    pub fn own_folder(&self, name: &str) -> OwnFolder {
        let folder = self.layout.own_folder(name.parse().expect("parses"));
        std::fs::create_dir_all(folder.path()).expect("creates");
        folder
    }

    /// A git repo at `path` with `work` in it, or that git can't read.
    pub fn nested(&self, path: PathBuf, work: Option<Work>) {
        std::fs::create_dir_all(path.join(".git")).expect("creates");
        self.vcs.nested.lock().expect("lock").insert(path, work);
    }

    /// `name` has a record, and was never launched.
    pub fn records(&self, name: &str) {
        self.store.records.lock().expect("lock").insert(
            name.parse().expect("parses"),
            AgentRecord::new(self.harness().id().clone(), None),
        );
    }

    /// An agent with a record, a live session launched in its worktree and an
    /// activity.
    pub fn agent(&self, name: &str, doing: Doing) -> Startable {
        let wt = self.existing_worktree(name);
        let session: SessionName = name.parse().expect("parses");
        self.records(name);
        let cwd = Some(wt.path().to_path_buf());
        self.add_session(name, SessionStatus::Live { cwd });
        let event = match doing {
            Doing::Idle => MainEvent::Finished {
                summary: None,
                running: Vec::new(),
                commands: crate::activity::CommandListing::Unknown,
            },
            Doing::Working => MainEvent::Prompted(Input::User("go".into())),
        };
        self.store.activities.lock().expect("lock").insert(
            session,
            Activity::next(None, Reported::main(event), SystemTime::UNIX_EPOCH),
        );
        HostedWorktree::admit(NAME_LIMIT, wt)
            .expect("admitted")
            .into()
    }

    /// `name` has background commands running, as `(id, command line)`, each
    /// listed a minute ago and still.
    pub fn runs_commands(&self, name: &str, commands: &[(&str, &str)]) {
        let listed: Vec<_> = commands
            .iter()
            .map(|(id, line)| crate::activity::ListedCommand {
                id: id.parse().expect("a visible id"),
                command: line.parse().expect("a visible command"),
                description: None,
            })
            .collect();
        let session: SessionName = name.parse().expect("parses");
        let mut activities = self.store.activities.lock().expect("lock");
        let activity = activities.remove(&session).expect("an agent with activity");
        activities.insert(
            session,
            crate::activity::testing::with_commands(
                activity,
                &listed,
                std::time::Duration::from_secs(240),
                SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000),
            ),
        );
    }

    /// `name` was last launched into a conversation of its own.
    pub fn converses(&self, name: &str) {
        let at = TranscriptRef::new(format!("/t/{name}"));
        self.store.records.lock().expect("lock").insert(
            name.parse().expect("parses"),
            AgentRecord::new(self.harness().id().clone(), None).launched_into(at),
        );
    }

    /// `name` is given a prompt and starts working.
    pub fn prompts(&self, name: &str) {
        let session: SessionName = name.parse().expect("parses");
        let mut activities = self.store.activities.lock().expect("lock");
        let previous = activities.remove(&session).expect("an agent with activity");
        let next = Activity::next(
            Some(previous),
            Reported::main(MainEvent::Prompted(Input::User("again".into()))),
            SystemTime::UNIX_EPOCH,
        );
        activities.insert(session, next);
    }

    /// `name` asks the user a question.
    pub fn asks(&self, name: &str) {
        let session: SessionName = name.parse().expect("parses");
        let mut activities = self.store.activities.lock().expect("lock");
        let previous = activities.remove(&session).expect("an agent with activity");
        let next = Activity::next(
            Some(previous),
            Reported::main(MainEvent::Common(crate::activity::Common::Asked {
                question: "which one".into(),
                about: crate::activity::About::Unknown,
            })),
            SystemTime::UNIX_EPOCH,
        );
        activities.insert(session, next);
    }

    /// An agent whose session exited.
    pub fn exited(&self, name: &str) -> Startable {
        let at = self.agent(name, Doing::Idle);
        let session: SessionName = name.parse().expect("parses");
        self.host
            .sessions
            .lock()
            .expect("lock")
            .retain(|s| s.name != session);
        self.add_session(name, SessionStatus::Exited { cwd: None });
        at
    }

    /// An agent whose session exited, leaving a harness process running.
    pub fn ghost(&self, name: &str, lurking: Lurking) -> Startable {
        let at = self.exited(name);
        self.harnesses.0.lurk(at.cwd(), lurking);
        at
    }
}

impl Default for World {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_start_of_a_session_is_left_alone() {
        let w = World::new();
        w.agent("fix", Doing::Idle);
        let fix: SessionName = "fix".parse().expect("parses");
        another_start_is_left_alone(&w.host, &fix);
    }
}
