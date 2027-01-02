//! Moving an agent with no repo to a new one: its folder becomes the repo, and
//! the agent the one of its main checkout.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use nix::unistd::{AccessFlags, access};

use super::background::{BackgroundFate, beside};
use super::restart::{Seen, Stops, would_stop};
use super::stop::{StoppedAgent, Stopping, reserve};
use super::taken::is_taken;
use super::{
    Error, Home, Installed, Launch, Own, Patience, Planned, Result, Services, harness_for,
    harness_of, io_error, listable, repo_for, snapshot, start, start_settled,
};
use crate::brand::says;
use crate::contents::Inode;
use crate::contents::own_repo::OwnRepo;
use crate::conversation::OwnConversation;
use crate::model::{HostedRepo, Hosting, Presence, RepoKey, Startable, ToStop};
use crate::names::SessionName;
use crate::paths::{OwnFolder, RepoRoot, Typed, normalise, typed_path_from};
use crate::ports::{HostError, Replaced, StoreError};
use crate::process::CommandError;
use crate::record::{AgentRecord, Moving};
use crate::sentence::Sentence;
use crate::tenancy::{Holder, Leaving, SessionFate, ShownHolder};

/// Why an agent can't be moved, or how far it got.
#[derive(Debug, thiserror::Error)]
pub enum MoveError {
    #[error("{0:?} isn't a directory to make a repo in")]
    NoParent(PathBuf),
    #[error("{at:?} is in the repo {:?}", .repo.path())]
    InRepo { at: PathBuf, repo: RepoRoot },
    #[error("{0:?} is {among}", among = says("among the agent worktrees"))]
    AmongAgents(PathBuf),
    #[error("{0:?} is on another disk, and the folder can only be renamed")]
    OtherDisk(PathBuf),
    #[error("{0:?} can't be written to")]
    Unwritable(PathBuf),
    #[error("{0:?} is in the way. Move it aside first")]
    InTheWay(PathBuf),
    #[error("its folder's .git isn't a directory, so its repo is kept somewhere else")]
    RepoElsewhere,
    #[error("its folder is a bare repo, which has no files to work on")]
    Bare,
    #[error("git doesn't take its folder for a repo of its own: {0}")]
    NotWhole(CommandError),
    #[error("its repo has other worktrees, which moving it would break. Remove them first")]
    Worktrees,
    #[error("{}", self.told())]
    HasRepo(SessionName),
    #[error("{}", self.told())]
    NoFolder(SessionName),
    #[error("the name {0} is taken")]
    NameTaken(SessionName),
    #[error("{}", self.told())]
    NotItsOwn(SessionName),
    #[error("{}", self.told())]
    Elsewhere { name: SessionName, to: PathBuf },
    #[error("{}", self.told())]
    Unfinished {
        name: SessionName,
        to: PathBuf,
        why: Box<Error>,
    },
}

impl MoveError {
    pub fn told(&self) -> Sentence {
        match self {
            Self::NotItsOwn(name) => Sentence::opening(
                name,
                " can't be moved, since something else may have its name",
            ),
            Self::HasRepo(name) => Sentence::opening(name, " already has a repo"),
            Self::NoFolder(name) => Sentence::opening(name, " has no folder to move"),
            Self::Elsewhere { name, to } => {
                let to = to.to_string_lossy();
                Sentence::opening(name, format!(" was moved to {to:?}"))
            }
            Self::Unfinished { name, to, why } => {
                let to = to.to_string_lossy();
                let after = match **why {
                    // The same is in the way of a start.
                    Error::Move(_) => {
                        format!("'s folder is now {to:?}, but the move isn't finished: {why}")
                    }
                    _ => format!("'s move isn't finished. Start it in {to:?} to finish it: {why}"),
                };
                Sentence::opening(name, after)
            }
            Self::NoParent(_)
            | Self::InRepo { .. }
            | Self::AmongAgents(_)
            | Self::OtherDisk(_)
            | Self::Unwritable(_)
            | Self::InTheWay(_)
            | Self::RepoElsewhere
            | Self::Bare
            | Self::NotWhole(_)
            | Self::Worktrees
            | Self::NameTaken(_) => self.to_string().into(),
        }
    }
}

