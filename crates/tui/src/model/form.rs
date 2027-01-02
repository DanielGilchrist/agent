use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use agent_core::discover::{Searched, by_name};
use agent_core::model::{Entry, EntryKind, EntryState, RepoKey, Revival, Snapshot, Startable};
use agent_core::names::{
    AgentName, BranchName, Checkout, HarnessId, NameError, NameLimit, Prompt, PullRequest,
    SessionName, Title,
};
use agent_core::paths::{AgentWorktree, RepoRoot, Typed, typed_path_from};
use agent_core::predecessor::Predecessor;

use super::{Model, Ticket};
use crate::cause::Cause;
use crate::folders::{PathField, place_of};
use crate::harnesses::HarnessFields;
use crate::in_flight::{InFlight, Underway};
use crate::typed::{Choice, Line};

/// How long the prompt must be still before the model is asked.
pub const NAMING_DEBOUNCE: Duration = Duration::from_millis(900);

/// Prompts this short are named from their words. Asking isn't worth it.
const NAMING_MIN_WORDS: usize = 3;

/// Case-insensitive subsequence match. Returns matched byte offsets.
pub fn fuzzy_match(query: &str, text: &str) -> Option<Vec<usize>> {
    let mut indices = Vec::new();
    let mut chars = text
        .char_indices()
        .map(|(i, c)| (i, c.to_ascii_lowercase()));
    for q in query.chars().map(|c| c.to_ascii_lowercase()) {
        let (i, _) = chars.by_ref().find(|(_, c)| *c == q)?;
        indices.push(i);
    }
    Some(indices)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Task,
    Name,
    Repo,
    Harness,
}

impl Field {
    pub fn next_for(self, fields: HarnessFields) -> Self {
        match (self, fields) {
            (Self::Task, _) => Self::Name,
            (Self::Name, _) => Self::Repo,
            (Self::Repo, HarnessFields::Included) => Self::Harness,
            (Self::Repo, HarnessFields::Omitted) | (Self::Harness, _) => Self::Task,
        }
    }

    pub fn previous_for(self, fields: HarnessFields) -> Self {
        match (self, fields) {
            (Self::Task, HarnessFields::Included) => Self::Harness,
            (Self::Task, HarnessFields::Omitted) | (Self::Harness, _) => Self::Repo,
            (Self::Name, _) => Self::Task,
            (Self::Repo, _) => Self::Name,
        }
    }
}

/// Where a new agent's worktree comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoChoice {
    Known(RepoRoot),
    /// A typed path, resolved to its repo by the worker.
    Path(PathBuf),
}

/// What the repo field currently resolves to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoInput {
    /// Nothing typed or chosen: the repo selected when the form opened.
    Default(Option<RepoRoot>),
    /// A typed path whose directory the worker hasn't been heard on yet.
    Checking(PathBuf),
    /// A typed path to a directory, absolute.
    Path(PathBuf),
    /// A typed path to nothing.
    Missing(PathBuf),
    /// The repo chosen for what is typed, or None while nothing matches.
    Search(Option<RepoRoot>),
    /// `~user/...`, which isn't supported.
    Unsupported,
}

impl RepoInput {
    /// A typed `path`, as far as `checked` says whether it is a directory.
    fn typed(path: PathBuf, checked: &DirCheck) -> Self {
        match checked {
            DirCheck::Answered { path: of, found } if *of == path => match found {
                Found::Dir => Self::Path(path),
                Found::Nothing => Self::Missing(path),
            },
            DirCheck::Unasked | DirCheck::Asked(_) | DirCheck::Answered { .. } => {
                Self::Checking(path)
            }
        }
    }

    /// Why this input names no repo: still being looked at, or nothing.
    fn blocked(&self) -> Blocked {
        match self {
            Self::Checking(_) => Blocked::Checking,
            Self::Default(_)
            | Self::Path(_)
            | Self::Missing(_)
            | Self::Search(_)
            | Self::Unsupported => Blocked::NoRepo,
        }
    }

    pub fn choice(&self) -> Option<RepoChoice> {
        match self {
            Self::Default(root) | Self::Search(root) => root.clone().map(RepoChoice::Known),
            Self::Path(path) => Some(RepoChoice::Path(path.clone())),
            Self::Checking(_) | Self::Missing(_) | Self::Unsupported => None,
        }
    }
}

/// What ⏎ would do with the typed name, decided once per edit or refresh so
/// what the form shows is what submitting does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NameCheck {
    Empty,
    TooLong {
        over: std::num::NonZeroUsize,
        limit: usize,
    },
    Invalid(String),
    /// The session the TUI runs in.
    Own,
    /// A repo's main checkout without a session. Start it from the list.
    MainCheckout(AgentName),
    /// An agent that is being restarted, moved or removed has the name, will
    /// have it, or is on the branch to check out.
    Busy(SessionName, Underway),
    /// Something listed has the name in another case.
    OtherCase(SessionName),
    /// Running: ⏎ shows it and types the task in.
    Live {
        name: AgentName,
    },
    /// Exited: ⏎ resurrects it, which can't carry a task.
    Exited {
        name: AgentName,
    },
    /// An agent worktree or folder with no session: ⏎ starts it with the task.
    Idle {
        name: AgentName,
        at: Startable,
    },
    Free(AgentName),
}

