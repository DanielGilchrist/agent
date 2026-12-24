use std::convert::Infallible;
use std::ffi::OsStr;
use std::io::{BufRead, IsTerminal, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use agent_core::activity::{Reported, TranscriptRef};
use agent_core::brand::{self, says};
use agent_core::command;
use agent_core::config::Config;
use agent_core::editor::{Editor, EditorError, Target};
use agent_core::model::{ListedSession, Presence, Removable};
use agent_core::names::{AgentName, BranchName, Checkout, Prompt, SessionName};
use agent_core::ops::{
    self, Backend, BackgroundFate, Consent, Deletes, Delivery, DoomedBranch, Hazard, Launch,
    OwnRemoval, Planned, Reached, RemovalPlan, Removed, Services, SessionRemoval,
};
use agent_core::paths::{self, Layout, RepoRoot, WorktreeState};
use agent_core::ports::{
    Attachment, Extent, Harness, HarnessId, Identity, LaunchId, Listing, Liveness, Rendering,
    SessionHost, SessionStatus, SurvivorState, Unlisting, WhenDown, Word,
};
use agent_core::process::LaunchSpec;
use agent_core::several::Several;
use agent_core::tenancy::ScratchFate;
use agent_git::{Git, GitHub};
use agent_harness::Registry;
use agent_native::Native;
use agent_session::RuntimeDir;
use agent_store::FsStore;
use anyhow::{Context, Result, bail};
use clap::{ArgGroup, Args, CommandFactory, FromArgMatches, Parser, Subcommand};
use update::Updated;

mod build;
mod completion;
mod lineage;
mod restart;
mod session;
mod update;

#[derive(Parser)]
#[command(
    name = command::APP,
    version = build::THIS.to_string(),
    about = "Coding agents in git worktrees, each in a session that outlives its terminal"
)]
struct Cli {
    /// Harness for new agents (e.g. claude)
    #[arg(long, global = true)]
    harness: Option<HarnessId>,

    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Open the TUI (the default)
    Tui,
    /// Attach to the session for the repo's main checkout, starting it if needed.
    ///
    /// Inside an agent worktree, attaches that agent instead, whatever --repo says. It waits up
    /// to 30 seconds for a harness it starts, and says why if that can't run. With no terminal to
    /// attach, it then returns
    Repo {
        /// The repo (defaults to the one containing the cwd)
        #[arg(long)]
        repo: Option<PathBuf>,
        /// Print `headless_session:`, `headless_cwd:` and a `headless_arg:` line per argument of
        /// the command that attaches, instead of attaching
        #[arg(long)]
        headless: bool,
    },
    /// Press a key to see whether it works as the leave key or an always-on chord in this
    /// terminal, and what to put in the config for it
    Keys {
        /// Say what a config key means and what collides with it, without a terminal
        #[arg(long, value_name = "KEY")]
        explain: Option<String>,
    },
    /// Print shell completions
    Completions {
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },
    /// List what a shell can offer for a word (used by the completion scripts)
    #[command(hide = true)]
    Complete {
        #[arg(value_enum)]
        kind: completion::CompleteKind,
        /// Follow each candidate with a tab and a note
        #[arg(long)]
        notes: bool,
        /// The repo to list branches of (defaults to the one containing the cwd)
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// Create or attach the agent <name>: its worktree and session.
    ///
    /// It waits up to 30 seconds for a harness it starts, and says why if that can't run. With no
    /// terminal to attach, it then returns
    #[command(group = ArgGroup::new("initial_prompt").args(["prompt", "seed", "no_prompt"]))]
    Attach {
        name: Attachable,
        /// First prompt for a new agent, or typed into a running one
        #[arg(short = 'e', long)]
        prompt: Option<Prompt>,
        /// Read the prompt from a file
        #[arg(long)]
        seed: Option<PathBuf>,
        /// Start without a prompt and without opening $EDITOR
        #[arg(long)]
        no_prompt: bool,
        /// Repo for a new worktree (defaults to the one containing the cwd)
        #[arg(long)]
        repo: Option<PathBuf>,
        /// Print `headless_session:`, `headless_cwd:` and a `headless_arg:` line per argument of
        /// the command that attaches, instead of attaching
        #[arg(long)]
        headless: bool,
    },
    /// Start an agent in the current folder, with no worktree, and attach it.
    ///
    /// It gets a name like `api-2`. It waits up to 30 seconds for the harness, and says why if
    /// that can't run. With no terminal to attach, it then returns
    Quick {
        /// Its first prompt, which may start with a hyphen
        #[arg(allow_hyphen_values = true, value_parser = quick_prompt)]
        prompt: Option<Prompt>,
        /// The folder (defaults to the cwd)
        #[arg(long = "in", value_name = "DIR", value_hint = clap::ValueHint::DirPath)]
        folder: Option<PathBuf>,
        /// Print `headless_session:`, `headless_cwd:` and a `headless_arg:` line per argument of
        /// the command that attaches, instead of attaching
        #[arg(long)]
        headless: bool,
    },
    /// Attach the worktree for <branch> or a GitHub PR link, creating it from a local or origin branch.
    ///
    /// It waits up to 30 seconds for a harness it starts, and says why if that can't run. With no
    /// terminal to attach, it then returns
    #[command(visible_alias = "co")]
    Checkout {
        branch: Checkout,
        /// Agent name (defaults to the branch's words, or pr-<number>-<branch's words>, cut to fit a session name)
        #[arg(long)]
        name: Option<AgentName>,
        #[arg(long)]
        repo: Option<PathBuf>,
        #[arg(long)]
        headless: bool,
    },
    /// Remove an agent's worktree and the branches it created, with its session and scratch
    /// directory unless they may belong to another agent.
    ///
    /// Agents started with quick inside the worktree are stopped and removed with it. An agent with
    /// no worktree only loses its session and scratch directory. With no name, it is the agent
    /// running this, refused in another agent's folder, or else the one the cwd is in,
    /// refused when several are there.
    /// A background session known to be its own is stopped too, and nothing is removed if that fails
    Rm {
        name: Option<SessionName>,
        /// Discard unmerged commits
        #[arg(short, long)]
        force: bool,
        /// Every agent worktree (asks first)
        #[arg(short, long, conflicts_with = "name")]
        all: bool,
        #[command(flatten)]
        handed_over: HandedOver,
    },
    /// Restart an agent's harness so it runs the installed version, then resume its
    /// conversation.
    ///
    /// With no name, it is the agent running this, refused in another agent's folder, or else the
    /// one the cwd is in. It waits up to 30 seconds for the harness to start, and says why if it
    /// can't. The session it is run in restarts in the background, and for that one it returns at
    /// once
    Restart {
        name: Option<SessionName>,
        /// Interrupt an agent that is working
        #[arg(short, long)]
        force: bool,
        /// Every agent
        #[arg(short, long, conflicts_with = "name")]
        all: bool,
        /// With --all, leave out the agents that are working
        #[arg(long, requires = "all", conflicts_with = "force")]
        idle: bool,
    },
    /// Replace this program with the newest published build, from the channel this one came from
    /// unless another is given
    Update(update::Wanted),
    /// List agents by repo
    Ls,
    /// Keep a repo listed in the TUI with nothing running in it (defaults to the cwd's)
    Add { path: Option<PathBuf> },
    /// Drop a repo from the list (defaults to the cwd's)
    Forget { path: Option<PathBuf> },
    /// List agent worktrees whose branch can be removed without losing work
    Merged {
        #[arg(short, long)]
        verbose: bool,
    },
    /// Print an agent's screen with ANSI styling
    Dump {
        name: SessionName,
        #[command(flatten)]
        reading: Reading,
    },
    /// Type a prompt into a running agent
    #[command(group = ArgGroup::new("input").args(["text", "file"]).required(true))]
    Prompt {
        name: SessionName,
        /// The message, which may start with a hyphen
        #[arg(allow_hyphen_values = true)]
        text: Option<Prompt>,
        #[arg(long)]
        file: Option<PathBuf>,
    },
    /// Pin an agent to the top of the TUI.
    ///
    /// With no name, it is the agent running this, refused in another agent's folder, or else the
    /// one the cwd is in
    Pin { name: Option<SessionName> },
    /// Unpin an agent.
    ///
    /// With no name, it is the agent running this, refused in another agent's folder, or else the
    /// one the cwd is in
    Unpin { name: Option<SessionName> },
    /// Run the harness for a session's pane (used in session records)
    #[command(hide = true)]
    Exec { name: SessionName },
    /// The session host and its client
    #[command(hide = true)]
    Session {
        #[command(subcommand)]
        command: session::SessionCmd,
    },

    /// What editor plugins ask of the hosts
    #[command(hide = true)]
    Plugin {
        #[command(subcommand)]
        command: PluginCmd,
    },

    /// Finish deleting removed worktrees
    #[command(hide = true)]
    Sweep { worktrees: Vec<PathBuf> },
}

/// A first prompt, unless it reads as a mistyped flag: a lone word such as
/// `--hedless`, or one with a value such as `--dir=my docs`.
fn quick_prompt(text: &str) -> Result<Prompt, String> {
    let mut words = text.split_whitespace();
    let first = words.next().unwrap_or_default();
    let has_value = first.starts_with("--") && first.contains('=');
    if first.starts_with('-') && (words.next().is_none() || has_value) {
        return Err("there is no such flag. To send it as a prompt, put a word before it".into());
    }
    text.parse().map_err(|why| format!("{why}"))
}

/// What an `rm` that runs in the background removes, as the one that started
/// it found it. A name could be another agent's by then.
#[derive(Args)]
struct HandedOver {
    #[arg(long, hide = true, conflicts_with_all = ["name", "all", "session"])]
    worktree: Option<PathBuf>,
    #[arg(long, hide = true, conflicts_with_all = ["name", "all"], requires = "launched")]
    session: Option<SessionName>,
    #[arg(long, hide = true, requires = "session", group = "launched")]
    launched_in: Option<PathBuf>,
    /// The host doesn't know where it was launched
    #[arg(long, hide = true, requires = "session", group = "launched")]
    launched_unknown: bool,
    /// Which start of the session it is, left out when the host doesn't say
    #[arg(long, hide = true, requires = "session")]
    launch: Option<String>,
    /// The record that says which start it is can't be read
    #[arg(long, hide = true, requires = "session", conflicts_with = "launch")]
    launch_unreadable: bool,
}

impl HandedOver {
    fn args(target: &Removable) -> Vec<&OsStr> {
        match target {
            Removable::Worktree(worktree) => {
                vec![OsStr::new("--worktree"), worktree.path().as_os_str()]
            }
            Removable::Session(ListedSession {
                name,
                cwd,
                identity,
            }) => {
                let mut args = vec![OsStr::new("--session"), OsStr::new(name.as_str())];
                match cwd {
                    Some(cwd) => args.extend([OsStr::new("--launched-in"), cwd.as_os_str()]),
                    None => args.push(OsStr::new("--launched-unknown")),
                }
                match identity {
                    Identity::Start(launch) => {
                        args.extend([OsStr::new("--launch"), OsStr::new(launch.as_str())]);
                    }
                    Identity::Unidentified => {}
                    Identity::Unreadable => args.push(OsStr::new("--launch-unreadable")),
                }
                args
            }
        }
    }