/// The folder of the agent `name`, to move. One whose move was cut short has
/// nothing where it was.
pub fn movable(svc: Services<'_>, name: &SessionName) -> Result<OwnFolder> {
    if let Ok(agent) = name.as_str().parse() {
        let folder = svc.layout.own_folder(agent);
        if folder.path().is_dir() || landed(svc, name).is_some() {
            return Ok(folder);
        }
    }
    let (snapshot, _) = snapshot(svc)?;
    let (repo, _) = snapshot
        .entry(name)
        .ok_or_else(|| Error::NotFound(name.clone()))?;
    Err(match repo.key() {
        RepoKey::Root(_) => MoveError::HasRepo(name.clone()),
        RepoKey::Orphan(_) | RepoKey::NoRepo => MoveError::NoFolder(name.clone()),
    }
    .into())
}

/// Why typed text names nowhere to move to.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DestinationError {
    #[error("no destination given")]
    Empty,
    #[error("{0:?}: only your own ~ is understood")]
    OtherUser(String),
    #[error("{0:?}: there is no home directory for ~")]
    NoHome(String),
    #[error("can't tell which directory to put {0:?} in. Give a path")]
    NoUsualDirectory(String),
}

/// Where `typed` says to move to. A name alone, which [`typed_path_from`]
/// doesn't read, goes in the `usual` directory.
pub fn typed_destination(
    typed: &str,
    base: &Path,
    home: Option<&Path>,
    usual: Option<&Path>,
) -> std::result::Result<PathBuf, DestinationError> {
    let typed = typed.trim();
    if typed.is_empty() {
        return Err(DestinationError::Empty);
    }
    let path = match typed_path_from(typed, base, home) {
        Some(Typed::Path(path)) => path,
        Some(Typed::Unsupported) => return Err(DestinationError::OtherUser(typed.to_owned())),
        Some(Typed::NoHome) => return Err(DestinationError::NoHome(typed.to_owned())),
        None => usual
            .ok_or_else(|| DestinationError::NoUsualDirectory(typed.to_owned()))?
            .join(typed),
    };
    Ok(normalise(&path))
}

/// Where a repo given by name alone goes: the directory with the most of the
/// `listed` repos that exist. `None` when there are none or it is a tie.
pub fn usual_parent(listed: &[RepoRoot]) -> Option<&Path> {
    let mut held = BTreeMap::new();
    let exist = listed.iter().filter(|repo| repo.path().is_dir());
    for parent in exist.filter_map(|repo| repo.path().parent()) {
        *held.entry(parent).or_insert(0_usize) += 1;
    }
    let most = held.values().copied().max()?;
    let mut top = held.into_iter().filter(|(_, count)| *count == most);
    match (top.next(), top.next()) {
        (Some((parent, _)), None) => Some(parent),
        _ => None,
    }
}

/// Where a repo can be made of `folder`, which is `inode`. Whether its own name
/// is free there is up to its [`Holder`].
fn destination(
    svc: Services<'_>,
    folder: &OwnFolder,
    inode: Inode,
    to: &Path,
) -> Result<HostedRepo> {
    let given = RepoRoot::new(to.to_path_buf())?;
    let no_parent = || MoveError::NoParent(to.parent().unwrap_or(to).to_path_buf());
    let parent = to.parent().and_then(|dir| dir.canonicalize().ok());
    let parent = parent.ok_or_else(no_parent)?;
    let at = parent.join(given.path().file_name().unwrap_or_default());
    let found = std::fs::metadata(&parent).map_err(|_| no_parent())?;
    if !found.is_dir() {
        return Err(no_parent().into());
    }
    refuse_occupied(&at)?;
    if at.starts_with(svc.layout.root()) {
        return Err(MoveError::AmongAgents(at).into());
    }
    if let Some(repo) = repo_for(svc, &parent)? {
        return Err(MoveError::InRepo { at, repo }.into());
    }
    if !inode.is_on_the_disk_of(&found) {
        return Err(MoveError::OtherDisk(at).into());
    }
    if access(&parent, AccessFlags::W_OK).is_err() {
        return Err(MoveError::Unwritable(parent).into());
    }
    let repo = listable(svc, &RepoRoot::new(at)?)?;
    let name = repo.host().session();
    if *name != folder.name().session() && is_taken(svc, name, Some(repo.root()))? {
        return Err(MoveError::NameTaken(name.clone()).into());
    }
    Ok(repo)
}