impl NameCheck {
    fn of(
        text: &str,
        limit: NameLimit,
        snapshot: Option<&Snapshot>,
        own: Option<&SessionName>,
        in_flight: &InFlight,
    ) -> Self {
        use agent_core::model::EntryKind;
        if text.is_empty() {
            return Self::Empty;
        }
        let Ok(name) = text.parse::<AgentName>() else {
            let bad = invalid_chars(text)
                .into_iter()
                .next()
                .map_or(' ', |(_, c)| c);
            return Self::Invalid(format!("'{bad}' not allowed: letters, digits, . - _"));
        };
        let host = match limit.admit(name.session()) {
            Ok(host) => host,
            Err(NameError::TooLong { over, limit, .. }) => {
                return Self::TooLong { over, limit };
            }
            Err(other) => return Self::Invalid(other.to_string()),
        };
        let session = host.session();
        if own == Some(session) {
            return Self::Own;
        }
        if let Some(underway) = in_flight.underway(session) {
            return Self::Busy(session.clone(), underway);
        }
        let Some((_, entry)) = snapshot.and_then(|s| s.entry(session)) else {
            if let Some(other) = snapshot.and_then(|s| s.namesake(name.as_str())) {
                return Self::OtherCase(other.name().clone());
            }
            let busy = in_flight.namesake(name.as_str());
            let busy = busy.and_then(|busy| Some((busy.clone(), in_flight.underway(busy)?)));
            return busy.map_or(Self::Free(name), |(busy, underway)| {
                Self::Busy(busy, underway)
            });
        };
        match (entry.kind(), entry.state()) {
            (_, EntryState::Live) => Self::Live { name },
            (_, EntryState::Exited(Revival::Resurrect)) => Self::Exited { name },
            (
                EntryKind::Agent { .. } | EntryKind::NoRepo { .. },
                EntryState::Idle(at) | EntryState::Exited(Revival::Restart(at)),
            ) => Self::Idle { name, at },
            (
                EntryKind::Main { .. } | EntryKind::Adopted { .. } | EntryKind::Orphan { .. },
                EntryState::Exited(Revival::Restart(_)) | EntryState::Idle(_),
            ) => Self::MainCheckout(name),
            (_, EntryState::Unhostable(why)) => Self::Invalid(why.to_string()),
        }
    }
}

/// Where the new-agent form is with its submission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    Editing,
    /// Waiting for `launch`'s result, which activates the agent. The form
    /// shows `launch` as it was submitted, whatever refreshes say since.
    Submitting {
        ticket: Ticket,
        launch: Launchable,
    },
}

/// What ⏎ in the form does, decided in `refresh` from the name check, the
/// prompt and the repo, so the form shows exactly what submitting does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Submission {
    Ready(Launchable),
    Blocked(Blocked),
}

/// Something the form can launch, carried out as decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Launchable {
    Create {
        name: AgentName,
        repo: RepoChoice,
        task: Option<Prompt>,
    },
    /// [`Self::Create`], for an agent that goes on from `from`.
    Continue {
        name: AgentName,
        repo: RepoChoice,
        task: Option<Prompt>,
        from: Predecessor,
    },
    /// Running: attach, typing the prompt in if there is one.
    Attach {
        name: AgentName,
        task: Option<Prompt>,
    },
    /// Exited: resurrect it. A prompt can't be typed into a dead session.
    Resurrect(AgentName),
    /// An idle worktree: start it with the prompt.
    Start { at: Startable, task: Option<Prompt> },
    /// A branch or pull request to review: its worktree is created or
    /// found by the branch, so the agent reached may be named otherwise.
    Checkout {
        name: AgentName,
        naming: CheckoutNaming,
        repo: RepoChoice,
        target: Checkout,
    },
}

/// Who names a checkout's agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckoutNaming {
    /// The form: the name typed, or suggested from what it knew.
    Form,
    /// The launch, from the pull request's branch it looks up anyway: the
    /// form's `pr-N` only stood in while GitHub hadn't said.
    Branch,
}

impl Launchable {
    pub fn session(&self) -> SessionName {
        match self {
            Self::Create { name, .. }
            | Self::Continue { name, .. }
            | Self::Attach { name, .. }
            | Self::Resurrect(name)
            | Self::Checkout { name, .. } => name.session(),
            Self::Start { at, .. } => at.name(),
        }
    }