    fn target(self, svc: Services<'_>) -> Result<Option<Removable>> {
        if let Some(name) = self.session {
            let cwd = match (self.launched_in, self.launched_unknown) {
                (Some(cwd), _) => Some(cwd),
                (None, true) => None,
                (None, false) => bail!("where {name} was launched is missing"),
            };
            let identity = match (self.launch, self.launch_unreadable) {
                (Some(launch), _) => Identity::Start(LaunchId::new(launch)),
                (None, true) => Identity::Unreadable,
                (None, false) => Identity::Unidentified,
            };
            return Ok(Some(Removable::Session(ListedSession {
                name,
                cwd,
                identity,
            })));
        }
        let Some(path) = self.worktree else {
            return Ok(None);
        };
        let worktree = svc.layout.worktree_at(&path);
        let missing = || format!("{} isn't an agent worktree", path.display());
        Ok(Some(Removable::Worktree(worktree.with_context(missing)?)))
    }
}

/// What a dump reads of the terminal, as the flags that ask for it.
#[derive(Args)]
struct Reading {
    /// Include what scrolled off the top
    #[arg(long)]
    scrollback: bool,
    /// Print text only, with no styling
    #[arg(long)]
    plain: bool,
}

impl Reading {
    fn extent(&self) -> Extent {
        if self.scrollback {
            Extent::Scrollback
        } else {
            Extent::Visible
        }
    }

    fn rendering(&self) -> Rendering {
        if self.plain {
            Rendering::Plain
        } else {
            Rendering::Styled
        }
    }
}

#[derive(Subcommand)]
enum PluginCmd {
    /// The name of every live session, one per line, and with `--cwd` a tab
    /// and its directory when known
    Live {
        /// Ask each host where its sessions are, which is slower
        #[arg(long)]
        cwd: bool,
    },
    /// The command that attaches this terminal to a session, one argument per line
    Argv { name: SessionName },
    /// Answer a menu in a session with its numbered choice
    Choice {
        name: SessionName,
        #[arg(value_parser = clap::value_parser!(u8).range(1..=9))]
        number: u8,
    },
}

/// How long a host has to say which of its sessions are live.
const LIVE_WITHIN: std::time::Duration = std::time::Duration::from_secs(2);

fn plugin_command(svc: Services<'_>, command: PluginCmd) -> Result<()> {
    match command {
        PluginCmd::Live { cwd: false } => {
            for (name, liveness) in svc.host.liveness(LIVE_WITHIN)? {
                if liveness == Liveness::Live {
                    println!("{name}");
                }
            }
        }
        PluginCmd::Live { cwd: true } => {
            for session in svc.host.sessions()? {
                if let SessionStatus::Live { cwd } = session.status {
                    let cwd = cwd.map(|cwd| cwd.display().to_string()).unwrap_or_default();
                    println!("{}\t{cwd}", session.name);
                }
            }
        }
        PluginCmd::Argv { name } => {
            for arg in svc
                .host
                .attach(&name, Attachment::Window, WhenDown::Start)
                .argv()
            {
                println!("{}", arg.to_string_lossy());
            }
        }
        PluginCmd::Choice { name, number } => {
            svc.host.write(&name, format!("{number}\r").as_bytes())?;
        }
    }
    Ok(())
}

fn dump(svc: Services<'_>, name: &SessionName, reading: &Reading) -> Result<()> {
    let rendering = reading.rendering();
    let screen = svc.host.screen(name, reading.extent(), rendering)?;
    match rendering {
        Rendering::Styled => print!("{screen}"),
        Rendering::Plain => println!("{}", screen.replace("\r\n", "\n")),
    }
    Ok(())
}

/// `agent <args>` read by the grammar above, so a new global flag can't make
/// one command look like another.
fn read_as_cli(args: &[String]) -> Option<Cli> {
    let argv = std::iter::once(command::APP).chain(args.iter().map(String::as_str));
    Cli::try_parse_from(argv).ok()
}

/// Whether `agent <args>` opens the TUI.
fn runs_tui(args: &[String]) -> bool {
    read_as_cli(args).is_some_and(|cli| matches!(cli.command, None | Some(Cmd::Tui)))
}

/// Whether `agent <args>` removes or restarts agents, which may be others
/// than the one it is run in.
fn settles_agents(args: &[String]) -> bool {
    read_as_cli(args)
        .is_some_and(|cli| matches!(cli.command, Some(Cmd::Rm { .. } | Cmd::Restart { .. })))
}

/// Where a new agent's first prompt comes from.
enum Seed {
    Text(Prompt),
    File(PathBuf),
    /// Ask in $EDITOR when a new worktree is created interactively.
    Editor(Result<Editor, EditorError>),
    None,
}

impl Seed {
    fn from_args(
        prompt: Option<Prompt>,
        seed: Option<PathBuf>,
        no_prompt: bool,
        editor: Result<Editor, EditorError>,
    ) -> Self {
        match (prompt, seed, no_prompt) {
            (Some(prompt), _, _) => Self::Text(prompt),
            (None, Some(file), _) => Self::File(file),
            (None, None, true) => Self::None,
            (None, None, false) => Self::Editor(editor),
        }
    }
}

fn backend(attachment: Attachment) -> Result<Backend> {
    let layout = Layout::from_env()?;
    let store = FsStore::from_env()?;
    let exe = std::env::current_exe().context("locating this program")?;
    let exe = exe.canonicalize().unwrap_or(exe);
    let config = config()?;
    let host = Native::new(
        store.dir().to_path_buf(),
        RuntimeDir::from_env()?,
        exe.clone(),
        config.host.osc52,
        config.detach,
        runs_tui,
    );
    let own = host.own_session(&|name| std::env::var(name).ok());
    Ok(Backend {
        vcs: Box::new(Git),
        forge: Box::new(GitHub),
        host: Box::new(host),
        harnesses: Box::new(Registry::new(&paths::home()?, config.harnesses)?),
        store: Box::new(store),
        layout,
        exe,
        own,
        attachment,
    })
}

/// `$XDG_CONFIG_HOME/<name>/config.toml`, by the name the program is
/// installed under, where `$XDG_CONFIG_HOME` defaults
/// to `~/.config`.
fn config_path() -> Result<PathBuf> {
    let dir = match std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|d| d.is_absolute())
    {
        Some(dir) => dir,
        None => paths::home()?.join(".config"),
    };
    Ok(dir.join(command::installed()).join("config.toml"))
}