fn refuse_occupied(at: &Path) -> Result<()> {
    match at.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_error(format!("reading {:?}", at.to_string_lossy()))(e)),
        Ok(_) => Err(Error::Occupied(at.to_path_buf())),
    }
}

/// A move whose folder is at its destination, with the rest still to do. From
/// here it only goes forward.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Landed {
    folder: OwnFolder,
    to: HostedRepo,
    by: Moving,
}

/// How far the move of the agent `name` got: `None` when it has none, or when
/// its folder is still where it was and nothing has happened to it. A record
/// that can't be read says nothing of one.
pub(super) fn landed(svc: Services<'_>, name: &SessionName) -> Option<Landed> {
    let folder = svc.layout.own_folder(name.as_str().parse().ok()?);
    let record = svc.store.record(name).ok().flatten()?;
    let by = record.leaving().filter(|by| by.has_landed())?;
    Some(Landed {
        to: listable(svc, by.to()).ok()?,
        by: by.clone(),
        folder,
    })
}

/// [`landed`] for the agent whose folder is now at `path`.
fn landed_at(svc: Services<'_>, path: &Path) -> Result<Option<Landed>> {
    let mut found = svc.store.recorded()?.into_iter();
    Ok(found.find_map(|name| landed(svc, &name).filter(|to| to.to.root().path() == path)))
}

/// The name of an agent with no landed move left to finish.
pub(super) struct Unmoved<'a>(&'a SessionName);

impl Unmoved<'_> {
    pub(super) fn name(&self) -> &SessionName {
        self.0
    }
}

/// Refused when the agent `name` was moved and the rest is still to do: its
/// record is all that says where its conversation goes on, and it can be
/// neither removed nor launched where it was.
pub(super) fn unmoved<'a>(svc: Services<'_>, name: &'a SessionName) -> Result<Unmoved<'a>> {
    match landed(svc, name) {
        Some(landed) => Err(landed.elsewhere().into()),
        None => Ok(Unmoved(name)),
    }
}

/// Drops the destination of a move that failed from the list, also when it was
/// listed before. Another agent's move can have landed there.
fn unlist_if_empty(svc: Services<'_>, to: &RepoRoot) {
    if refuse_occupied(to.path()).is_ok()
        && let Err(e) = svc.store.unlist_repo(to)
    {
        let note = format!("unlisting {}: {e}", to.path().display());
        svc.store.note(&note);
    }
}

/// Where an agent starts, with no landed move left to finish there or under
/// its name. A start takes one, so what it reads is what a move handed over.
#[derive(Debug)]
pub(super) struct Settled(Startable);

impl Settled {
    pub(super) fn at(&self) -> &Startable {
        &self.0
    }

    pub(super) fn into_startable(self) -> Startable {
        self.0
    }
}

/// Finishes the moves that landed under the name of `at` or in its directory.
/// An agent that was in the folder `at` is started where that is now.
pub(super) fn settle(svc: Services<'_>, at: Startable) -> Result<Settled> {
    let mut at = Settled(at);
    if let Some(landed) = landed(svc, &at.0.name()) {
        let was_there = landed.folder.path() == at.0.cwd();
        let arrived = landed.finish(svc)?;
        if was_there {
            at = arrived;
        }
    }
    if let Some(landed) = landed_at(svc, at.0.cwd())? {
        landed.finish(svc)?;
    }
    Ok(at)
}