    /// What ⏎ does, as a verb.
    pub fn verb(&self) -> &'static str {
        match self {
            Self::Create { .. } | Self::Continue { .. } => "create",
            Self::Attach { task: Some(_), .. } => "attach + send",
            Self::Attach { task: None, .. } => "attach",
            Self::Resurrect(_) => "resurrect",
            Self::Start { .. } => "start",
            Self::Checkout { .. } => "check out",
        }
    }

    /// What's happening while it runs.
    pub fn progress(&self) -> &'static str {
        match self {
            Self::Create { .. } | Self::Continue { .. } => "creating",
            Self::Attach { .. } => "attaching to",
            Self::Resurrect(_) => "resurrecting",
            Self::Start { .. } => "starting",
            Self::Checkout { .. } => "checking out",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Blocked {
    /// The name check says why.
    Name,
    /// No name is typed, and what the form names an agent after gives none.
    NoName,
    /// Nothing is typed in the first field to go by.
    Empty(FirstField),
    Prompt(String),
    /// Not a branch name or a pull request link.
    Target(String),
    /// The name is an agent on another branch (`None`: a detached HEAD),
    /// so the checkout can't attach to it.
    OnAnotherBranch(Option<BranchName>),
    /// The name is an agent in another repo, whose branches are its own.
    InAnotherRepo(RepoKey),
    NoRepo,
    /// The typed repo path is still being looked at.
    Checking,
    /// Exited, with a prompt that couldn't be delivered.
    ExitedWithPrompt,
    /// The name is an agent's, and only a new one can continue another.
    NotNew,
}

impl Blocked {
    /// Why ⏎ didn't submit, unless the form already shows it.
    pub fn reason(&self) -> Option<String> {
        match self {
            Self::Name
            | Self::Empty(FirstField::Prompt)
            | Self::OnAnotherBranch(_)
            | Self::InAnotherRepo(_)
            | Self::NoRepo
            | Self::NotNew => None,
            Self::Empty(FirstField::Target) => Some("type a branch, or a GitHub PR link".into()),
            Self::NoName => Some("type a name".into()),
            Self::Prompt(why) => Some(format!("prompt: {why}")),
            Self::Target(why) => Some(why.clone()),
            Self::Checking => Some("still looking for that directory".into()),
            Self::ExitedWithPrompt => Some(
                "it exited, so the prompt can't be typed in. Clear it to resurrect, then send it"
                    .into(),
            ),
        }
    }
}

impl Submission {
    /// Whether what the form names is there already, so the repo isn't used.
    pub fn goes_to_existing(&self) -> bool {
        matches!(
            self,
            Self::Ready(
                Launchable::Attach { .. } | Launchable::Resurrect(_) | Launchable::Start { .. }
            ) | Self::Blocked(Blocked::ExitedWithPrompt)
        )
    }

    /// A checkout needs a target and a repo. A name that already exists
    /// is still a checkout when its agent is on the branch (the worker
    /// attaches), and refused here when the snapshot shows it isn't. For a
    /// pull request the branch is only known once the forge answers.
    fn checkout(
        check: &NameCheck,
        naming: CheckoutNaming,
        target: &str,
        repo: &RepoInput,
        snapshot: Option<&Snapshot>,
    ) -> Self {
        let target = match target.trim() {
            "" => return Self::missing(repo, Blocked::Empty(FirstField::Target)),
            text => match text.parse::<Checkout>() {
                Ok(target) => target,
                Err(why) => return Self::Blocked(Blocked::Target(why.to_string())),
            },
        };
        let name = match check {
            NameCheck::Free(name) => name,
            NameCheck::Live { name, .. }
            | NameCheck::Exited { name, .. }
            | NameCheck::Idle { name, .. } => {
                let existing = snapshot.and_then(|s| s.entry(&name.session()));
                let chosen = match repo.choice() {
                    Some(RepoChoice::Known(root)) => Some(root),
                    Some(RepoChoice::Path(_)) | None => None,
                };
                if let (Some((in_repo, _)), Some(chosen)) = (existing, chosen)
                    && in_repo.key().root() != Some(&chosen)
                {
                    return Self::Blocked(Blocked::InAnotherRepo(in_repo.key().clone()));
                }
                let head = existing.and_then(|(_, e)| e.head());
                if let (Checkout::Branch(branch), Some(head)) = (&target, head)
                    && head.branch() != Some(branch)
                {
                    return Self::Blocked(Blocked::OnAnotherBranch(head.branch().cloned()));
                }
                name
            }
            NameCheck::Empty => return Self::missing(repo, Blocked::NoName),
            NameCheck::TooLong { .. }
            | NameCheck::Invalid(_)
            | NameCheck::Own
            | NameCheck::MainCheckout(_)
            | NameCheck::Busy(..)
            | NameCheck::OtherCase(_) => return Self::Blocked(Blocked::Name),
        };
        match repo.choice() {
            Some(repo) => Self::Ready(Launchable::Checkout {
                name: name.clone(),
                naming,
                repo,
                target,
            }),
            None => Self::Blocked(repo.blocked()),
        }
    }

    /// Blocked by the repo, and by `what` once there is one.
    fn missing(repo: &RepoInput, what: Blocked) -> Self {
        Self::Blocked(repo.choice().map_or_else(|| repo.blocked(), |_| what))
    }

    fn typed_prompt(task: &str) -> Result<Option<Prompt>, String> {
        match task.trim() {
            "" => Ok(None),
            _ => task.parse::<Prompt>().map(Some).map_err(|e| e.to_string()),
        }
    }

    /// A new agent that goes on from `from`, under a name no agent has.
    fn continuing(check: &NameCheck, task: &str, repo: &RepoInput, from: &Predecessor) -> Self {
        let task = match Self::typed_prompt(task) {
            Ok(task) => task,
            Err(why) => return Self::Blocked(Blocked::Prompt(why)),
        };
        match check {
            NameCheck::Free(name) => match repo.choice() {
                Some(repo) => Self::Ready(Launchable::Continue {
                    name: name.clone(),
                    repo,
                    task,
                    from: from.clone(),
                }),
                None => Self::Blocked(repo.blocked()),
            },
            NameCheck::Live { .. } | NameCheck::Exited { .. } | NameCheck::Idle { .. } => {
                Self::Blocked(Blocked::NotNew)
            }
            NameCheck::Empty => Self::missing(repo, Blocked::NoName),
            NameCheck::TooLong { .. }
            | NameCheck::Invalid(_)
            | NameCheck::Own
            | NameCheck::MainCheckout(_)
            | NameCheck::Busy(..)
            | NameCheck::OtherCase(_) => Self::Blocked(Blocked::Name),
        }
    }

    fn of(check: &NameCheck, task: &str, repo: &RepoInput) -> Self {
        match (check, Self::typed_prompt(task)) {
            (_, Err(why)) => Self::Blocked(Blocked::Prompt(why)),
            (NameCheck::Free(name), Ok(task)) => match repo.choice() {
                Some(repo) => Self::Ready(Launchable::Create {
                    name: name.clone(),
                    repo,
                    task,
                }),
                None => Self::Blocked(repo.blocked()),
            },
            (NameCheck::Live { name, .. }, Ok(task)) => Self::Ready(Launchable::Attach {
                name: name.clone(),
                task,
            }),
            (NameCheck::Exited { .. }, Ok(Some(_))) => Self::Blocked(Blocked::ExitedWithPrompt),
            (NameCheck::Exited { name, .. }, Ok(None)) => {
                Self::Ready(Launchable::Resurrect(name.clone()))
            }
            (NameCheck::Idle { at, .. }, Ok(task)) => Self::Ready(Launchable::Start {
                at: at.clone(),
                task,
            }),
            (NameCheck::Empty, Ok(None)) => Self::missing(repo, Blocked::Empty(FirstField::Prompt)),
            (NameCheck::Empty, Ok(Some(_))) => Self::missing(repo, Blocked::NoName),
            (
                NameCheck::TooLong { .. }
                | NameCheck::Invalid(_)
                | NameCheck::Own
                | NameCheck::MainCheckout(_)
                | NameCheck::Busy(..)
                | NameCheck::OtherCase(_),
                Ok(_),
            ) => Self::Blocked(Blocked::Name),
        }
    }
}

/// Where the suggested name came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NameSource {
    Link,
    PullRequest(PrBranch),
    Words,
    /// The words of the task of the agent it continues.
    Task,
    Model,
    Branch,
    /// The agent a submit of the form made and couldn't start.
    Made,
}