/// The config file's contents, or the defaults if there's no file.
fn config() -> Result<Config> {
    let path = config_path()?;
    match std::fs::read_to_string(&path) {
        Ok(text) => text
            .parse()
            .with_context(|| format!("in {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

fn cwd() -> Result<PathBuf> {
    std::env::current_dir().context("reading the current directory")
}

/// The repo session for `repo` or the cwd's repo. Inside an agent
/// worktree that agent is the one meant, whatever `--repo` says: callers
/// like the nvim plugin pass the main checkout with every command. A
/// stale directory under the worktrees root isn't an agent, so it falls
/// through.
fn repo_session(
    svc: Services<'_>,
    repo: Option<PathBuf>,
    frontend: Frontend,
    harness: &dyn Harness,
) -> Result<()> {
    if let Some((worktree, WorktreeState::Ready | WorktreeState::Initialising)) =
        svc.layout.enclosing_state(&cwd()?)
    {
        if repo.is_some() {
            eprintln!(
                "{me} repo: inside {}'s worktree, so --repo is ignored",
                worktree.name(),
                me = command::name()
            );
        }
        return finish(ops::attach_here(svc, &worktree, harness)?, frontend);
    }
    let repo = repo_arg(svc, repo)?.ok_or(ops::Error::NoRepo)?;
    finish(ops::open_repo(svc, &repo, harness)?, frontend)
}

fn add(svc: Services<'_>, path: Option<PathBuf>) -> Result<()> {
    let listed = ops::list_repo(svc, &dir_arg(path)?)?;
    let path = listed.repo.path().display();
    match listed.listing {
        Listing::Added => println!("{me} add: listed {path}", me = command::name()),
        Listing::AlreadyListed => {
            println!("{me} add: {path} is already listed", me = command::name());
        }
    }
    Ok(())
}

fn forget(svc: Services<'_>, path: Option<PathBuf>) -> Result<()> {
    let unlisted = ops::unlist_repo(svc, &dir_arg(path)?)?;
    let path = unlisted.repo.path().display();
    match unlisted.unlisting {
        Unlisting::Dropped => println!("{me} forget: unlisted {path}", me = command::name()),
        Unlisting::NotListed => println!("{me} forget: {path} wasn't listed", me = command::name()),
    }
    Ok(())
}

/// `path` made absolute against the cwd with its dots folded, so it
/// compares equal to how the list stores it, or the cwd itself.
fn dir_arg(path: Option<PathBuf>) -> Result<PathBuf> {
    let cwd = cwd()?;
    Ok(match path {
        Some(path) => paths::normalise(&cwd.join(path)),
        None => cwd,
    })
}

fn repo_arg(svc: Services<'_>, repo: Option<PathBuf>) -> Result<Option<RepoRoot>> {
    let dir = match repo {
        Some(repo) => repo,
        None => cwd()?,
    };
    Ok(ops::repo_for(svc, &dir)?)
}

fn infer_name(svc: Services<'_>, name: Option<SessionName>) -> Result<SessionName> {
    match name {
        Some(name) => Ok(name),
        None => Ok(ops::here(svc, &cwd()?)?.name()),
    }
}

fn read_prompt(file: &Path) -> Result<Prompt> {
    let text =
        std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
    text.parse()
        .with_context(|| format!("{} is empty", file.display()))
}

/// A prompt written in the editor, in a file that goes unless it is kept.
struct Written {
    prompt: Prompt,
    file: tempfile::TempPath,
}

impl Written {
    /// `why` it couldn't be sent, with where to find it.
    fn kept(self, why: &ops::Error) -> anyhow::Error {
        match self.file.keep() {
            Ok(path) => anyhow::anyhow!("{why}. The prompt is kept in {}", path.display()),
            Err(lost) => anyhow::anyhow!("{why}. The prompt couldn't be kept: {lost}"),
        }
    }
}

fn edit_prompt(name: &AgentName, editor: &Editor) -> Result<Option<Written>> {
    let file = tempfile::Builder::new()
        .prefix(&format!("{}-{name}-", command::APP))
        .suffix(".md")
        .tempfile()?;
    let ended = agent_term::hand_over(&mut editor.open(&cwd()?, &Target::File(file.path())))
        .with_context(|| format!("running {}", editor.program()))?;
    if !ended.success() {
        return Ok(None);
    }
    let file = file.into_temp_path();
    let prompt = std::fs::read_to_string(&file)?.parse().ok();
    Ok(prompt.map(|prompt| Written { prompt, file }))
}

/// Where a launched session ends up.
#[derive(Clone, Copy)]
enum Frontend {
    /// Print how to attach (`--headless`) for the caller to run.
    Headless,
    /// No terminal to attach (an LLM's shell, a script): start it detached.
    Detached,
    /// Attach this terminal.
    Foreground,
}

impl Frontend {
    fn from_flag(headless: bool) -> Self {
        match (headless, std::io::stdin().is_terminal()) {
            (true, _) => Self::Headless,
            (false, false) => Self::Detached,
            (false, true) => Self::Foreground,
        }
    }
}

/// Waits for a session that was just started to run its harness. One that
/// hasn't within the time can still be attached to, to see why.
fn finish(launch: Launch, frontend: Frontend) -> Result<()> {
    let (name, spec) = (launch.session.clone(), launch.spec.clone());
    if launch.delivery == Delivery::Injected {
        println!("{me}: sent the prompt to {name}", me = command::name());
    }
    if let (Frontend::Foreground, Word::Awaited(_)) = (frontend, &launch.word) {
        eprintln!("{me}: starting {name}", me = command::name());
    }
    let reached = launch.wait()?;
    match frontend {
        Frontend::Headless => headless(&name, &spec),
        Frontend::Detached => match reached {
            Reached::Running => {
                println!("{}", detached_message(&name));
                Ok(())
            }
            Reached::Late => Err(ops::Error::NotStartedYet(name).into()),
        },
        Frontend::Foreground => {
            let ended = agent_term::hand_over(&mut spec.command())
                .with_context(|| format!("running {}", spec.program().display()))?;
            if !ended.success() {
                bail!("{} exited with {ended}", spec.program().display());
            }
            Ok(())
        }
    }
}

/// Names the command, not the host's argv, which is quoted for one shell and
/// differs between hosts.
fn detached_message(session: &SessionName) -> String {
    format!(
        "{me}: {session} is running. Attach with `{me} attach {session}`",
        me = command::name()
    )
}

fn headless(name: &SessionName, spec: &LaunchSpec) -> Result<()> {
    let cwd = match spec.working_dir() {
        Some(dir) => dir.to_path_buf(),
        None => cwd()?,
    };
    print!("{}", headless_lines(name, &cwd, spec.argv())?);
    Ok(())
}

/// A `key:value` line for the session, its directory and each argument of
/// the command that starts it, which is for no shell in particular. A value
/// with a line break in it would read as two, so it is refused.
fn headless_lines<'a>(
    session: &SessionName,
    cwd: &'a Path,
    argv: impl Iterator<Item = &'a OsStr>,
) -> Result<String> {
    let mut lines = vec![format!("headless_session:{session}\n")];
    let fields = std::iter::once(("cwd", cwd.as_os_str())).chain(argv.map(|arg| ("arg", arg)));
    for (key, value) in fields {
        let value = value
            .to_str()
            .with_context(|| format!("{} isn't UTF-8", value.display()))?;
        if value.contains(['\n', '\r']) {
            bail!("{value:?} has a line break, which --headless can't print");
        }
        lines.push(format!("headless_{key}:{value}\n"));
    }
    Ok(lines.concat())
}

/// What `agent attach` is given: an agent, or a session that isn't one (a
/// repo's own, such as `.config`), which can only be reached, never created.
#[derive(Debug, Clone)]
enum Attachable {
    Agent(AgentName),
    Session(SessionName),
}

impl std::str::FromStr for Attachable {
    type Err = agent_core::names::NameError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.parse::<AgentName>() {
            Ok(name) => Ok(Self::Agent(name)),
            Err(agent_error) => s
                .parse::<SessionName>()
                .map(Self::Session)
                .map_err(|_| agent_error),
        }
    }
}

fn attach(
    svc: Services<'_>,
    name: &Attachable,
    seed: Seed,
    repo: Option<&RepoRoot>,
    frontend: Frontend,
    harness: &dyn Harness,
) -> Result<()> {
    let plan = match name {
        Attachable::Agent(agent) => ops::plan(svc, agent, repo)?,
        Attachable::Session(session) => ops::plan_session(svc, session)?,
    };
    let task = match (seed, frontend, plan.new_worktree()) {
        (Seed::Text(prompt), ..) => Some(prompt),
        (Seed::File(file), ..) => Some(read_prompt(&file)?),
        (Seed::Editor(editor), Frontend::Foreground, Some(worktree)) => {
            ops::check_startable(svc, &plan, harness)?;
            let Some(written) = edit_prompt(worktree.name(), &editor?)? else {
                println!("{me}: cancelled (empty prompt)", me = command::name());
                return Ok(());
            };
            let launch = ops::execute(svc, plan, Some(&written.prompt), harness)
                .map_err(|why| written.kept(&why))?;
            return finish(launch, frontend);
        }
        (Seed::Editor(_) | Seed::None, ..) => None,
    };
    let launch = ops::execute(svc, plan, task.as_ref(), harness)?;
    finish(launch, frontend)
}

fn consent(force: bool) -> Consent {
    if force {
        Consent::Discard
    } else {
        Consent::Clean
    }
}

/// ` and its branches a, b`, or nothing when it deletes none.
fn and_branches<'a>(branches: impl IntoIterator<Item = &'a BranchName>) -> String {
    let names: Vec<&str> = branches.into_iter().map(BranchName::as_str).collect();
    match names.as_slice() {
        [] => String::new(),
        [one] => format!(" and its branch {one}"),
        many => format!(" and its branches {}", many.join(", ")),
    }
}

/// ` and stopped its background session`, or nothing when none was.
fn and_background(background: &BackgroundFate) -> &'static str {
    match background {
        BackgroundFate::Stops(_) => " and stopped its background session",
        BackgroundFate::NoneFound | BackgroundFate::Unknown | BackgroundFate::Stays(_) => "",
    }
}