impl Landed {
    /// Makes the folder a repo and moves it, which is what makes it land. It
    /// is one first, so what lands always is. A rename can only replace a
    /// directory that is empty.
    fn by_rename(begun: &Begun<'_>, to: &HostedRepo, makes: OwnRepo) -> Result<Self> {
        let at = to.root().path();
        begun.check_folder()?;
        refuse_occupied(at)?;
        makes.make(begun.svc.vcs, &begun.folder)?;
        let context = format!("moving the folder to {:?}", at.to_string_lossy());
        std::fs::rename(begun.folder.path(), at).map_err(io_error(context))?;
        Ok(Self {
            folder: begun.folder.clone(),
            to: to.clone(),
            by: begun.by.clone(),
        })
    }

    /// The name of the agent in the repo.
    pub(crate) fn session(&self) -> &SessionName {
        self.to.host().session()
    }

    pub(crate) fn by(&self) -> &Moving {
        &self.by
    }

    fn elsewhere(&self) -> MoveError {
        MoveError::Elsewhere {
            name: self.folder.name().session(),
            to: self.to.root().path().to_path_buf(),
        }
    }

    pub(super) fn finish(self, svc: Services<'_>) -> Result<Settled> {
        let home = Home::Folder(self.folder.clone());
        let leaving = Holder::look(svc, &home)
            .and_then(|holder| reserve(svc, &home, holder))
            .and_then(|doomed| doomed.leaving(&home.name().session(), &self.by));
        self.finish_with(svc, leaving)
    }

    /// The repo is listed again, since another move there that failed can have
    /// taken it off the list.
    fn finish_with(self, svc: Services<'_>, leaving: Result<Leaving<'_>>) -> Result<Settled> {
        let listed = svc.store.list_repo(self.to.root()).map_err(Error::from);
        listed
            .and(leaving)
            .and_then(|leaving| leaving.hand_over(svc.store, &self))
            .map_err(|why| MoveError::Unfinished {
                name: self.folder.name().session(),
                to: self.to.root().path().to_path_buf(),
                why: Box::new(why),
            })?;
        Ok(Settled(Startable::main(self.to)))
    }
}

/// What moving an agent with no repo to a new one would do, as seen when it
/// was planned.
#[derive(Debug)]
pub struct MovePlan(Stage);

#[derive(Debug)]
enum Stage {
    Whole(Box<Whole>),
    Rest(Landed),
}

#[derive(Debug)]
struct Whole {
    folder: OwnFolder,
    inode: Inode,
    to: HostedRepo,
    makes: OwnRepo,
    shown: ShownHolder,
    stops: Option<Stops>,
    background: BackgroundFate,
    goes_on: GoesOn,
}

/// What the user is told to expect from the harness of the agent `name` once
/// it is in a new repo.
fn new_repo_notice(svc: Services<'_>, name: &SessionName) -> Option<&'static str> {
    let record = svc.store.record(name).ok().flatten()?;
    svc.harnesses.get(record.harness())?.new_repo_notice()
}

/// What moving the agent the caller runs in would do, which can't be done from
/// inside it.
#[derive(Debug)]
pub struct OwnMove(MovePlan);

impl OwnMove {
    pub fn shown(&self) -> &MovePlan {
        &self.0
    }

    /// Refused when moving it now would do or stop more than was shown. The
    /// caller still runs, so it can do more after this.
    pub fn look_again(self, svc: Services<'_>) -> Result<HandOver> {
        let folder = match &self.0.0 {
            Stage::Whole(whole) => {
                whole.compare(svc)?;
                &whole.folder
            }
            Stage::Rest(landed) => &landed.folder,
        };
        let name = folder.name().session();
        Ok(HandOver {
            new_repo_notice: new_repo_notice(svc, &name),
            to: self.0.destination().clone(),
            name,
        })
    }
}

/// A move of the caller's own agent that was looked at again, to hand to a
/// process that isn't under its session.
#[derive(Debug)]
pub struct HandOver {
    name: SessionName,
    to: RepoRoot,
    new_repo_notice: Option<&'static str>,
}

impl HandOver {
    pub fn name(&self) -> &SessionName {
        &self.name
    }

    pub fn destination(&self) -> &RepoRoot {
        &self.to
    }

    pub fn new_repo_notice(&self) -> Option<&'static str> {
        self.new_repo_notice
    }
}