/// The name used when none is typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameSuggestion {
    pub name: String,
    pub source: NameSource,
}

/// How far the form has got finding a linked pull request's branch,
/// which names the agent `pr-N-<branch>` once found and `pr-N` until then.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrBranch {
    Asking,
    Found,
    Failed(Cause),
}

/// Asking GitHub for the branch of the pull request the form links. Each
/// state names its pull request, so one for a link since edited away is
/// never read as the current link's.
#[derive(Debug, Clone, Default)]
pub enum HeadLookup {
    #[default]
    Unasked,
    Asking {
        pr: PullRequest,
        ticket: Ticket,
    },
    Found {
        pr: PullRequest,
        head: agent_core::pulls::PullRequestHead,
    },
    Failed {
        pr: PullRequest,
        why: Cause,
    },
}

impl HeadLookup {
    pub fn pull_request(&self) -> Option<&PullRequest> {
        match self {
            Self::Unasked => None,
            Self::Asking { pr, .. } | Self::Found { pr, .. } | Self::Failed { pr, .. } => Some(pr),
        }
    }

    /// GitHub answered the lookup `ticket` asked. Kept only if it is still
    /// the one being waited for.
    pub fn answered(
        &mut self,
        ticket: Ticket,
        result: Result<agent_core::pulls::PullRequestHead, Cause>,
    ) {
        let Self::Asking { pr, ticket: asked } = self else {
            return;
        };
        if *asked != ticket {
            return;
        }
        let pr = pr.clone();
        *self = match result {
            Ok(head) => Self::Found { pr, head },
            Err(why) => Self::Failed { pr, why },
        };
    }