/// ` and its branches a, b, with c (working), d (exited) inside it`, or
/// nothing when only the worktree goes. An agent's background session is named
/// when it is working, since the agent can read as exited.
fn planned_too(deletes: Deletes<'_>) -> String {
    match deletes {
        Deletes::Agent {
            branches, inside, ..
        } => {
            let branches = branches.into_iter().flat_map(Several::iter);
            let inside = inside.iter().map(|agent| {
                let background = match agent.background() {
                    BackgroundFate::Stops(SurvivorState::Busy) => {
                        ", stops its working background session"
                    }
                    BackgroundFate::Stops(SurvivorState::Idle)
                    | BackgroundFate::NoneFound
                    | BackgroundFate::Unknown
                    | BackgroundFate::Stays(_) => "",
                };
                format!("{} ({}{background})", agent.name(), agent.seen())
            });
            format!(
                "{}{}",
                and_branches(branches.map(DoomedBranch::name)),
                with_inside(inside)
            )
        }
        Deletes::Session { .. } => String::new(),
    }
}

fn with_inside(agents: impl Iterator<Item = String>) -> String {
    let agents: Vec<String> = agents.collect();
    if agents.is_empty() {
        return String::new();
    }
    format!(", with {} inside it", agents.join(", "))
}

/// `Stopped the background sessions of a, b`, if any was.
fn stopped_inside(inside: &[SessionRemoval]) -> Option<String> {
    let stopped = |agent: &&SessionRemoval| matches!(agent.background(), BackgroundFate::Stops(_));
    let names = inside.iter().filter(stopped);
    let names: Vec<String> = names.map(|agent| agent.name().to_string()).collect();
    let what = match names.len() {
        0 => return None,
        1 => "session",
        _ => "sessions",
    };
    Some(format!(
        "Stopped the background {what} of {}",
        names.join(", ")
    ))
}

fn refuse_unless_forced(
    name: &SessionName,
    hazards: &[Hazard],
    deletes: Deletes<'_>,
    consent: Consent,
) -> Result<()> {
    if hazards.is_empty() || consent == Consent::Discard {
        return Ok(());
    }
    let why: Vec<String> = hazards.iter().map(ToString::to_string).collect();
    bail!(
        "refusing to remove {name}{}: {} (re-run with --force to discard)",
        planned_too(deletes),
        why.join(", ")
    );
}

fn remove(svc: Services<'_>, target: &Removable, consent: Consent) -> Result<String> {
    let plan = ops::plan_removal(svc, target.clone())?;
    remove_planned(svc, target, plan, consent)
}