impl MovePlan {
    fn to(&self) -> &HostedRepo {
        match &self.0 {
            Stage::Whole(whole) => &whole.to,
            Stage::Rest(landed) => &landed.to,
        }
    }

    pub fn destination(&self) -> &RepoRoot {
        self.to().root()
    }

    /// What the agent is called once it is there.
    pub fn session(&self) -> &SessionName {
        self.to().host().session()
    }

    pub fn does(&self) -> Does<'_> {
        match &self.0 {
            Stage::Whole(whole) => Does::Move {
                makes: &whole.makes,
                presence: whole.shown.presence(),
                stops: whole.stops.as_ref(),
                background: &whole.background,
                goes_on: whole.goes_on,
            },
            Stage::Rest(_) => Does::Finish,
        }
    }
}

/// What an agent picks up from once it is moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GoesOn {
    InItsConversation,
    /// It was never launched, or its conversation isn't known.
    FromItsTask,
}

impl From<&OwnConversation> for GoesOn {
    fn from(own: &OwnConversation) -> Self {
        match own {
            OwnConversation::Last { .. } => Self::InItsConversation,
            OwnConversation::NotYet | OwnConversation::Unrecorded { .. } => Self::FromItsTask,
        }
    }
}

/// What carrying out a [`MovePlan`] does.
#[derive(Debug)]
pub enum Does<'a> {
    Move {
        /// How its folder becomes a repo.
        makes: &'a OwnRepo,
        /// Whether its session runs, and is stopped.
        presence: Presence,
        /// What the agent is doing that is stopped.
        stops: Option<&'a Stops>,
        background: &'a BackgroundFate,
        goes_on: GoesOn,
    },
    /// Its folder is at the destination already, from a move that was cut
    /// short.
    Finish,
}

/// What moving the agent of `folder` to `to` would do, or why it can't be. One
/// that was cut short after the folder was moved is planned as what is left of
/// it. It can take seconds.
pub fn plan_move(
    svc: Services<'_>,
    folder: &OwnFolder,
    to: &Path,
) -> Result<Planned<MovePlan, OwnMove>> {
    let name = folder.name().session();
    if let Some(landed) = landed(svc, &name) {
        let there = landed.to.root().path();
        if there.canonicalize().ok() != to.canonicalize().ok() {
            return Err(landed.elsewhere().into());
        }
        return Ok(Planned::Elsewhere(MovePlan(Stage::Rest(landed))));
    }
    let (whole, to_stop) = Whole::look(svc, folder, to)?;
    let plan = MovePlan(Stage::Whole(Box::new(whole)));
    Ok(match to_stop {
        ToStop::Caller => Planned::Own(Own::new(name, OwnMove(plan))),
        ToStop::Kill(_) | ToStop::Nothing => Planned::Elsewhere(plan),
    })
}

/// An agent that is now the one of its repo's main checkout.
#[derive(Debug)]
pub struct Moved {
    pub repo: RepoRoot,
    pub background: BackgroundFate,
    pub new_repo_notice: Option<&'static str>,
    /// An agent that didn't start is started as any main checkout's is.
    pub launch: Result<Launch>,
}

/// Moves the agent as planned and starts it there. One that fails before its
/// folder is moved is started again where it was if it was running. Stopping
/// it can take seconds.
pub fn move_to_repo(svc: Services<'_>, plan: MovePlan) -> Result<Moved> {
    move_within(svc, plan, Patience::SETTLE)
}