    /// The name for `pr`, given its `stub` name `pr-N`, from what this
    /// lookup found if it is about `pr`.
    fn name(&self, pr: &PullRequest, stub: AgentName, limit: NameLimit) -> (AgentName, PrBranch) {
        match self {
            Self::Found { pr: p, head } if p == pr => {
                match agent_core::naming::for_pull_request(pr.number, &head.branch, limit) {
                    Some(name) => (name, PrBranch::Found),
                    None => (stub, PrBranch::Found),
                }
            }
            Self::Failed { pr: p, why } if p == pr => (stub, PrBranch::Failed(why.clone())),
            Self::Unasked | Self::Asking { .. } | Self::Found { .. } | Self::Failed { .. } => {
                (stub, PrBranch::Asking)
            }
        }
    }
}

/// Which edit of the new-agent prompt a name suggestion answers, so a reply
/// to an older edit is dropped.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PromptEdit(u64);

impl PromptEdit {
    pub fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

/// Asking the harness's model for a name, debounced while the prompt is
/// being typed. `edit` identifies the prompt edit a reply belongs to.
#[derive(Debug, Clone, Default)]
pub struct Naming {
    pub edit: PromptEdit,
    pub state: NamingState,
}

#[derive(Debug, Clone, Default)]
pub enum NamingState {
    /// Nothing to ask: the prompt is short, linked, or not asked about yet.
    #[default]
    Idle,
    /// Ask once typing has paused until then.
    Due(Instant),
    Asking,
    /// The model's name for `prompt`.
    Answered {
        prompt: String,
        name: AgentName,
    },
}

/// What the form's first field is: a first prompt for a new agent, which can
/// continue one with no repo, or what to check out for review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormKind {
    New,
    Continue {
        from: Predecessor,
        /// The agent a submit of this form made and couldn't start.
        made: Option<AgentWorktree>,
    },
    Checkout,
}

/// What is typed in the form's first field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirstField {
    Prompt,
    Target,
}

impl FormKind {
    pub fn first_field(&self) -> FirstField {
        match self {
            Self::New | Self::Continue { .. } => FirstField::Prompt,
            Self::Checkout => FirstField::Target,
        }
    }
}

/// The new-agent form. `name` is what the user typed. When it's empty the
/// suggestion is used. `suggestion`, `check` and `repo_input` are derived
/// from the fields and the snapshot, and refreshed whenever either changes.
/// For a checkout, `task` holds the branch or pull request link.
#[derive(Debug, Clone)]
pub struct NewAgent {
    pub kind: FormKind,
    pub task: String,
    pub name: Line,
    pub repo: PathField,
    pub default_repo: Option<RepoRoot>,
    pub harness: Choice<HarnessId>,
    pub focus: Field,
    pub error: Option<Cause>,
    pub naming: Naming,
    pub head: HeadLookup,
    pub dir: DirCheck,
    pub phase: Phase,
}

/// What the worker has said about the directory the repo field's typed path
/// names, which only it may look at.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum DirCheck {
    #[default]
    Unasked,
    Asked(PathBuf),
    Answered {
        path: PathBuf,
        found: Found,
    },
}

/// What the worker found at a typed path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    Dir,
    Nothing,
}

impl DirCheck {
    /// Whether a reply for `path` is the one being waited for.
    pub fn awaits(&self, path: &Path) -> bool {
        matches!(self, Self::Asked(asked) if asked == path)
    }
}

/// What the form's fields mean against the current snapshot, worked out
/// whenever it's needed so it can't go stale. A suggestion never points at
/// an existing agent: it gets `-2`, `-3`… instead, so only a name the user
/// typed can attach to something.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Derived {
    pub suggestion: Option<NameSuggestion>,
    /// What ⏎ would name the agent: the typed name, or the suggestion.
    pub name: String,
    pub check: NameCheck,
    pub repo_input: RepoInput,
    /// What the first field names to check out, if it parses as one.
    pub target: Option<Checkout>,
    /// The first field mentions a GitHub link, which is live feedback
    /// worth giving even mid-word.
    pub link_pasted: bool,
    pub submission: Submission,
    pub repos: RepoRows,
}

/// The repos to choose from under the repo field, and which is chosen. None
/// where `↑↓` don't choose one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoRows {
    pub rows: Vec<RepoRoot>,
    pub at: Option<usize>,
}

impl RepoRows {
    fn of(matches: impl FnOnce() -> Vec<RepoRoot>, input: &RepoInput) -> Self {
        let (RepoInput::Default(chosen) | RepoInput::Search(chosen)) = input else {
            return Self::default();
        };
        let mut rows = matches();
        let at = chosen.as_ref().map(|chosen| place_of(&mut rows, chosen));
        Self { rows, at }
    }
}

impl NewAgent {
    pub fn new(kind: FormKind, default_repo: Option<RepoRoot>) -> Self {
        Self {
            kind,
            task: String::new(),
            name: Line::default(),
            repo: PathField::default(),
            default_repo,
            harness: Choice::default(),
            focus: Field::Task,
            error: None,
            naming: Naming::default(),
            head: HeadLookup::default(),
            dir: DirCheck::default(),
            phase: Phase::Editing,
        }
    }

    /// The form for continuing `from` in `repo`.
    pub fn continuing(from: Predecessor, repo: RepoRoot, now: Instant, limit: NameLimit) -> Self {
        let mut form = Self::new(FormKind::Continue { from, made: None }, Some(repo));
        form.name_from_text(now, limit);
        form
    }