/// Removes what `plan` says goes with `target`.
fn remove_planned(
    svc: Services<'_>,
    target: &Removable,
    plan: Planned<RemovalPlan, OwnRemoval>,
    consent: Consent,
) -> Result<String> {
    let plan = match plan {
        Planned::Own(own) => {
            let hazards = own.plan().hazards();
            let name = own.plan().name();
            refuse_unless_forced(&name, &hazards, own.plan().deletes(), consent)?;
            let needed = if hazards.is_empty() {
                Consent::Clean
            } else {
                Consent::Discard
            };
            return remove_own(&name, own.plan().deletes(), target, needed);
        }
        Planned::Elsewhere(plan) => plan,
    };
    let approved = match plan.approve() {
        Ok(approved) => approved,
        Err(hazardous) => {
            let plan = hazardous.plan();
            refuse_unless_forced(&plan.name(), &plan.hazards(), plan.deletes(), consent)?;
            hazardous.force()
        }
    };
    let removed = ops::remove(svc, approved)?;
    let mut said = match &removed {
        Removed::Session(session) => {
            let mut said = vec![
                format!(
                    "killed {}{}",
                    session.name(),
                    and_background(session.background())
                ),
                "It has no worktree to remove".to_string(),
            ];
            if *session.scratch() == ScratchFate::Goes {
                said.push("Its scratch directory is deleted".to_string());
            }
            said
        }
        Removed::Agent {
            worktree,
            branches,
            background,
            inside,
            warnings,
            ..
        } => {
            ops::spawn_sweep(svc, std::slice::from_ref(worktree))?;
            for warning in warnings {
                eprintln!("{me} rm: warning: {warning}", me = command::name());
            }
            let head = format!(
                "removed {}{}{}{}",
                worktree.name(),
                and_branches(branches),
                and_background(background),
                with_inside(inside.iter().map(|agent| agent.name().to_string())),
            );
            [head].into_iter().chain(stopped_inside(inside)).collect()
        }
    };
    said.extend(removed.left_behind());
    Ok(said.join(". "))
}

/// Runs `agent <args>` in a process that outlives this one: outside the
/// session's process group and without its name, so what it does to the
/// session doesn't end it. Its output is dropped.
fn detached_self(args: &[&OsStr]) -> Result<()> {
    Command::new(std::env::current_exe().context("finding this program")?)
        .args(args)
        .env_remove(agent_session::session_variable())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn()
        .with_context(|| {
            let args = args.join(OsStr::new(" "));
            format!("starting {} {}", command::name(), args.display())
        })?;
    Ok(())
}

/// Removing the session this runs in would kill the removal halfway, so
/// hand it to a detached `agent rm`.
fn remove_own(
    name: &SessionName,
    deletes: Deletes<'_>,
    target: &Removable,
    consent: Consent,
) -> Result<String> {
    let force = match consent {
        Consent::Clean => None,
        Consent::Discard => Some(OsStr::new("--force")),
    };
    let args = [OsStr::new("rm")].into_iter().chain(force);
    let args: Vec<&OsStr> = args.chain(HandedOver::args(target)).collect();
    detached_self(&args).context("starting the removal")?;
    Ok(format!(
        "removing {name}{} in the background. This session is about to end",
        planned_too(deletes)
    ))
}

/// Restarting the session this runs in would end the restart halfway, so
/// hand it to a detached `agent restart`, which reports a failure to the
/// error log since nobody is reading its output.
fn restart_own(name: &SessionName) -> Result<()> {
    let args = ["restart", name.as_str(), "--force"].map(OsStr::new);
    detached_self(&args).context("starting the restart")
}

/// Asks `question` and reads a line of the answer.
fn ask_line(question: &str) -> Result<String> {
    print!("{question}");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    Ok(answer.trim().to_string())
}

/// Works without the backend up to the point of installing, so a build that
/// can't read the state can still be replaced by one that can.
fn update_command(wanted: &update::Wanted) -> Result<()> {
    let program = match update::run(wanted.channel())? {
        Updated::Already => return Ok(()),
        Updated::Installed { program } => program,
    };
    let running = backend(Attachment::Window)
        .and_then(|backend| Ok(ops::snapshot(backend.services())?.0))
        .map(|snapshot| {
            snapshot
                .entries()
                .filter(|(_, e)| e.presence() == Some(Presence::Live))
                .count()
        });
    if matches!(running, Ok(0)) {
        return Ok(());
    }
    let me = command::name();
    println!(
        "{}",
        says("Agents that are running, and an open TUI, stay on the old build until restarted.")
    );
    let restart = std::io::stdin().is_terminal()
        && matches!(
            ask_line(&says("Restart the idle agents now? [y/N] "))?.as_str(),
            "y" | "Y" | "yes"
        );
    if !restart {
        println!("`{me} restart --all --idle` restarts the idle ones.");
        return Ok(());
    }
    let failed = Command::new(program)
        .arg0(me)
        .args(["restart", "--all", "--idle"])
        .exec();
    Err(failed).context("running the new build")
}

fn restart_command(svc: Services<'_>, target: restart::Target) -> Result<()> {
    let terminal = if std::io::stdin().is_terminal() {
        restart::Terminal::Attached
    } else {
        restart::Terminal::Absent
    };
    let mut ask = |question: &str| {
        ask_line(question).is_ok_and(|answer| matches!(answer.as_str(), "y" | "Y" | "yes"))
    };
    let mut console = restart::Console {
        terminal,
        out: &mut std::io::stdout(),
        err: &mut std::io::stderr(),
        ask: &mut ask,
        hand_over: &mut restart_own,
    };
    let done = match target {
        restart::Target::All(policy) => restart::all(svc, policy, &mut console),
        restart::Target::One(name, on_busy) => {
            let name = infer_name(svc, name)?;
            restart::one(svc, &name, on_busy, &mut console)
        }
    };
    if let (Err(e), restart::Terminal::Absent) = (&done, terminal) {
        svc.store
            .note(&format!("{me} restart: {e:#}", me = command::name()));
    }
    done
}

fn rm_one(
    svc: Services<'_>,
    name: Option<SessionName>,
    handed_over: HandedOver,
    consent: Consent,
) -> Result<()> {
    let target = match (name, handed_over.target(svc)?) {
        (_, Some(target)) => {
            return remove(svc, &target, consent).map(drop).inspect_err(|e| {
                svc.store
                    .note(&format!("{me} rm: {e:#}", me = command::name()));
            });
        }
        (Some(name), None) => ops::removable(svc, &name)?,
        (None, None) => ops::here(svc, &cwd()?)?.removable()?,
    };
    println!(
        "{me} rm: {}",
        remove(svc, &target, consent)?,
        me = command::name()
    );
    Ok(())
}

fn rm_all(svc: Services<'_>, consent: Consent) -> Result<()> {
    let worktrees = svc.layout.scan().context("scanning worktrees")?;
    if worktrees.is_empty() {
        println!("{me} rm: nothing to remove", me = command::name());
        return Ok(());
    }
    let mut failed = 0;
    let mut fail = |name: &AgentName, why: &anyhow::Error| {
        failed += 1;
        eprintln!("{me} rm: {name}: {why:#}", me = command::name());
    };
    let mut plans = Vec::new();
    for worktree in worktrees {
        let target = Removable::Worktree(worktree.clone());
        match ops::plan_removal(svc, target.clone()) {
            Ok(plan) => plans.push((worktree, target, plan)),
            Err(e) => fail(worktree.name(), &e.into()),
        }
    }
    if !plans.is_empty() {
        println!("{me} rm --all will remove:", me = command::name());
        for (worktree, _, plan) in &plans {
            println!("  {}{}", worktree.path().display(), planned_row(plan));
            if let Deletes::Agent { strangers, .. } = planned_deletes(plan) {
                for stranger in strangers {
                    println!("    {stranger}");
                }
            }
        }
        if ask_line("type 'yes' to proceed: ")? != "yes" {
            bail!("aborted");
        }
    }
    // Removing the one this runs in can end it.
    plans.sort_by_key(|(_, _, plan)| matches!(plan, Planned::Own(_)));
    let mut gone: Vec<AgentName> = Vec::new();
    for (worktree, target, shown) in plans {
        let name = worktree.name();
        // Once one of two worktrees of a name went, what is kept under it is
        // the other's alone, which its plan can't have known.
        let is_last_of_name = gone
            .iter()
            .any(|gone| gone.as_str().eq_ignore_ascii_case(name.as_str()));
        // A removal handed over plans again, so it is compared here.
        let plan = match shown {
            Planned::Elsewhere(_) if !is_last_of_name => Ok(shown),
            Planned::Elsewhere(_) | Planned::Own(_) => replan(svc, &target, &shown),
        };
        match plan.and_then(|plan| remove_planned(svc, &target, plan, consent)) {
            Ok(message) => {
                println!("{me} rm: {message}", me = command::name());
                gone.push(name.clone());
            }
            Err(e) => fail(worktree.name(), &e),
        }
    }
    if failed > 0 {
        bail!("{failed} {}", says("agent(s) not removed"));
    }
    Ok(())
}