/// [`move_to_repo`], waiting `patience` for a background session to be gone.
pub(super) fn move_within(
    svc: Services<'_>,
    MovePlan(stage): MovePlan,
    patience: Patience,
) -> Result<Moved> {
    match stage {
        Stage::Whole(whole) => whole.carry_out(svc, patience),
        Stage::Rest(landed) => {
            let repo = landed.to.root().clone();
            let arrived = landed.finish(svc)?;
            let name = arrived.at().name();
            let launch =
                harness_for(svc, &name).and_then(|h| start_settled(svc, &arrived, h, None));
            Ok(Moved {
                repo,
                background: BackgroundFate::NoneFound,
                new_repo_notice: new_repo_notice(svc, &name),
                launch,
            })
        }
    }
}

/// A move that is on the agent's record and hasn't landed.
struct Begun<'a> {
    svc: Services<'a>,
    folder: OwnFolder,
    inode: Inode,
    at: Startable,
    by: Moving,
    stored: AgentRecord,
}

impl<'a> Begun<'a> {
    /// Stored first, so that wherever this is cut short the disk says whether
    /// the folder was moved.
    fn store(svc: Services<'a>, whole: &Whole) -> Result<Self> {
        let folder = whole.folder.clone();
        let at = Hosting::admit(svc.host.name_limit(), folder.clone()).startable()?;
        let name = at.name();
        let record = svc.store.record(&name)?;
        let record = record.ok_or_else(|| Error::NoRecord(name.clone()))?;
        let by = Moving::now(whole.to.root().clone(), whole.inode.number());
        let stored = record.clone().set_out(by.clone());
        match svc.store.replace_record(&name, Some(&record), &stored)? {
            Replaced::Done => {
                let replaced = record.leaving().filter(|before| before.to() != by.to());
                if let Some(before) = replaced {
                    unlist_if_empty(svc, before.to());
                }
                Ok(Self {
                    svc,
                    folder,
                    inode: whole.inode,
                    at,
                    by,
                    stored,
                })
            }
            Replaced::Changed => Err(Error::Changed(name)),
        }
    }

    fn check_folder(&self) -> Result<()> {
        if Inode::of(self.svc.layout, &self.folder)? == self.inode {
            Ok(())
        } else {
            Err(Error::Changed(self.at.name()))
        }
    }

    /// Puts back an agent whose move failed, and starts it again when it
    /// `was` running. One that was removed, moved or started by someone else
    /// meanwhile is theirs. The failure is what the user is told, and the
    /// agent is listed as exited when this fails too.
    fn give_up(self, was: Presence) {
        unlist_if_empty(self.svc, self.by.to());
        let name = self.at.name();
        let put_back = self.take_back().map_err(Error::from).and_then(|back| {
            match (back, was, self.check_folder()) {
                (Replaced::Done, Presence::Live, Ok(())) => {
                    let harness = harness_for(self.svc, &self.at.name())?;
                    start(self.svc, &self.at, harness, None).map(drop)
                }
                (Replaced::Done | Replaced::Changed, _, _) => Ok(()),
            }
        });
        match put_back {
            Ok(()) | Err(Error::Host(HostError::Live(_))) => {}
            Err(e) => self
                .svc
                .store
                .note(&format!("{name}: not put back after its move failed: {e}")),
        }
    }

    /// Takes the move off the record, also when another start has rewritten
    /// it. `Done` when it was still the one stored.
    fn take_back(&self) -> Result<Replaced, StoreError> {
        let name = self.at.name();
        let mut read = self.stored.clone();
        let mut found = Replaced::Done;
        loop {
            let without = read.clone().staying();
            match self
                .svc
                .store
                .replace_record(&name, Some(&read), &without)?
            {
                Replaced::Done => return Ok(found),
                Replaced::Changed => found = Replaced::Changed,
            }
            match self.svc.store.record(&name)? {
                Some(theirs) if theirs.leaving() == Some(&self.by) => read = theirs,
                Some(_) | None => return Ok(found),
            }
        }
    }
}

/// An agent whose folder was just moved, which can't be started under its old
/// name.
struct Left<'a> {
    landed: Landed,
    leaving: Leaving<'a>,
    background: BackgroundFate,
}