    /// Whether `⏎` takes the repo and goes on to the first field, which is
    /// still empty.
    pub fn enter_goes_on(&self, submission: &Submission) -> bool {
        self.focus == Field::Repo && matches!(submission, Submission::Blocked(Blocked::Empty(_)))
    }

    /// The text the agent is named after, and where a name from its words is
    /// said to come from.
    pub fn named_after(&self) -> (&str, NameSource) {
        match &self.kind {
            FormKind::New | FormKind::Checkout => (&self.task, NameSource::Words),
            FormKind::Continue { from, .. } => (
                from.title.as_ref().map_or("", Title::as_str),
                NameSource::Task,
            ),
        }
    }

    pub fn prompt_changed(&mut self, now: Instant, limit: NameLimit) {
        match self.kind {
            FormKind::New | FormKind::Checkout => self.name_from_text(now, limit),
            FormKind::Continue { .. } => {}
        }
    }

    /// Drops any model answer for the text it was named after before and, if
    /// that is prose worth naming, asks again once typing pauses.
    fn name_from_text(&mut self, now: Instant, limit: NameLimit) {
        self.naming.edit = self.naming.edit.next();
        let (text, _) = self.named_after();
        let source = agent_core::naming::suggest(text, limit).map(|s| s.source);
        let words = text.split_whitespace().count();
        self.naming.state = match (&self.kind, source) {
            (FormKind::Checkout, _)
            | (
                _,
                Some(agent_core::naming::Source::Link | agent_core::naming::Source::PullRequest(_)),
            ) => NamingState::Idle,
            _ if words < NAMING_MIN_WORDS => NamingState::Idle,
            _ => NamingState::Due(now + NAMING_DEBOUNCE),
        };
    }

    /// The model replied for `edit`. Kept only if the prompt hasn't
    /// changed since.
    pub fn model_named(&mut self, edit: PromptEdit, name: Option<AgentName>) {
        if edit != self.naming.edit {
            return;
        }
        self.naming.state = match name {
            Some(name) => NamingState::Answered {
                prompt: self.named_after().0.to_owned(),
                name,
            },
            None => NamingState::Idle,
        };
    }

    /// The pull request whose branch names the agent, if the first field
    /// links one and nothing else names it first.
    pub fn linked_pull_request(&self, limit: NameLimit) -> Option<PullRequest> {
        use agent_core::naming::Source;
        match &self.kind {
            FormKind::Checkout => match self.task.trim().parse() {
                Ok(Checkout::PullRequest(pr)) => Some(pr),
                Ok(Checkout::Branch(_)) | Err(_) => None,
            },
            FormKind::New | FormKind::Continue { .. } => {
                match agent_core::naming::suggest(self.named_after().0, limit)?.source {
                    Source::PullRequest(pr) => Some(pr),
                    Source::Link | Source::Words => None,
                }
            }
        }
    }

    pub fn derive(&self, m: &Model) -> Derived {
        use agent_core::naming::for_checkout;
        let (snapshot, catalogue) = (m.snapshot(), m.catalogue.searched());
        let (own, limit) = (m.own_session.as_ref(), m.name_limit);
        let target = self.task.trim().parse::<Checkout>().ok();
        let suggestion = match &self.kind {
            FormKind::Checkout => target.as_ref().and_then(|target| {
                let stub = for_checkout(target, limit)?;
                let (name, source) = match target {
                    Checkout::Branch(_) => (stub, NameSource::Branch),
                    Checkout::PullRequest(pr) => {
                        let (name, found) = self.head.name(pr, stub, limit);
                        (name, NameSource::PullRequest(found))
                    }
                };
                Some(NameSuggestion {
                    name: name.to_string(),
                    source,
                })
            }),
            FormKind::Continue {
                made: Some(made), ..
            } => Some(NameSuggestion {
                name: made.name().to_string(),
                source: NameSource::Made,
            }),
            FormKind::New | FormKind::Continue { made: None, .. } => {
                self.suggest_from_text(snapshot, own, limit, &m.in_flight)
            }
        };
        let name = match (self.name.as_str(), &suggestion) {
            ("", Some(suggestion)) => suggestion.name.clone(),
            (typed, _) => typed.to_string(),
        };
        let mut repo_input = self.parse_repo(&m.start_dir, m.home.as_deref());
        // A pull request link names its repo, which wins over the selected
        // one while nothing is typed and exactly one repo has that name.
        if let (FormKind::Checkout, RepoInput::Default(_)) = (&self.kind, &repo_input)
            && let Some(Checkout::PullRequest(pr)) = &target
            && let Some(root) = named_repo(snapshot, catalogue, &pr.repo)
        {
            repo_input = RepoInput::Default(Some(root));
        }
        let check = self
            .busy_on_target(m, &repo_input)
            .unwrap_or_else(|| NameCheck::of(&name, limit, snapshot, own, &m.in_flight));
        let submission = match &self.kind {
            FormKind::New => Submission::of(&check, &self.task, &repo_input),
            // The agent this form made is started as any other that exists.
            FormKind::Continue {
                made: Some(made), ..
            } if name == made.name().as_str() && is_listed(snapshot, made) => {
                Submission::of(&check, &self.task, &repo_input)
            }
            FormKind::Continue { from, .. } => {
                Submission::continuing(&check, &self.task, &repo_input, from)
            }
            FormKind::Checkout => {
                let naming = match (self.name.as_str(), &suggestion) {
                    (
                        "",
                        Some(NameSuggestion {
                            source: NameSource::PullRequest(PrBranch::Asking | PrBranch::Failed(_)),
                            ..
                        }),
                    ) => CheckoutNaming::Branch,
                    _ => CheckoutNaming::Form,
                };
                Submission::checkout(&check, naming, &self.task, &repo_input, snapshot)
            }
        };
        let choosing = self.focus == Field::Repo
            && matches!(self.phase, Phase::Editing)
            && !submission.goes_to_existing();
        let repos = if choosing {
            let matches = || repo_matches(snapshot, catalogue, self.repo.text().trim());
            RepoRows::of(matches, &repo_input)
        } else {
            RepoRows::default()
        };
        Derived {
            suggestion,
            name,
            check,
            repo_input,
            target,
            link_pasted: self.task.contains("github.com"),
            submission,
            repos,
        }
    }