/// The plan for `target` now, refused when the one `shown` doesn't cover it.
fn replan(
    svc: Services<'_>,
    target: &Removable,
    shown: &Planned<RemovalPlan, OwnRemoval>,
) -> Result<Planned<RemovalPlan, OwnRemoval>> {
    let plan = ops::plan_removal(svc, target.clone())?;
    let covered = match (shown, &plan) {
        (Planned::Elsewhere(shown), Planned::Elsewhere(now)) => shown.covers(now),
        (Planned::Own(shown), Planned::Own(now)) => shown.plan().covers(now.plan()),
        (Planned::Elsewhere(_), Planned::Own(_)) | (Planned::Own(_), Planned::Elsewhere(_)) => {
            false
        }
    };
    if covered {
        Ok(plan)
    } else {
        let name = match plan {
            Planned::Elsewhere(plan) => plan.name(),
            Planned::Own(own) => own.plan().name(),
        };
        Err(ops::Error::Changed(name).into())
    }
}

/// What goes with a worktree, then what would be lost.
fn planned_row(plan: &Planned<RemovalPlan, OwnRemoval>) -> String {
    let hazards = match plan {
        Planned::Elsewhere(plan) => plan.hazards(),
        Planned::Own(own) => own.plan().hazards(),
    };
    let hazards: Vec<String> = hazards.iter().map(ToString::to_string).collect();
    let lost = if hazards.is_empty() {
        String::new()
    } else {
        format!(": {}", hazards.join(", "))
    };
    format!("{}{lost}", planned_too(planned_deletes(plan)))
}

fn planned_deletes(plan: &Planned<RemovalPlan, OwnRemoval>) -> Deletes<'_> {
    match plan {
        Planned::Elsewhere(plan) => plan.deletes(),
        Planned::Own(own) => own.plan().deletes(),
    }
}