impl Whole {
    fn look(svc: Services<'_>, folder: &OwnFolder, to: &Path) -> Result<(Self, ToStop)> {
        let name = folder.name().session();
        let home = Home::Folder(folder.clone());
        let inode = Inode::of(svc.layout, folder)?;
        let record = svc.store.record(&name)?;
        let record = record.ok_or_else(|| Error::NoRecord(name.clone()))?;
        Installed::find(harness_of(svc, &record)?)?;
        let to = destination(svc, folder, inode, to)?;
        let holder = Holder::look(svc, &home)?;
        let shown = holder.shown();
        match shown.fate {
            SessionFate::Goes | SessionFate::GoesButScratch => {}
            SessionFate::GoesAlone(_) | SessionFate::Stays(_) => {
                return Err(MoveError::NotItsOwn(name).into());
            }
        }
        let presence = holder.presence();
        let background = beside(svc, &name, holder.conversant(&home), presence)?;
        let activity = svc.store.activities()?.remove(&name);
        let seen = match presence {
            Presence::Live => Seen::Live {
                stoppable: background.stops(),
            },
            Presence::Exited => Seen::Exited {
                process: background.stops(),
            },
        };
        let whole = Self {
            makes: OwnRepo::of(svc.vcs, folder)?,
            folder: folder.clone(),
            inode,
            to,
            shown,
            stops: would_stop(activity.as_ref(), seen),
            background,
            goes_on: GoesOn::from(&OwnConversation::of(svc.store, &name)?),
        };
        Ok((whole, holder.to_stop(&home, svc.own)))
    }

    /// Refuses when moving it now would do more than was shown.
    fn compare(&self, svc: Services<'_>) -> Result<ToStop> {
        let name = self.folder.name().session();
        let (now, to_stop) = Self::look(svc, &self.folder, self.to.root().path())?;
        if let Some(stops) = now
            .stops
            .and_then(|stops| stops.beyond(self.stops.as_ref()))
        {
            return Err(Error::WouldStop {
                name,
                stops: Box::new(stops),
            });
        }
        let same = now.inode == self.inode
            && now.to == self.to
            && self.shown.covers(&now.shown)
            && now.background.stops() <= self.background.stops()
            && now.makes == self.makes;
        if same {
            Ok(to_stop)
        } else {
            Err(Error::Changed(name))
        }
    }

    fn carry_out(self, svc: Services<'_>, patience: Patience) -> Result<Moved> {
        if let ToStop::Caller = self.compare(svc)? {
            return Err(Error::OwnSession(self.folder.name().session()));
        }
        let home = Home::Folder(self.folder.clone());
        let stopping = Stopping::look(svc, &home, &self.shown)?;
        let was = stopping.presence();
        let begun = Begun::store(svc, &self)?;
        let repo = self.to.root().clone();
        let left = stopping
            .stop(svc, &self.background, patience)
            .and_then(|stopped| self.leave(&begun, stopped));
        let left = match left {
            Ok(left) => left,
            Err(why) => {
                begun.give_up(was);
                return Err(why);
            }
        };
        let arrived = left.landed.finish_with(svc, Ok(left.leaving))?;
        let name = arrived.at().name();
        let launch = harness_for(svc, &name).and_then(|h| start_settled(svc, &arrived, h, None));
        Ok(Moved {
            repo,
            background: left.background,
            new_repo_notice: new_repo_notice(svc, &name),
            launch,
        })
    }

    /// Makes the folder of the stopped agent a repo and moves it. An error
    /// leaves it where it was.
    fn leave<'a>(self, begun: &Begun<'a>, stopped: StoppedAgent<'_>) -> Result<Left<'a>> {
        let svc = begun.svc;
        let doomed = stopped.reserve(svc)?;
        let leaving = doomed.leaving(&begun.at.name(), &begun.by)?;
        let to = self.to.root();
        // Listed before it is there, so its files are never somewhere no agent
        // is shown for.
        svc.store.list_repo(to)?;
        let landed = Landed::by_rename(begun, &self.to, self.makes)?;
        Ok(Left {
            landed,
            leaving,
            background: stopped.into_background(),
        })
    }
}