    /// The agent a checkout would find on its branch, whatever name is typed,
    /// while that is busy. The branch of a pull request is known once the
    /// forge answered.
    fn busy_on_target(&self, m: &Model, repo: &RepoInput) -> Option<NameCheck> {
        let FormKind::Checkout = self.kind else {
            return None;
        };
        let branch = match self.task.trim().parse().ok()? {
            Checkout::Branch(branch) => branch,
            Checkout::PullRequest(pr) => match &self.head {
                HeadLookup::Found { pr: found, head } if *found == pr => {
                    head.fetch(pr.number).branch()
                }
                _ => return None,
            },
        };
        let Some(RepoChoice::Known(root)) = repo.choice() else {
            return None;
        };
        let repo = m.snapshot()?.repo(&RepoKey::Root(root))?;
        let on_it = |entry: &&Entry| entry.head().is_some_and(|h| h.branch() == Some(&branch));
        let name = repo.entries().iter().find(on_it)?.name();
        Some(NameCheck::Busy(name.clone(), m.underway(name)?))
    }

    fn suggest_from_text(
        &self,
        snapshot: Option<&Snapshot>,
        own: Option<&SessionName>,
        limit: NameLimit,
        in_flight: &InFlight,
    ) -> Option<NameSuggestion> {
        use agent_core::naming::{Source, Suggestion, suggest};
        let (text, words_of) = self.named_after();
        let local = suggest(text, limit);
        let answer = match &self.naming.state {
            NamingState::Answered { prompt, name } if prompt == text => Some(name),
            _ => None,
        };
        match (local, answer) {
            (
                Some(Suggestion {
                    name,
                    source: Source::Link,
                }),
                _,
            ) => Some((name, NameSource::Link)),
            (
                Some(Suggestion {
                    name,
                    source: Source::PullRequest(pr),
                }),
                _,
            ) => {
                let (name, found) = self.head.name(&pr, name, limit);
                Some((name, NameSource::PullRequest(found)))
            }
            (_, Some(name)) => Some((name.clone(), NameSource::Model)),
            (Some(words), None) => Some((words.name, words_of)),
            (None, None) => None,
        }
        .map(|(name, source)| NameSuggestion {
            name: free_name(&name, limit, snapshot, own, in_flight),
            source,
        })
    }

    fn parse_repo(&self, start_dir: &Path, home: Option<&Path>) -> RepoInput {
        if let Some(chosen) = self.repo.chosen() {
            return RepoInput::Search(Some(chosen.clone()));
        }
        let text = self.repo.text().trim();
        if text.is_empty() {
            return RepoInput::Default(self.default_repo.clone());
        }
        match typed_path_from(text, start_dir, home) {
            Some(Typed::Path(path)) => RepoInput::typed(path, &self.dir),
            Some(Typed::Unsupported | Typed::NoHome) => RepoInput::Unsupported,
            None => RepoInput::Search(None),
        }
    }
}

/// What's left of `name` after `typed`, compared a character at a time
/// ignoring case, if it starts with that.
pub fn starting<'a>(name: &'a str, typed: &str) -> Option<&'a str> {
    let mut rest = name.chars();
    typed
        .chars()
        .all(|typed| rest.next().is_some_and(|c| same_letter(c, typed)))
        .then_some(rest.as_str())
}

pub fn same_letter(a: char, b: char) -> bool {
    a.to_lowercase().eq(b.to_lowercase())
}