fn ls(svc: Services<'_>) -> Result<()> {
    let (snapshot, warnings) = ops::snapshot(svc)?;
    for warning in warnings {
        eprintln!("{me}: {warning}", me = command::name());
    }
    let rows: Vec<[String; 5]> = snapshot
        .entries()
        .map(|(repo, e)| {
            let state = match e.presence() {
                Some(Presence::Live) => "live",
                Some(Presence::Exited) => "exited",
                None => "idle",
            };
            let pin = match e.pin() {
                Some(_) => "pinned".to_string(),
                None => String::new(),
            };
            let path = e
                .folder()
                .known()
                .map_or_else(|| "-".into(), |at| at.path().display().to_string());
            [
                repo.name().into_owned(),
                e.name().to_string(),
                state.into(),
                pin,
                path,
            ]
        })
        .collect();
    if rows.is_empty() {
        println!("{}", says("no agents"));
        return Ok(());
    }
    let header = ["REPO", "NAME", "STATE", "PIN", "PATH"].map(String::from);
    let widths: Vec<usize> = (0..5)
        .map(|i| {
            rows.iter()
                .chain([&header])
                .map(|r| r[i].chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    for row in std::iter::once(&header).chain(&rows) {
        let cells: Vec<String> = row
            .iter()
            .zip(&widths)
            .map(|(c, w)| format!("{c:<w$}"))
            .collect();
        println!("{}", cells.join("  ").trim_end());
    }
    Ok(())
}

/// Tells whoever started the session why, when the harness doesn't replace
/// this process. Everything that can fail is inside, the config included.
fn exec(name: &SessionName) -> Result<()> {
    let mut started = agent_session::Started::from_env();
    let Err(error) = exec_harness(name, &mut started);
    started.failed(&in_one_line(&error));
    Err(error)
}

/// `error` and its causes, less the ones the error above already quotes.
fn in_one_line(error: &anyhow::Error) -> String {
    let mut said = error.to_string();
    for cause in error.chain().skip(1).map(ToString::to_string) {
        if !said.ends_with(&cause) {
            said = format!("{said}: {cause}");
        }
    }
    said
}

fn exec_harness(name: &SessionName, started: &mut agent_session::Started) -> Result<Infallible> {
    let backend = backend(Attachment::Window)?;
    ops::exec(backend.services(), name, &cwd()?, |spec| {
        let mut harness = spec.command();
        harness.env_remove(agent_session::handover_variable());
        started.handing_over();
        let error = harness.exec();
        Err(error).with_context(|| format!("running {}", spec.program().display()))
    })
}

/// `agent event <session>`, run by an agent's harness hooks with the hook's
/// JSON payload on stdin. Handled before argument parsing and always exits
/// 0: a failure would surface as a hook error in the agent, and exit
/// status 2 would block what it was about to do.
fn hook_event(name: Option<&std::ffi::OsString>) -> ! {
    let name = name
        .and_then(|n| n.to_str())
        .and_then(|n| n.parse::<SessionName>().ok());
    if let (Some(name), Ok(backend)) = (name, backend(Attachment::Window)) {
        event(backend.services(), &name);
    }
    std::process::exit(0)
}

/// The most of a hook payload that is read. `PostToolUse` carries the whole
/// tool response, which can be a large file, and the hook runs on every
/// tool call. Past this a payload is cut short, fails to parse and is
/// dropped like any other unreadable one.
const HOOK_PAYLOAD_BYTES: u64 = 16 * 1024 * 1024;

fn read_payload(input: impl Read, max: u64) -> std::io::Result<String> {
    let mut payload = String::new();
    input.take(max).read_to_string(&mut payload)?;
    Ok(payload)
}

/// Records a hook's payload as the agent's activity.
fn event(svc: Services<'_>, name: &SessionName) {
    let Ok(payload) = read_payload(std::io::stdin().lock(), HOOK_PAYLOAD_BYTES) else {
        return;
    };
    let harness = match svc.store.record(name) {
        Ok(Some(record)) => svc.harnesses.get(record.harness()),
        _ => None,
    }
    .unwrap_or_else(|| svc.harnesses.default_harness());
    if let Some(event) = harness.event(&payload) {
        let lineage = lineage::of(std::process::id(), lineage::process_table());
        let event = match continued_from(svc, name, harness, &event) {
            Some(from) => event.continuing(from),
            None => event,
        };
        let _ = svc.store.report(name, event.from_lineage(lineage));
    }
}

/// The transcript on record for `name`, when the conversation in it went on
/// in the one `reported` came from.
fn continued_from(
    svc: Services<'_>,
    name: &SessionName,
    harness: &dyn Harness,
    reported: &Reported,
) -> Option<TranscriptRef> {
    let to = &reported.conversation.as_ref()?.at;
    let from = svc.store.activity(name).ok()??.current?.at;
    (from != *to && harness.continued(&from, to)).then_some(from)
}

fn sweep(svc: Services<'_>, paths: &[PathBuf]) -> Result<()> {
    std::thread::sleep(std::time::Duration::from_secs(5));
    let worktrees: Vec<_> = paths
        .iter()
        .filter_map(|p| svc.layout.worktree_at(p))
        .collect();
    Ok(ops::sweep(svc.layout, &worktrees)?)
}

fn chosen_harness<'a>(svc: Services<'a>, requested: Option<&HarnessId>) -> Result<&'a dyn Harness> {
    let Some(id) = requested else {
        return Ok(svc.harnesses.default_harness());
    };
    svc.harnesses.get(id).with_context(|| {
        let known: Vec<String> = svc
            .harnesses
            .all()
            .iter()
            .map(|h| h.id().to_string())
            .collect();
        format!("unknown harness {id} (known: {})", known.join(", "))
    })
}

fn merged(svc: Services<'_>, verbose: bool) -> Result<()> {
    for (wt, branch) in ops::merged(svc)? {
        match (verbose, branch) {
            (true, Some(branch)) => println!("{}  ({branch})", wt.name()),
            (true, None) => println!("{}  (detached)", wt.name()),
            (false, _) => println!("{}", wt.name()),
        }
    }
    Ok(())
}

fn prompt(
    svc: Services<'_>,
    name: &SessionName,
    text: Option<Prompt>,
    file: Option<PathBuf>,
) -> Result<()> {
    let prompt = match (text, file) {
        (Some(prompt), _) => prompt,
        (None, Some(file)) => read_prompt(&file)?,
        (None, None) => unreachable!("clap requires text or --file"),
    };
    ops::inject(svc, name, ops::Injection::Message(&prompt))?;
    Ok(())
}

fn keys(explain: Option<&str>) -> Result<()> {
    match explain {
        Some(key) => {
            println!("{}", agent_tui::probe::explain(key)?);
            Ok(())
        }
        None => agent_tui::probe::run(agent_tui::probe::Options {
            config_path: config_path()?,
        }),
    }
}

fn complete(
    svc: Services<'_>,
    kind: completion::CompleteKind,
    notes: bool,
    repo: Option<&Path>,
) -> Result<()> {
    let notes = if notes {
        agent_core::complete::Notes::Shown
    } else {
        agent_core::complete::Notes::Hidden
    };
    let sources = match kind {
        completion::CompleteKind::Repos => config()?.sources,
        _ => agent_core::config::Sources::default(),
    };
    let cwd = cwd()?;
    let dir = match repo.and_then(Path::to_str) {
        Some(typed) => match paths::typed_path(typed, &cwd, paths::home().ok().as_deref()) {
            Some(paths::Typed::Path(path)) => path,
            _ => cwd.join(typed),
        },
        None => cwd,
    };
    let found = kind.list(svc, &sources, &dir);
    for problem in &found.problems {
        eprintln!("{me} complete: {problem}", me = command::name());
    }
    let mut out = std::io::stdout().lock();
    for candidate in &found.candidates {
        writeln!(out, "{}", candidate.line(notes))?;
    }
    Ok(())
}

fn checkout_command(
    svc: Services<'_>,
    branch: &Checkout,
    name: Option<AgentName>,
    repo: Option<PathBuf>,
    frontend: Frontend,
    harness: &dyn Harness,
) -> Result<()> {
    let repo = repo_arg(svc, repo)?.ok_or(ops::Error::NoRepo)?;
    finish(
        ops::checkout_launch(svc, &repo, branch, name, harness)?,
        frontend,
    )
}

/// The TUI embeds sessions in its own pane, everything else attaches the
/// terminal it runs in.
fn attachment_for(args: &[String]) -> Attachment {
    if runs_tui(args) {
        Attachment::Preview
    } else {
        Attachment::Window
    }
}

/// The command line under the name the user runs it by.
fn grammar() -> clap::Command {
    let me = command::name();
    in_the_users_words(Cli::command())
        .name(me)
        .bin_name(me)
        .mut_subcommand("completions", |completions| {
            completions.about(format!(
                "Print shell completions (load with `{me} completions fish | source`)"
            ))
        })
}

/// `command` with the user's word for an agent in every description.
fn in_the_users_words(command: clap::Command) -> clap::Command {
    let said = |text: &clap::builder::StyledStr| says(&text.to_string()).into_owned();
    let about = command.get_about().map(said);
    let long_about = command.get_long_about().map(said);
    let subcommands: Vec<String> = command
        .get_subcommands()
        .map(|sub| sub.get_name().to_owned())
        .collect();
    let mut command = command.mut_args(|arg| {
        let help = arg.get_help().map(said);
        let long_help = arg.get_long_help().map(said);
        let arg = match help {
            Some(help) => arg.help(help),
            None => arg,
        };
        match long_help {
            Some(help) => arg.long_help(help),
            None => arg,
        }
    });
    if let Some(about) = about {
        command = command.about(about);
    }
    if let Some(about) = long_about {
        command = command.long_about(about);
    }
    subcommands.into_iter().fold(command, |command, name| {
        command.mut_subcommand(name, in_the_users_words)
    })
}

fn parsed() -> Cli {
    Cli::from_arg_matches(&grammar().get_matches()).unwrap_or_else(|e| e.exit())
}

/// Before anything reads the environment, the config or the state, which all
/// go by the name.
fn take_name(argv0: Option<&std::ffi::OsStr>) {
    let file = std::env::current_exe().and_then(|exe| exe.canonicalize());
    command::run_as(argv0, file.ok().as_deref());
}

fn main() -> Result<()> {
    let mut args = std::env::args_os();
    take_name(args.next().as_deref());
    if args.next().is_some_and(|first| first == "event") {
        hook_event(args.next().as_ref());
    }
    if let Ok(config) = config() {
        brand::use_brand(config.brand);
    }
    let cli = parsed();
    let command = match cli.command.unwrap_or(Cmd::Tui) {
        Cmd::Session { command } => return session::run(command),
        Cmd::Update(wanted) => return update_command(&wanted),
        Cmd::Exec { name } => return exec(&name),
        command => command,
    };
    let editor = Editor::from_env();
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let backend = backend(attachment_for(&argv))?;
    run(command, cli.harness.as_ref(), editor, backend)
}

fn run(
    command: Cmd,
    harness: Option<&HarnessId>,
    editor: Result<Editor, EditorError>,
    backend: Backend,
) -> Result<()> {
    let svc = backend.services();
    let harness = chosen_harness(svc, harness)?;
    match command {
        Cmd::Tui => agent_tui::run(agent_tui::Options {
            config: config()?,
            home: paths::home().ok(),
            start_dir: cwd()?,
            harness: harness.id().clone(),
            emulator: agent_term::vt100,
            editor,
            backend: Arc::new(backend),
        }),
        Cmd::Keys { explain } => keys(explain.as_deref()),
        Cmd::Repo { repo, headless } => {
            repo_session(svc, repo, Frontend::from_flag(headless), harness)
        }
        Cmd::Completions { shell } => {
            print!("{}", completion::script(shell, &grammar()));
            Ok(())
        }
        Cmd::Complete { kind, notes, repo } => complete(svc, kind, notes, repo.as_deref()),
        Cmd::Attach {
            name,
            prompt,
            seed,
            no_prompt,
            repo,
            headless,
        } => {
            let repo = repo_arg(svc, repo)?;
            attach(
                svc,
                &name,
                Seed::from_args(prompt, seed, no_prompt, editor),
                repo.as_ref(),
                Frontend::from_flag(headless),
                harness,
            )
        }
        Cmd::Quick {
            prompt,
            folder,
            headless,
        } => finish(
            ops::quick(svc, &dir_arg(folder)?, prompt, harness)?,
            Frontend::from_flag(headless),
        ),
        Cmd::Checkout {
            branch,
            name,
            repo,
            headless,
        } => checkout_command(
            svc,
            &branch,
            name,
            repo,
            Frontend::from_flag(headless),
            harness,
        ),
        Cmd::Rm {
            force, all: true, ..
        } => rm_all(svc, consent(force)),
        Cmd::Rm {
            name,
            force,
            all: false,
            handed_over,
        } => rm_one(svc, name, handed_over, consent(force)),
        Cmd::Restart {
            name,
            force,
            all,
            idle,
        } => restart_command(svc, restart::Target::from_args(name, force, all, idle)),
        Cmd::Ls => ls(svc),
        Cmd::Add { path } => add(svc, path),
        Cmd::Forget { path } => forget(svc, path),
        Cmd::Merged { verbose } => merged(svc, verbose),
        Cmd::Dump { name, reading } => dump(svc, &name, &reading),
        Cmd::Plugin { command } => plugin_command(svc, command),
        Cmd::Prompt { name, text, file } => prompt(svc, &name, text, file),
        Cmd::Pin { name } => Ok(ops::pin(svc, &infer_name(svc, name)?)?),
        Cmd::Unpin { name } => Ok(svc.store.unpin(&infer_name(svc, name)?)?),
        Cmd::Session { .. } | Cmd::Update(_) | Cmd::Exec { .. } => {
            unreachable!("dispatched before the backend")
        }
        Cmd::Sweep { worktrees } => sweep(svc, &worktrees),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &str) -> Vec<String> {
        line.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn the_tui_embeds_its_sessions_as_a_preview_and_every_other_command_attaches_a_window() {
        assert_eq!(attachment_for(&args("")), Attachment::Preview);
        assert_eq!(attachment_for(&args("tui")), Attachment::Preview);
        assert_eq!(attachment_for(&args("attach fix")), Attachment::Window);
        assert_eq!(attachment_for(&args("repo")), Attachment::Window);
    }

    #[test]
    fn an_agent_inside_is_said_to_stop_its_working_background_session() {
        use agent_core::testing::{Doing, Lurking, World};

        let w = World::new();
        let worktree = w.agent("fix", Doing::Idle).cwd().to_path_buf();
        for (name, state) in [
            ("api-2", SurvivorState::Idle),
            ("api-3", SurvivorState::Busy),
        ] {
            let folder = worktree.join(name);
            std::fs::create_dir(&folder).expect("creates");
            w.harnesses.0.lurk(&folder, Lurking::Survivor(state));
            let cwd = Some(folder);
            w.add_session(name, SessionStatus::Exited { cwd });
            w.converses(name);
        }
        let target = ops::removable(w.svc(), &"fix".parse().expect("parses")).expect("found");
        let plan = ops::plan_removal(w.svc(), target).expect("plans");
        assert_eq!(
            planned_too(planned_deletes(&plan)),
            ", with api-3 (exited, stops its working background session), api-2 (exited) inside it"
        );
    }

    #[test]
    fn the_detached_message_names_a_command_that_works_in_every_shell() {
        let session: SessionName = "fix".parse().expect("a name");
        assert_eq!(
            detached_message(&session),
            "agent: fix is running. Attach with `agent attach fix`"
        );
    }

    #[test]
    fn only_no_subcommand_or_tui_runs_the_tui_whatever_the_global_flags() {
        assert!(runs_tui(&args("")));
        assert!(runs_tui(&args("tui")));
        assert!(runs_tui(&args("--harness claude")));
        assert!(runs_tui(&args("--harness=claude tui")));
        assert!(!runs_tui(&args("attach fix")));
        assert!(!runs_tui(&args("--harness claude attach fix")));
        assert!(!runs_tui(&args("repo")));
        assert!(!runs_tui(&args("--help")));
    }

    #[test]
    fn every_global_flag_the_cli_defines_leaves_the_tui_a_tui() {
        let command = Cli::command();
        let globals: Vec<_> = command
            .get_arguments()
            .filter(|a| a.is_global_set() && !matches!(a.get_id().as_str(), "help" | "version"))
            .collect();
        assert_ne!(globals.len(), 0);
        for arg in globals {
            let long = arg.get_long().expect("a long flag");
            let mut argv = vec![format!("--{long}")];
            if arg.get_action().takes_values() {
                argv.push("claude".into());
            }
            assert!(runs_tui(&argv), "{argv:?}");
        }
    }

    #[test]
    fn every_subcommand_but_tui_is_a_window_not_a_tui() {
        for sub in Cli::command()
            .get_subcommands()
            .filter(|c| c.get_name() != "tui")
        {
            assert!(
                !runs_tui(&[sub.get_name().to_string()]),
                "{}",
                sub.get_name()
            );
        }
    }

    #[test]
    fn a_hook_payload_is_read_up_to_the_cap() {
        let big = "x".repeat(100);
        assert_eq!(
            read_payload(big.as_bytes(), 10).expect("reads"),
            "x".repeat(10)
        );
        assert_eq!(read_payload(big.as_bytes(), 1000).expect("reads"), big);
    }

    #[test]
    fn the_cli_is_well_formed() {
        Cli::command().debug_assert();
    }

    #[test]
    fn attach_takes_one_kind_of_first_prompt() {
        let parse =
            |args: &[&str]| Cli::try_parse_from(["agent", "attach", "x"].iter().chain(args));
        assert!(parse(&["--no-prompt"]).is_ok());
        assert!(parse(&["--seed", "f"]).is_ok());
        assert!(parse(&["--prompt", "hi"]).is_ok());
        assert!(parse(&["--prompt", "hi", "--seed", "f"]).is_err());
    }

    fn quick(args: &[&str]) -> Result<(Option<String>, Option<PathBuf>, bool), String> {
        let argv = ["agent", "quick"].iter().chain(args);
        match Cli::try_parse_from(argv).map(|cli| cli.command) {
            Ok(Some(Cmd::Quick {
                prompt,
                folder,
                headless,
            })) => Ok((prompt.map(|p| p.to_string()), folder, headless)),
            Ok(_) => panic!("quick is its own command"),
            Err(refused) => Err(refused.to_string()),
        }
    }

    #[test]
    fn a_quick_prompt_may_start_with_a_hyphen() {
        for text in ["-v fails, why?", "--headless is broken", "-h says nothing"] {
            let wanted = |headless| Ok((Some(text.to_string()), Some("docs".into()), headless));
            assert_eq!(quick(&[text, "--in", "docs"]), wanted(false));
            assert_eq!(quick(&["--in=docs", "--headless", text]), wanted(true));
            assert_eq!(quick(&["--in", "docs", text, "--headless"]), wanted(true));
        }
    }

    #[test]
    fn a_mistyped_flag_of_quick_is_refused_and_not_sent_as_its_prompt() {
        for typo in ["--hedless", "-x", "--dir=docs", "--dir=my docs"] {
            for args in [&[typo][..], &[typo, "fix it"], &["fix it", typo]] {
                assert!(quick(args).is_err(), "{args:?}");
            }
        }
        let refused = quick(&["--hedless"]).expect_err("a typo");
        assert!(refused.contains("there is no such flag"), "{refused}");
    }

    #[test]
    fn checkout_takes_a_branch_or_a_pull_request_link() {
        let target = |arg: &str| match Cli::try_parse_from(["agent", "co", arg]) {
            Ok(Cli {
                command: Some(Cmd::Checkout { branch, .. }),
                ..
            }) => Some(branch),
            _ => None,
        };
        assert!(matches!(
            target("https://github.com/acme/api/pull/482"),
            Some(Checkout::PullRequest(pr)) if pr.number == 482
        ));
        assert!(matches!(target("feature/x"), Some(Checkout::Branch(_))));
        assert_eq!(target("https://github.com/acme/api/issues/5"), None);
    }

    #[test]
    fn headless_prints_a_line_per_argument_and_refuses_one_with_a_line_break() {
        let session = "fix".parse().expect("parses");
        let lines = |args: &[&'static str]| {
            headless_lines(
                &session,
                Path::new("/w/it's here"),
                args.iter().map(OsStr::new),
            )
        };
        assert_eq!(
            lines(&["/bin/agent", "a b", "$x'"]).expect("prints"),
            "headless_session:fix\nheadless_cwd:/w/it's here\n\
             headless_arg:/bin/agent\nheadless_arg:a b\nheadless_arg:$x'\n"
        );
        assert!(lines(&["two\nlines"]).is_err());
    }

    #[test]
    fn attach_takes_a_repo_session_name_that_no_agent_could_have() {
        assert!(matches!(".config".parse(), Ok(Attachable::Session(_))));
        assert!(matches!("fix-login".parse(), Ok(Attachable::Agent(_))));
        assert!("-x".parse::<Attachable>().is_err());
        assert!("a b".parse::<Attachable>().is_err());
    }
}