/// `base`, or `base-2`, `base-3`… (trimmed to fit) if `base` is taken.
fn free_name(
    base: &AgentName,
    limit: NameLimit,
    snapshot: Option<&Snapshot>,
    own: Option<&SessionName>,
    in_flight: &InFlight,
) -> String {
    let taken = |name: &str| {
        own.is_some_and(|own| own.as_str().eq_ignore_ascii_case(name))
            || snapshot.is_some_and(|snapshot| snapshot.namesake(name).is_some())
            || in_flight.namesake(name).is_some()
    };
    if !taken(base.as_str()) {
        return base.to_string();
    }
    (2..100)
        .map(|n| {
            let suffix = format!("-{n}");
            let room = limit.bytes().saturating_sub(suffix.len());
            let stem = &base.as_str()[..base.as_str().len().min(room)];
            format!("{}{suffix}", stem.trim_end_matches(['-', '.', '_']))
        })
        .find(|candidate| !taken(candidate))
        .unwrap_or_else(|| base.to_string())
}

/// Whether the agent of that name is the one in `made`.
fn is_listed(snapshot: Option<&Snapshot>, made: &AgentWorktree) -> bool {
    snapshot
        .and_then(|snapshot| snapshot.entry(&made.name().session()))
        .is_some_and(|(_, entry)| match entry.kind() {
            EntryKind::Agent { worktree, .. } => worktree.at() == made,
            _ => false,
        })
}

/// The one repo, listed or in the catalogue, called exactly `name`.
fn named_repo(snapshot: Option<&Snapshot>, catalogue: &[Searched], name: &str) -> Option<RepoRoot> {
    let listed = snapshot
        .into_iter()
        .flat_map(|s| s.repos().iter().filter_map(|r| r.key().root()));
    let mut named = listed
        .chain(unlisted(snapshot, catalogue))
        .filter(|root| root.name() == name);
    match (named.next(), named.next()) {
        (Some(root), None) => Some(root.clone()),
        _ => None,
    }
}

/// Repos matching `query` by name: the snapshot's, then the catalogue's
/// that aren't in it, prefix matches first.
pub fn repo_matches(
    snapshot: Option<&Snapshot>,
    catalogue: &[Searched],
    query: &str,
) -> Vec<RepoRoot> {
    let query_lower = query.to_lowercase();
    let mut matches: Vec<RepoRoot> = snapshot
        .map(|s| {
            s.repos()
                .iter()
                .filter_map(|r| r.key().root())
                .filter(|root| fuzzy_match(query, &root.name()).is_some())
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    matches.extend(
        unlisted(snapshot, catalogue)
            .filter(|root| fuzzy_match(query, &root.name()).is_some())
            .cloned(),
    );
    matches.sort_by_key(|root| match_rank(&root.name(), &query_lower));
    matches
}

/// How well a name answers a lowercased query: an exact match, then a
/// prefix, then any other match. Stable sorts keep ties in list order.
pub fn match_rank(name: &str, query_lower: &str) -> u8 {
    let name = name.to_lowercase();
    if name == query_lower {
        0
    } else if name.starts_with(query_lower) {
        1
    } else {
        2
    }
}

/// The catalogue's repos the snapshot doesn't have.
pub fn unlisted<'a>(
    snapshot: Option<&'a Snapshot>,
    catalogue: &'a [Searched],
) -> impl Iterator<Item = &'a RepoRoot> + 'a {
    by_name(catalogue).into_iter().filter(move |root| {
        snapshot.is_none_or(|s| s.repo(&RepoKey::Root((*root).clone())).is_none())
    })
}

/// Byte offsets and characters that make `name` invalid, for highlighting.
pub fn invalid_chars(name: &str) -> Vec<(usize, char)> {
    name.char_indices()
        .filter(|&(i, c)| {
            let allowed = if i == 0 {
                c.is_ascii_alphanumeric()
            } else {
                c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')
            };
            !allowed
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_taken_in_another_case_is_numbered() {
        let own = "FIX".parse().expect("parses");
        let limit = agent_core::testing::NAME_LIMIT;
        let name = free_name(
            &"fix".parse().expect("parses"),
            limit,
            None,
            Some(&own),
            &InFlight::default(),
        );
        assert_eq!(name, "fix-2");
    }

    #[test]
    fn a_limit_shorter_than_the_numbered_suffix_gives_a_name_instead_of_panicking() {
        let taken: SessionName = "ab".parse().expect("parses");
        let limit = NameLimit::new(std::num::NonZeroUsize::new(1).expect("nonzero"));
        let name = free_name(
            &"ab".parse().expect("parses"),
            limit,
            None,
            Some(&taken),
            &InFlight::default(),
        );
        assert_eq!(name, "-2");
    }

    #[test]
    fn the_harness_field_is_passed_over_when_it_is_omitted() {
        assert_eq!(Field::Repo.next_for(HarnessFields::Omitted), Field::Task);
        assert_eq!(
            Field::Task.previous_for(HarnessFields::Omitted),
            Field::Repo
        );
        assert_eq!(
            Field::Repo.next_for(HarnessFields::Included),
            Field::Harness
        );
        assert_eq!(
            Field::Harness.next_for(HarnessFields::Included),
            Field::Task
        );
        assert_eq!(
            Field::Task.previous_for(HarnessFields::Included),
            Field::Harness
        );
    }
}
