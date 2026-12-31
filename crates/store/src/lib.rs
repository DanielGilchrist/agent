use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use agent_core::activity::{Activity, Move, Reported, TranscriptRef};
use agent_core::model::Group;
use agent_core::names::{GivenTitle, SessionName};
use agent_core::paths::{PathError, RepoRoot, home};
use agent_core::ports::{
    AgentRecord, Hint, Listing, OtherCase, Replaced, Store, StoreError, Unlisting,
};
use agent_core::tenancy::{Deletable, OwnName};
use nix::fcntl::{Flock, FlockArg};

mod config;
mod slot;

pub use config::FsConfigFile;
use slot::Slot;

/// Pins and agent records under `$XDG_STATE_HOME/<name>`, by the
/// name the program is installed under. Read-modify-write
/// cycles hold one advisory lock for the whole store, so the CLI and a
/// running TUI don't lose each other's updates. It is global because a hold
/// is one small read and an atomic rename, and a lock per session would
/// leave a file behind for each or race with `forget` removing it.
pub struct FsStore {
    dir: PathBuf,
}

impl FsStore {
    /// Replaces `name`'s activity with what `change` makes of it, if it has
    /// one.
    fn rewrite(
        &self,
        name: &SessionName,
        change: impl FnOnce(Activity) -> Activity,
    ) -> Result<(), StoreError> {
        let _lock = self.lock()?;
        let slot = self.activity_slot(name);
        let Ok(path) = slot.path() else {
            return Ok(());
        };
        let Some(activity) = Self::read_activity(path)? else {
            return Ok(());
        };
        let json = serde_json::to_vec(&change(activity)).expect("activity serializes");
        write_atomic(path, &json)
    }

    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn from_env() -> Result<Self, PathError> {
        let base = match std::env::var_os("XDG_STATE_HOME").map(PathBuf::from) {
            Some(dir) if dir.is_absolute() => dir,
            _ => home()?.join(".local/state"),
        };
        Ok(Self::new(base.join(agent_core::command::installed())))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn pins_path(&self) -> PathBuf {
        self.dir.join("pinned")
    }

    fn repos_path(&self) -> PathBuf {
        self.dir.join("repos")
    }

    fn closed_path(&self) -> PathBuf {
        self.dir.join("closed")
    }

    fn hint_path(&self, hint: Hint) -> PathBuf {
        self.dir.join("hints").join(hint.name())
    }

    fn selection_path(&self) -> PathBuf {
        self.dir.join("selected.json")
    }

    fn record_slot(&self, name: &SessionName) -> Slot {
        Slot::new(&self.dir.join("records"), name, ".json")
    }

    /// Takes away a link an agent left in place of a scratch directory.
    fn unlink(&self, scratch: &Path) -> Result<(), StoreError> {
        if scratch.is_symlink() {
            std::fs::remove_file(scratch).map_err(io_err(scratch))?;
            self.log(&format!("removed a link in place of {}", scratch.display()));
        }
        Ok(())
    }

    /// `.` and `..` are session names too, and would name the scratch root
    /// or the state directory itself, so they have no scratch directory.
    fn scratch_slot(&self, name: &SessionName) -> Result<Slot, StoreError> {
        let dir = self.dir.join("scratch");
        if matches!(name.as_str(), "." | "..") {
            return Err(StoreError::Io {
                path: dir.join(name.as_str()),
                source: io::Error::new(io::ErrorKind::InvalidInput, "not a directory of its own"),
            });
        }
        Ok(Slot::new(&dir, name, ""))
    }

    fn activity_dir(&self) -> PathBuf {
        self.dir.join("activity")
    }

    fn activity_slot(&self, name: &SessionName) -> Slot {
        Slot::new(&self.activity_dir(), name, ".json")
    }

    fn read_activity(path: &Path) -> Result<Option<Activity>, StoreError> {
        let contents = match std::fs::read(path) {
            Ok(contents) => contents,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io_err(path)(e)),
        };
        serde_json::from_slice(&contents)
            .map(Some)
            .map_err(|e| StoreError::Corrupt {
                path: path.to_path_buf(),
                detail: e.to_string(),
            })
    }

    fn lock(&self) -> Result<Flock<File>, StoreError> {
        std::fs::create_dir_all(&self.dir).map_err(io_err(&self.dir))?;
        let path = self.dir.join(".lock");
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(io_err(&path))?;
        Flock::lock(file, FlockArg::LockExclusive).map_err(|(_, errno)| StoreError::Io {
            path,
            source: io::Error::from(errno),
        })
    }

    /// Sets a corrupt activity file aside as `<name>.<time>-<n>.corrupt`
    /// and notes it in `errors.log`, so an agent's state can move on without
    /// the loss going unseen. Neither step may fail the caller: a hook has
    /// no way to say so and the TUI's terminal isn't a place to print.
    fn quarantine(&self, path: &Path, why: &StoreError) {
        let now = unix_seconds();
        let aside = (0..u32::MAX)
            .map(|n| path.with_extension(format!("{now}-{n}.corrupt")))
            .find(|candidate| !candidate.exists());
        if let Some(aside) = aside {
            let _ = std::fs::rename(path, aside);
        }
        self.log(&format!("replaced a corrupt activity file: {why}"));
    }

    /// Appends to `errors.log`, moving it to `errors.log.old` once it passes
    /// [`LOG_BYTES`].
    fn log(&self, message: &str) {
        let log = self.dir.join("errors.log");
        if std::fs::metadata(&log).is_ok_and(|m| m.len() > LOG_BYTES) {
            let _ = std::fs::rename(&log, self.dir.join("errors.log.old"));
        }
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(log) {
            let _ = writeln!(file, "[{}] {message}", unix_seconds());
        }
    }

    fn read_pins(&self) -> Result<Vec<SessionName>, StoreError> {
        let path = self.pins_path();
        let Some(contents) = read_optional(&path, std::fs::read_to_string)? else {
            return Ok(Vec::new());
        };
        contents
            .lines()
            .filter(|l| !l.is_empty())
            .map(|l| {
                l.parse().map_err(|e| StoreError::Corrupt {
                    path: path.clone(),
                    detail: format!("{e}"),
                })
            })
            .collect()
    }
}

impl FsStore {
    fn read_repos(&self) -> Result<Vec<RepoRoot>, StoreError> {
        let path = self.repos_path();
        let Some(contents) = read_optional(&path, std::fs::read_to_string)? else {
            return Ok(Vec::new());
        };
        contents
            .lines()
            .filter(|l| !l.is_empty())
            .map(|l| {
                RepoRoot::new(PathBuf::from(l)).map_err(|e| StoreError::Corrupt {
                    path: path.clone(),
                    detail: format!("{e}"),
                })
            })
            .collect()
    }

    /// Applies `change` to the listed repos under the store lock, writing
    /// only if it changed anything, and says whether it did.
    fn update_repos(&self, change: impl FnOnce(&mut Vec<RepoRoot>)) -> Result<bool, StoreError> {
        let _lock = self.lock()?;
        let before = self.read_repos()?;
        let mut repos = before.clone();
        change(&mut repos);
        if repos == before {
            return Ok(false);
        }
        let contents: String = repos
            .iter()
            .flat_map(|r| [r.path().to_string_lossy().into_owned(), "\n".into()])
            .collect();
        write_atomic(&self.repos_path(), contents.as_bytes())?;
        Ok(true)
    }

    /// The store lock has to be held.
    fn write_record_if(
        &self,
        name: &SessionName,
        before: Option<&AgentRecord>,
        record: &AgentRecord,
    ) -> Result<Replaced, StoreError> {
        if let Some(other) = self.other_case(name) {
            return Err(StoreError::OtherCase(other));
        }
        if self.record(name)?.as_ref() != before {
            return Ok(Replaced::Changed);
        }
        let json = serde_json::to_vec_pretty(record).expect("records serialize");
        write_atomic(self.record_slot(name).path()?, &json)?;
        Ok(Replaced::Done)
    }
}

const ONE_OFFS: &[u8] = b"one-offs";

fn line_of(group: &Group) -> &[u8] {
    match group {
        Group::Repo(root) => root.path().as_os_str().as_bytes(),
        Group::OneOffs => ONE_OFFS,
    }
}

#[derive(Clone, Copy)]
enum Stays {
    Closed,
    Open,
}

/// The group a line of `closed` names, or `None` for one this version can't
/// read.
fn closed_group(line: &[u8]) -> Option<Group> {
    if line == ONE_OFFS {
        return Some(Group::OneOffs);
    }
    let root = RepoRoot::new(PathBuf::from(OsStr::from_bytes(line))).ok()?;
    Some(Group::Repo(root))
}

/// How large `errors.log` grows before it is set aside.
const LOG_BYTES: u64 = 64 * 1024;

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn io_err(path: &Path) -> impl FnOnce(io::Error) -> StoreError + '_ {
    move |source| StoreError::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn read_optional<'p, T>(
    path: &'p Path,
    read: impl FnOnce(&'p Path) -> io::Result<T>,
) -> Result<Option<T>, StoreError> {
    match read(path) {
        Ok(contents) => Ok(Some(contents)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_err(path)(e)),
    }
}

/// Write via a temp file in the same directory and rename into place, so a
/// crash never leaves a truncated file.
fn write_atomic(path: &Path, contents: &[u8]) -> Result<(), StoreError> {
    let dir = path.parent().expect("store paths have a parent");
    std::fs::create_dir_all(dir).map_err(io_err(dir))?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(io_err(dir))?;
    tmp.write_all(contents).map_err(io_err(path))?;
    tmp.persist(path).map_err(|e| io_err(path)(e.error))?;
    Ok(())
}

impl FsStore {
    /// Applies `change` to the pins under the store lock, writing only if it
    /// changed anything.
    fn update_pins(&self, change: impl FnOnce(&mut Vec<SessionName>)) -> Result<(), StoreError> {
        let _lock = self.lock()?;
        let before = self.read_pins()?;
        let mut pins = before.clone();
        change(&mut pins);
        if pins == before {
            return Ok(());
        }
        let contents: String = pins.iter().flat_map(|p| [p.as_str(), "\n"]).collect();
        write_atomic(&self.pins_path(), contents.as_bytes())
    }
}

impl FsStore {
    fn read_closed(&self) -> Result<Vec<Vec<u8>>, StoreError> {
        let path = self.closed_path();
        let contents = read_optional(&path, std::fs::read)?.unwrap_or_default();
        Ok(contents
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .map(<[u8]>::to_vec)
            .collect())
    }

    fn rewrite_closed(&self, group: &Group, stays: Stays) -> Result<(), StoreError> {
        let added = match stays {
            Stays::Closed if line_of(group).contains(&b'\n') => {
                let why = "a repo path with a newline can't be saved";
                let why = io::Error::new(io::ErrorKind::InvalidInput, why);
                return Err(io_err(&self.closed_path())(why));
            }
            Stays::Closed => Some(line_of(group).to_vec()),
            Stays::Open => None,
        };
        let _lock = self.lock()?;
        let mut lines = self.read_closed()?;
        lines.retain(|line| closed_group(line).as_ref() != Some(group));
        lines.extend(added);
        let contents: Vec<u8> = lines
            .into_iter()
            .flat_map(|line| [line, vec![b'\n']])
            .flatten()
            .collect();
        write_atomic(&self.closed_path(), &contents)
    }
}

impl Store for FsStore {
    fn closed_groups(&self) -> Result<HashSet<Group>, StoreError> {
        let lines = self.read_closed()?;
        Ok(lines.iter().filter_map(|line| closed_group(line)).collect())
    }

    fn close_group(&self, group: &Group) -> Result<(), StoreError> {
        self.rewrite_closed(group, Stays::Closed)
    }

    fn open_group(&self, group: &Group) -> Result<(), StoreError> {
        self.rewrite_closed(group, Stays::Open)
    }

    fn hint_shown(&self, hint: Hint) -> Result<bool, StoreError> {
        let path = self.hint_path(hint);
        path.try_exists().map_err(io_err(&path))
    }

    fn mark_hint_shown(&self, hint: Hint) -> Result<(), StoreError> {
        write_atomic(&self.hint_path(hint), b"")
    }

    fn note(&self, message: &str) {
        self.log(message);
    }

    fn pinned(&self) -> Result<Vec<SessionName>, StoreError> {
        self.read_pins()
    }

    fn pin(&self, name: &SessionName) -> Result<(), StoreError> {
        self.update_pins(|pins| {
            if !pins.contains(name) {
                pins.push(name.clone());
            }
        })
    }

    fn unpin(&self, name: &SessionName) -> Result<(), StoreError> {
        self.update_pins(|pins| pins.retain(|p| p != name))
    }

    fn repos(&self) -> Result<Vec<RepoRoot>, StoreError> {
        self.read_repos()
    }

    fn list_repo(&self, repo: &RepoRoot) -> Result<Listing, StoreError> {
        let changed = self.update_repos(|repos| {
            if !repos.contains(repo) {
                repos.push(repo.clone());
            }
        })?;
        Ok(if changed {
            Listing::Added
        } else {
            Listing::AlreadyListed
        })
    }

    fn unlist_repo(&self, repo: &RepoRoot) -> Result<Unlisting, StoreError> {
        let changed = self.update_repos(|repos| repos.retain(|r| r != repo))?;
        Ok(if changed {
            Unlisting::Dropped
        } else {
            Unlisting::NotListed
        })
    }

    fn record(&self, name: &SessionName) -> Result<Option<AgentRecord>, StoreError> {
        let slot = self.record_slot(name);
        let Ok(path) = slot.path() else {
            return Ok(None);
        };
        let Some(contents) = read_optional(path, std::fs::read_to_string)? else {
            return Ok(None);
        };
        serde_json::from_str(&contents)
            .map(Some)
            .map_err(|e| StoreError::Corrupt {
                path: path.to_path_buf(),
                detail: e.to_string(),
            })
    }

    fn replace_record(
        &self,
        name: &SessionName,
        before: Option<&AgentRecord>,
        record: &AgentRecord,
    ) -> Result<Replaced, StoreError> {
        let _lock = self.lock()?;
        self.write_record_if(name, before, record)
    }

    fn replace_record_from(
        &self,
        from: &Deletable,
        name: &SessionName,
        before: Option<&AgentRecord>,
        record: &AgentRecord,
    ) -> Result<Replaced, StoreError> {
        let _lock = self.lock()?;
        if self.record(from.name())?.as_ref() != from.record() {
            return Ok(Replaced::Changed);
        }
        self.write_record_if(name, before, record)
    }

    fn other_case(&self, name: &SessionName) -> Option<OtherCase> {
        [self.record_slot(name), self.activity_slot(name)]
            .into_iter()
            .find_map(|slot| slot.other_case())
            .map(OtherCase::Agent)
            .or_else(|| {
                let other = self.scratch_slot(name).ok()?.other_case()?;
                let path = self.dir.join("scratch").join(other.as_str());
                Some(OtherCase::Scratch(path))
            })
    }

    fn recorded(&self) -> Result<Vec<SessionName>, StoreError> {
        let dir = self.dir.join("records");
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(io_err(&dir)(e)),
        };
        let mut names = Vec::new();
        for entry in entries {
            let path = entry.map_err(io_err(&dir))?.path();
            let named = path
                .file_name()
                .and_then(|file| file.to_str())
                .and_then(|file| file.strip_suffix(".json"))
                .and_then(|stem| stem.parse().ok());
            names.extend(named);
        }
        names.sort();
        Ok(names)
    }

    fn last_selected(&self) -> Result<Option<SessionName>, StoreError> {
        let path = self.selection_path();
        let Some(contents) = read_optional(&path, std::fs::read_to_string)? else {
            return Ok(None);
        };
        serde_json::from_str(&contents)
            .map(Some)
            .map_err(|e| StoreError::Corrupt {
                path,
                detail: e.to_string(),
            })
    }

    fn set_last_selected(&self, name: &SessionName) -> Result<(), StoreError> {
        let json = serde_json::to_vec(name).expect("names serialize");
        write_atomic(&self.selection_path(), &json)
    }

    fn forget(&self, session: &Deletable) -> Result<Replaced, StoreError> {
        let name = session.name();
        let lock = self.lock()?;
        let (record, activity) = (self.record_slot(name), self.activity_slot(name));
        if session.record().is_some() {
            record.path()?;
        }
        if self.record(name)?.as_ref() != session.record() {
            return Ok(Replaced::Changed);
        }
        for path in [record.path(), activity.path()].into_iter().flatten() {
            match std::fs::remove_file(path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(io_err(path)(e)),
                _ => {}
            }
        }
        drop(lock);
        self.unpin(name)?;
        Ok(Replaced::Done)
    }

    fn scratch(&self, name: &SessionName) -> Result<PathBuf, StoreError> {
        let _lock = self.lock()?;
        let slot = self.scratch_slot(name)?;
        let path = slot.path()?;
        self.unlink(path)?;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
            .map_err(io_err(path))?;
        Ok(path.to_path_buf())
    }

    fn save_handoff(&self, name: &SessionName, markdown: &str) -> Result<PathBuf, StoreError> {
        let path = self.scratch(name)?.join("handoff.md");
        write_atomic(&path, markdown.as_bytes())?;
        Ok(path)
    }

    fn existing_scratch(&self, name: &SessionName) -> Result<Option<PathBuf>, StoreError> {
        let slot = self.scratch_slot(name)?;
        let Ok(path) = slot.path() else {
            return Ok(None);
        };
        let found = read_optional(path, std::fs::symlink_metadata)?;
        Ok(found
            .filter(std::fs::Metadata::is_dir)
            .map(|_| path.to_path_buf()))
    }

    fn move_scratch(&self, from: &Deletable, to: &SessionName) -> Result<(), StoreError> {
        let _lock = self.lock()?;
        let to = self.scratch_slot(to)?;
        let to = to.path()?;
        match self.existing_scratch(from.name())? {
            Some(path) => {
                self.unlink(to)?;
                std::fs::rename(&path, to).map_err(io_err(to))
            }
            None => Ok(()),
        }
    }

    fn remove_scratch(&self, own: &OwnName) -> Result<(), StoreError> {
        let slot = self.scratch_slot(own.name())?;
        let lock = self.lock()?;
        let path = slot.path()?;
        // Deleting can be slow, and everyone's reports wait for the lock.
        drop(lock);
        match std::fs::remove_dir_all(path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(io_err(path)(e)),
            _ => Ok(()),
        }
    }

    fn report(&self, name: &SessionName, event: Reported) -> Result<(), StoreError> {
        let _lock = self.lock()?;
        let slot = self.activity_slot(name);
        let path = slot.path()?;
        let previous = match Self::read_activity(path) {
            Ok(previous) => previous,
            Err(corrupt @ StoreError::Corrupt { .. }) => {
                self.quarantine(path, &corrupt);
                None
            }
            Err(e) => return Err(e),
        };
        let next = Activity::next(previous, event, SystemTime::now());
        let json = serde_json::to_vec(&next).expect("activity serializes");
        write_atomic(path, &json)
    }

    fn acknowledge(&self, name: &SessionName) -> Result<(), StoreError> {
        self.rewrite(name, |activity| activity.acknowledged(SystemTime::now()))
    }

    fn apply(&self, name: &SessionName, to: &Move) -> Result<(), StoreError> {
        self.rewrite(name, |activity| activity.moved(to, SystemTime::now()))
    }

    fn entitle(
        &self,
        name: &SessionName,
        at: &TranscriptRef,
        title: &GivenTitle,
    ) -> Result<(), StoreError> {
        self.rewrite(name, |activity| activity.entitled(at, title.clone()))
    }

    fn activity(&self, name: &SessionName) -> Result<Option<Activity>, StoreError> {
        let slot = self.activity_slot(name);
        slot.path().map_or(Ok(None), Self::read_activity)
    }

    /// Unreadable files (corrupt, or from an older format) are left out
    /// rather than hiding everyone else's activity.
    fn activities(&self) -> Result<HashMap<SessionName, Activity>, StoreError> {
        let dir = self.activity_dir();
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(HashMap::new()),
            Err(e) => return Err(io_err(&dir)(e)),
        };
        let mut activities = HashMap::new();
        for path in entries.filter_map(Result::ok).map(|e| e.path()) {
            let name = path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| s.parse::<SessionName>().ok());
            if let (Some(name), Some("json")) = (name, path.extension().and_then(|e| e.to_str()))
                && let Ok(Some(activity)) = Self::read_activity(&path)
            {
                activities.insert(name, activity);
            }
        }
        Ok(activities)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_core::activity::{MainEvent, TranscriptRef};
    use agent_core::ports::{Probe, TranscriptStamp};
    use std::sync::atomic::Ordering;

    fn name(s: &str) -> SessionName {
        s.parse().expect("parses")
    }

    #[test]
    fn recorded_names_come_from_the_record_files_alone() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let store = FsStore::new(dir.path().to_path_buf());
        assert_eq!(store.recorded().expect("reads"), Vec::new());
        let record = AgentRecord::new("claude".parse().expect("parses"), None);
        put(&store, "b", &record);
        put(&store, "a", &record);
        std::fs::write(dir.path().join("records/notes.txt"), "x").expect("writes");
        std::fs::write(dir.path().join("records/bad name.json"), "x").expect("writes");
        assert_eq!(store.recorded().expect("reads"), [name("a"), name("b")]);
    }

    #[test]
    fn a_record_without_a_task_loads_and_one_with_a_task_keeps_all_of_it() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let store = FsStore::new(dir.path().to_path_buf());
        let harness: agent_core::ports::HarnessId = "claude".parse().expect("parses");
        put(&store, "old", &AgentRecord::new(harness.clone(), None));
        let path = dir.path().join("records/old.json");
        let written = std::fs::read_to_string(&path).expect("reads");
        assert!(!written.contains("task"), "{written}");
        std::fs::write(&path, r#"{"harness":"claude"}"#).expect("writes");
        let old = store.record(&name("old")).expect("loads").expect("kept");
        assert_eq!(old.task(), None);

        let task: agent_core::names::Prompt =
            "pull the stats\n\tand rank them".parse().expect("parses");
        let record = AgentRecord::with_no_repo(harness, task.clone());
        put(&store, "stats", &record);
        let again = record
            .clone()
            .relaunched(Some("go on".parse().expect("parses")));
        let replaced = store.replace_record(&name("stats"), Some(&record), &again);
        assert_eq!(replaced.expect("writes"), Replaced::Done);
        let read = store.record(&name("stats")).expect("loads").expect("kept");
        assert_eq!(read, again);
        assert_eq!(read.task(), Some(&task));
    }

    #[test]
    fn a_title_is_kept_with_an_activity_and_makes_none() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let store = FsStore::new(dir.path().to_path_buf());
        let stats = name("stats");
        let title: GivenTitle = "Graph".parse().expect("a title");
        let at = TranscriptRef::new("/t/a.jsonl");
        store.entitle(&stats, &at, &title).expect("runs");
        assert_eq!(store.activity(&stats).expect("reads"), None);

        let started = Reported::main(MainEvent::Started).at_transcript(Some(at.clone()));
        store.report(&stats, started).expect("reports");
        store.entitle(&stats, &at, &title).expect("writes");
        let kept = store.activity(&stats).expect("reads").expect("kept");
        assert_eq!(kept.current.expect("in one").title, Some(title));
    }

    #[test]
    fn pins_keep_their_order_and_round_trip() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let store = FsStore::new(dir.path().to_path_buf());
        store.pin(&name("b")).expect("succeeds");
        store.pin(&name("a")).expect("succeeds");
        store.pin(&name("b")).expect("succeeds");
        assert_eq!(
            store.pinned().expect("succeeds"),
            vec![name("b"), name("a")]
        );
        store.unpin(&name("b")).expect("succeeds");
        assert_eq!(store.pinned().expect("succeeds"), vec![name("a")]);
    }

    #[test]
    fn listed_repos_keep_their_order_and_round_trip() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let store = FsStore::new(dir.path().to_path_buf());
        let repo = |p: &str| RepoRoot::new(PathBuf::from(p)).expect("absolute");
        assert_eq!(
            store.list_repo(&repo("/src/b")).expect("store"),
            Listing::Added
        );
        assert_eq!(
            store.list_repo(&repo("/src/a")).expect("store"),
            Listing::Added
        );
        assert_eq!(
            store.list_repo(&repo("/src/b")).expect("store"),
            Listing::AlreadyListed
        );
        assert_eq!(
            store.repos().expect("store"),
            vec![repo("/src/b"), repo("/src/a")]
        );
        assert_eq!(
            store.unlist_repo(&repo("/src/b")).expect("store"),
            Unlisting::Dropped
        );
        assert_eq!(
            store.unlist_repo(&repo("/src/b")).expect("store"),
            Unlisting::NotListed
        );
        assert_eq!(store.repos().expect("store"), vec![repo("/src/a")]);
        std::fs::write(dir.path().join("repos"), "relative\n").expect("writes");
        assert!(matches!(store.repos(), Err(StoreError::Corrupt { .. })));
    }

    #[test]
    fn corrupt_pins_are_an_error_not_an_empty_list() {
        let dir = tempfile::tempdir().expect("a temp dir");
        std::fs::write(dir.path().join("pinned"), "ok\n-bad\n").expect("writes");
        let store = FsStore::new(dir.path().to_path_buf());
        assert!(matches!(store.pinned(), Err(StoreError::Corrupt { .. })));
        assert!(store.pin(&name("x")).is_err());
    }

    #[test]
    fn records_round_trip_and_forget_unpins() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let store = FsStore::new(dir.path().to_path_buf());
        let record = AgentRecord::new(
            "claude".parse().expect("parses"),
            Some("go".parse().expect("parses")),
        );
        put(&store, "a", &record);
        store.pin(&name("a")).expect("succeeds");
        assert_eq!(
            store.record(&name("a")).expect("succeeds"),
            Some(record.clone())
        );
        forget(&store, Some(&record));
        assert_eq!(store.record(&name("a")).expect("succeeds"), None);
        assert_eq!(
            store.pinned().expect("succeeds"),
            [] as [agent_core::names::SessionName; 0]
        );
    }

    fn put(store: &dyn Store, agent: &str, record: &AgentRecord) {
        let replaced = store.replace_record(&name(agent), None, record);
        assert_eq!(replaced.expect("writes"), Replaced::Done);
    }

    /// Forgets `a`, whose record is `record`.
    fn forget(store: &dyn Store, record: Option<&AgentRecord>) {
        let a = Deletable::for_testing(name("a"), record.cloned());
        assert_eq!(store.forget(&a).expect("succeeds"), Replaced::Done);
    }

    fn asking(prompt: &str) -> AgentRecord {
        AgentRecord::new(
            "claude".parse().expect("parses"),
            Some(prompt.parse().expect("parses")),
        )
    }

    fn a_record_is_replaced_only_while_it_is_the_one_that_was_read(store: &dyn Store) {
        let (first, second, third) = (asking("first"), asking("second"), asking("third"));
        let replace = |before: Option<&AgentRecord>, record| {
            store
                .replace_record(&name("a"), before, record)
                .expect("writes")
        };
        assert_eq!(replace(Some(&first), &second), Replaced::Changed);
        assert_eq!(store.record(&name("a")).expect("reads"), None);
        assert_eq!(replace(None, &first), Replaced::Done);
        assert_eq!(replace(Some(&first), &second), Replaced::Done);
        for stale in [None, Some(&first)] {
            assert_eq!(replace(stale, &third), Replaced::Changed);
        }
        assert_eq!(store.record(&name("a")).expect("reads"), Some(second));
    }

    #[test]
    fn both_stores_refuse_to_replace_a_record_that_changed() {
        let dir = tempfile::tempdir().expect("a temp dir");
        a_record_is_replaced_only_while_it_is_the_one_that_was_read(&FsStore::new(
            dir.path().to_path_buf(),
        ));
        a_record_is_replaced_only_while_it_is_the_one_that_was_read(
            &agent_core::testing::MemStore::default(),
        );
    }

    #[test]
    fn of_several_writers_that_read_the_same_record_exactly_one_replaces_it() {
        const WRITERS: usize = 8;
        let dir = tempfile::tempdir().expect("a temp dir");
        let store = FsStore::new(dir.path().to_path_buf());
        let together = std::sync::Barrier::new(WRITERS);
        for _ in 0..50 {
            let before = store.record(&name("a")).expect("reads");
            let won: Vec<AgentRecord> = std::thread::scope(|scope| {
                let writers: Vec<_> = (0..WRITERS)
                    .map(|i| {
                        let (store, together, before) = (&store, &together, before.as_ref());
                        scope.spawn(move || {
                            let record = asking(&format!("writer {i}"));
                            together.wait();
                            let replaced = store.replace_record(&name("a"), before, &record);
                            match replaced.expect("writes") {
                                Replaced::Done => Some(record),
                                Replaced::Changed => None,
                            }
                        })
                    })
                    .collect();
                writers
                    .into_iter()
                    .filter_map(|writer| writer.join().expect("joins"))
                    .collect()
            });
            assert_eq!(won.len(), 1, "{won:?}");
            assert_eq!(
                store.record(&name("a")).expect("reads").as_ref(),
                won.first()
            );
        }
    }

    fn a_record_is_written_for_another_only_while_both_are_as_read(store: &dyn Store) {
        let (old, new, later) = (asking("old"), asking("new"), asking("later"));
        put(store, "a", &old);
        let from = Deletable::for_testing(name("a"), Some(old.clone()));
        let write = |before: Option<&AgentRecord>, record| {
            store
                .replace_record_from(&from, &name("b"), before, record)
                .expect("writes")
        };
        assert_eq!(write(Some(&new), &later), Replaced::Changed);
        assert_eq!(write(None, &new), Replaced::Done);
        forget(store, Some(&old));
        assert_eq!(write(Some(&new), &later), Replaced::Changed);
        assert_eq!(store.record(&name("b")).expect("reads"), Some(new));
    }

    #[test]
    fn neither_store_writes_a_record_for_one_that_was_forgotten() {
        let dir = tempfile::tempdir().expect("a temp dir");
        a_record_is_written_for_another_only_while_both_are_as_read(&FsStore::new(
            dir.path().to_path_buf(),
        ));
        a_record_is_written_for_another_only_while_both_are_as_read(
            &agent_core::testing::MemStore::default(),
        );
    }

    fn forgetting_unpins_and_drops_only_the_record_that_was_read(store: &dyn Store) {
        let record = AgentRecord::new("claude".parse().expect("parses"), None);
        put(store, "a", &record);
        store.pin(&name("a")).expect("succeeds");
        store.pin(&name("b")).expect("succeeds");
        for read in [None, Some(asking("another"))] {
            let stale = Deletable::for_testing(name("a"), read);
            let forgot = store.forget(&stale).expect("succeeds");
            assert_eq!(forgot, Replaced::Changed);
        }
        assert_eq!(
            store.record(&name("a")).expect("succeeds").as_ref(),
            Some(&record)
        );
        assert_eq!(store.pinned().expect("succeeds"), [name("a"), name("b")]);
        forget(store, Some(&record));
        assert_eq!(store.record(&name("a")).expect("succeeds"), None);
        assert_eq!(store.pinned().expect("succeeds"), [name("b")]);
    }

    const SPELLINGS: [[&str; 2]; 2] = [["api", "API"], ["\u{e9}", "\u{c9}"]];

    fn another_spelling_of_a_name_reaches_only_what_is_its_own(
        store: &dyn Store,
        [api, other]: [&str; 2],
        ignores: bool,
    ) {
        let (api, other) = (name(api), name(other));
        let record = asking("theirs");
        let started = || Reported::main(MainEvent::Started);
        let refused = |changed: Result<(), StoreError>| match changed {
            Err(StoreError::OtherCase(OtherCase::Agent(name))) => assert!(ignores && name == api),
            changed => assert!(!ignores && changed.is_ok(), "{changed:?}"),
        };
        put(store, api.as_str(), &record);
        store.report(&api, started()).expect("reports");
        store.scratch(&api).expect("makes one");
        store.pin(&api).expect("pins");
        let activity = store.activity(&api).expect("reads");

        assert_eq!(
            store.other_case(&other),
            ignores.then(|| OtherCase::Agent(api.clone()))
        );
        assert_eq!(store.other_case(&api), None);
        assert_eq!(store.record(&other).expect("reads"), None);
        assert_eq!(store.activity(&other).expect("reads"), None);
        assert_eq!(store.existing_scratch(&other).expect("reads"), None);

        store.acknowledge(&other).expect("has nothing to change");
        store.pin(&other).expect("pins");
        let nothing = Deletable::for_testing(other.clone(), None);
        assert_eq!(store.forget(&nothing).expect("forgets"), Replaced::Done);
        let read = Deletable::for_testing(other.clone(), Some(record.clone()));
        refused(store.forget(&read).map(drop));
        refused(store.remove_scratch(&OwnName::for_testing(other.clone())));
        for before in [None, Some(&record)] {
            let replaced = store.replace_record(&other, before, &asking("mine"));
            if before.is_some() && !ignores {
                assert_eq!(replaced.expect("reads"), Replaced::Changed);
            } else {
                refused(replaced.map(drop));
            }
        }
        put(store, "b", &record);
        let from = Deletable::for_testing(name("b"), Some(record.clone()));
        let mine = asking("mine");
        let before = (!ignores).then_some(&mine);
        refused(
            store
                .replace_record_from(&from, &other, before, &mine)
                .map(drop),
        );
        refused(store.report(&other, started()));
        store.scratch(&name("b")).expect("makes one");
        refused(store.move_scratch(&from, &other));
        refused(store.scratch(&other).map(drop));

        assert_eq!(store.record(&api).expect("reads"), Some(record.clone()));
        assert_eq!(store.activity(&api).expect("reads"), activity);
        assert!(store.existing_scratch(&api).expect("reads").is_some());
        assert_eq!(store.pinned().expect("reads"), std::slice::from_ref(&api));
        if ignores {
            let its_own = Deletable::for_testing(api.clone(), Some(record));
            assert_eq!(store.forget(&its_own).expect("forgets"), Replaced::Done);
            let left = store.existing_scratch(&api).expect("reads").expect("one");
            assert_eq!(store.other_case(&other), Some(OtherCase::Scratch(left)));
            let replaced = store.replace_record(&other, None, &asking("mine"));
            assert!(
                matches!(replaced, Err(StoreError::OtherCase(OtherCase::Scratch(_)))),
                "{replaced:?}"
            );
            let own = OwnName::for_testing(api);
            store.remove_scratch(&own).expect("removes");
            put(store, other.as_str(), &asking("mine"));
        }
    }

    #[test]
    fn both_stores_keep_the_spellings_of_a_name_apart_on_either_kind_of_disk() {
        for spellings in SPELLINGS {
            let dir = tempfile::tempdir().expect("a temp dir");
            let [probe, other] = spellings.map(|name| dir.path().join(name));
            std::fs::write(probe, "").expect("writes");
            let ignores = other.exists();
            let store = FsStore::new(dir.path().to_path_buf());
            another_spelling_of_a_name_reaches_only_what_is_its_own(&store, spellings, ignores);
            for ignores in [true, false] {
                let store = agent_core::testing::MemStore::default();
                store.ignores_case.store(ignores, Ordering::SeqCst);
                another_spelling_of_a_name_reaches_only_what_is_its_own(&store, spellings, ignores);
            }
        }
    }

    #[test]
    fn a_scratch_directory_outlives_forgetting_and_goes_only_with_its_own_removal() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let store = FsStore::new(dir.path().to_path_buf());
        let scratch = store.scratch(&name("a")).expect("succeeds");
        assert_eq!(scratch, dir.path().join("scratch/a"));
        std::fs::write(scratch.join("notes.txt"), "x").expect("writes");
        let other = store.scratch(&name("b")).expect("succeeds");
        assert_eq!(store.scratch(&name("a")).expect("succeeds"), scratch);
        assert!(scratch.join("notes.txt").exists());
        forget(&store, None);
        assert!(scratch.join("notes.txt").exists());
        let own = OwnName::for_testing(name("a"));
        store.remove_scratch(&own).expect("succeeds");
        assert!(!scratch.exists());
        assert!(other.is_dir());
        store
            .remove_scratch(&own)
            .expect("nothing left is nothing to delete");
    }

    #[test]
    fn a_link_an_agent_left_in_or_for_its_scratch_directory_is_never_followed() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let store = FsStore::new(dir.path().join("state"));
        let mine = dir.path().join("mine");
        std::fs::create_dir(&mine).expect("makes");
        std::fs::write(mine.join("handoff.md"), "mine").expect("writes");
        let agent = name("a");
        let scratch = store.scratch(&agent).expect("succeeds");
        let link = |to: &Path, at: &Path| std::os::unix::fs::symlink(to, at).expect("links");

        link(&mine.join("handoff.md"), &scratch.join("handoff.md"));
        let saved = store.save_handoff(&agent, "talk").expect("succeeds");
        assert_eq!(saved, scratch.join("handoff.md"));
        assert!(!saved.is_symlink());
        assert_eq!(std::fs::read_to_string(&saved).expect("reads"), "talk");

        for to in [mine.as_path(), Path::new("nowhere")] {
            std::fs::remove_dir_all(&scratch).expect("removes");
            link(to, &scratch);
            assert_eq!(store.scratch(&agent).expect("succeeds"), scratch);
            assert!(!scratch.is_symlink());
            store.save_handoff(&agent, "talk").expect("succeeds");
        }

        let other = mine.join("A");
        std::fs::create_dir(&other).expect("makes");
        std::fs::remove_dir_all(&scratch).expect("removes");
        link(&other, &scratch);
        assert_eq!(store.other_case(&agent), None);
        assert_eq!(store.scratch(&agent).expect("succeeds"), scratch);

        let left = dir.path().join("state/scratch/b");
        link(&mine, &left);
        let from = Deletable::for_testing(agent, None);
        store.move_scratch(&from, &name("b")).expect("succeeds");
        assert!(left.is_dir() && !left.is_symlink());
        let kept = std::fs::read_to_string(mine.join("handoff.md"));
        assert_eq!(kept.expect("reads"), "mine");
    }

    #[test]
    fn a_scratch_directory_is_moved_once_and_never_onto_one_in_use() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let store = FsStore::new(dir.path().to_path_buf());
        let from = Deletable::for_testing(name("a"), None);
        let made = store.scratch(&name("a")).expect("succeeds");
        std::fs::write(made.join("notes"), "").expect("writes");
        for _ in 0..2 {
            store.move_scratch(&from, &name("b")).expect("succeeds");
            assert_eq!(store.existing_scratch(&name("a")).expect("reads"), None);
            let moved = store.existing_scratch(&name("b")).expect("reads");
            assert!(moved.expect("moved").join("notes").exists());
        }
        store.scratch(&name("a")).expect("succeeds");
        assert!(store.move_scratch(&from, &name("b")).is_err());
        assert!(store.existing_scratch(&name("a")).expect("reads").is_some());
    }

    #[test]
    fn an_existing_scratch_directory_is_found_and_a_missing_one_is_never_made() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let store = FsStore::new(dir.path().to_path_buf());
        assert_eq!(store.existing_scratch(&name("a")).expect("succeeds"), None);
        assert!(!dir.path().join("scratch/a").exists());
        let scratch = store.scratch(&name("a")).expect("succeeds");
        assert_eq!(
            store.existing_scratch(&name("a")).expect("succeeds"),
            Some(scratch)
        );
        let elsewhere = tempfile::tempdir().expect("a temp dir");
        std::os::unix::fs::symlink(elsewhere.path(), dir.path().join("scratch/b")).expect("links");
        assert_eq!(
            store.existing_scratch(&name("b")).expect("succeeds"),
            None,
            "a link is not a scratch directory"
        );
    }

    #[test]
    fn a_dot_session_name_has_no_scratch_directory() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let store = FsStore::new(dir.path().to_path_buf());
        for dots in [".", ".."] {
            assert!(store.scratch(&name(dots)).is_err(), "{dots}");
        }
        assert!(!dir.path().join("scratch").exists());
    }

    #[test]
    fn the_in_memory_store_forgets_like_the_file_store() {
        let dir = tempfile::tempdir().expect("a temp dir");
        forgetting_unpins_and_drops_only_the_record_that_was_read(&FsStore::new(
            dir.path().to_path_buf(),
        ));
        forgetting_unpins_and_drops_only_the_record_that_was_read(
            &agent_core::testing::MemStore::default(),
        );
    }

    #[test]
    fn a_hint_is_shown_until_it_is_marked() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let store = FsStore::new(dir.path().to_path_buf());
        assert!(!store.hint_shown(Hint::Keys).expect("succeeds"));
        store.mark_hint_shown(Hint::Keys).expect("succeeds");
        assert!(store.hint_shown(Hint::Keys).expect("succeeds"));
        let again = FsStore::new(dir.path().to_path_buf());
        assert!(again.hint_shown(Hint::Keys).expect("succeeds"));
    }

    #[test]
    fn the_last_selection_round_trips() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let store = FsStore::new(dir.path().to_path_buf());
        assert_eq!(store.last_selected().expect("succeeds"), None);
        store.set_last_selected(&name("fix")).expect("succeeds");
        assert_eq!(store.last_selected().expect("succeeds"), Some(name("fix")));
    }

    fn corrupt_files(dir: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .expect("reads")
            .map(|e| e.expect("entry").path())
            .filter(|p| p.extension().is_some_and(|e| e == "corrupt"))
            .collect()
    }

    #[test]
    fn a_note_lands_in_the_error_log() {
        let dir = tempfile::tempdir().expect("a temp dir");
        FsStore::new(dir.path().to_path_buf()).note("something odd");
        let log = std::fs::read_to_string(dir.path().join("errors.log")).expect("logged");
        assert!(
            log.starts_with('[') && log.trim_end().ends_with("something odd"),
            "{log}"
        );
    }

    #[test]
    fn corrupt_activity_files_are_replaced_but_set_aside_and_logged() {
        use agent_core::activity::MainEvent;
        let dir = tempfile::tempdir().expect("a temp dir");
        let store = FsStore::new(dir.path().to_path_buf());
        let activity = dir.path().join("activity");
        std::fs::create_dir_all(&activity).expect("creates");
        for bad in [&b"{not json"[..], &[0xff, 0xfe, 0x00][..]] {
            std::fs::write(activity.join("a.json"), bad).expect("writes");
            store
                .report(&name("a"), Reported::main(MainEvent::Started))
                .expect("reports");
            assert!(store.activities().expect("reads").contains_key(&name("a")));
        }
        let kept = corrupt_files(&activity);
        assert_eq!(kept.len(), 2, "{kept:?}");
        let log = std::fs::read_to_string(dir.path().join("errors.log")).expect("logged");
        assert_eq!(log.lines().count(), 2, "{log}");
        assert!(log.starts_with('[') && log.contains("a.json"), "{log}");
    }

    fn from_transcripts(event: impl Into<MainEvent>) -> Reported {
        Reported::main(event)
            .interrupted_in_transcript()
            .at_transcript(Some(TranscriptRef::new("/t/s.jsonl")))
    }

    fn stamp() -> TranscriptStamp {
        TranscriptStamp::new(1, None)
    }

    /// The move `found` proves for `activity` as it stands.
    fn proved(activity: &Activity, found: &Probe) -> Move {
        activity
            .probeable()
            .and_then(|(_, standing)| standing.moved_by(found))
            .expect("it moves")
    }

    #[test]
    fn an_interrupt_is_written_only_for_the_activity_it_was_proved_for_and_can_be_undone() {
        use agent_core::activity::{Input, State};
        let dir = tempfile::tempdir().expect("a temp dir");
        let store = FsStore::new(dir.path().to_path_buf());
        let prompt = || from_transcripts(MainEvent::Prompted(Input::User("go".into())));
        let read = || store.activities().expect("reads")[&name("a")].clone();
        let interrupt = || {
            proved(
                &read(),
                &Probe::Interrupted(stamp(), SystemTime::UNIX_EPOCH),
            )
        };
        store.report(&name("a"), prompt()).expect("reports");
        let stale = interrupt();
        store.report(&name("a"), prompt()).expect("reports");
        store.apply(&name("a"), &stale).expect("succeeds");
        assert!(matches!(read().state, State::Working { .. }));

        store.apply(&name("a"), &interrupt()).expect("succeeds");
        assert_eq!(read().state, State::Interrupted);

        let on = proved(&read(), &Probe::Going(stamp()));
        store.apply(&name("a"), &on).expect("succeeds");
        assert!(matches!(read().state, State::Working { .. }));
        store
            .apply(&name("never-reported"), &on)
            .expect("nothing to change is fine");
    }

    #[test]
    fn an_allowed_call_is_written_for_every_reader_only_for_the_question_it_was_proved_for() {
        use agent_core::activity::{About, Common, ToolId};
        use agent_core::ports::{CallSeen, CallsSeen};
        let dir = tempfile::tempdir().expect("a temp dir");
        let store = FsStore::new(dir.path().to_path_buf());
        let report = |event| {
            store
                .report(&name("a"), from_transcripts(event))
                .expect("reports");
        };
        let ask = || Common::Asked {
            question: "Bash: make".into(),
            about: About::Call {
                tool: "Bash".into(),
                target: None,
            },
        };
        let read = || {
            FsStore::new(dir.path().to_path_buf())
                .activity(&name("a"))
                .expect("reads")
                .expect("recorded")
        };
        let started = || {
            let started = CallSeen::Started(SystemTime::now());
            let seen = CallsSeen::of([(ToolId::new("t1"), started)]).expect("one started");
            proved(&read(), &Probe::Calls(stamp(), seen))
        };
        report(Common::ToolStarted {
            id: ToolId::new("t1"),
            tool: "Bash".into(),
            target: None,
        });
        report(ask());
        let stale = started();
        report(ask());
        store.apply(&name("a"), &stale).expect("succeeds");
        assert_eq!(read().asks().len(), 1);

        store.apply(&name("a"), &started()).expect("succeeds");
        assert_eq!(read().asks(), []);
        assert_eq!(read().current_tool().map(|t| t.name.as_str()), Some("Bash"));
    }

    #[test]
    fn the_error_log_is_set_aside_once_it_grows_large() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let store = FsStore::new(dir.path().to_path_buf());
        std::fs::write(dir.path().join("errors.log"), vec![b'x'; 70_000]).expect("writes");
        store.log("fresh");
        let log = std::fs::read_to_string(dir.path().join("errors.log")).expect("reads");
        assert_eq!(log.lines().count(), 1);
        assert!(dir.path().join("errors.log.old").exists());
    }

    #[test]
    fn closing_and_opening_a_group_leaves_what_another_writer_closed() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let [one, other] = [(); 2].map(|()| FsStore::new(dir.path().to_path_buf()));
        let odd = PathBuf::from(OsStr::from_bytes(b"/src/\xff"));
        let [web, odd] = [PathBuf::from("/src/web"), odd]
            .map(|path| Group::Repo(RepoRoot::new(path).expect("absolute")));
        assert_eq!(one.closed_groups().expect("reads"), HashSet::new());

        one.close_group(&Group::OneOffs).expect("writes");
        other.close_group(&web).expect("writes");
        other.close_group(&web).expect("writes");
        one.close_group(&odd).expect("writes");
        let all = HashSet::from([Group::OneOffs, web.clone(), odd.clone()]);
        assert_eq!(one.closed_groups().expect("reads"), all);

        one.open_group(&web).expect("writes");
        other.open_group(&web).expect("writes");
        let left = HashSet::from([Group::OneOffs, odd]);
        assert_eq!(other.closed_groups().expect("reads"), left);
    }

    #[test]
    fn a_repo_path_with_a_newline_is_refused_and_not_saved_as_another() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let store = FsStore::new(dir.path().to_path_buf());
        let split = RepoRoot::new("/src/a\n/src/web".into()).expect("absolute");
        let split = Group::Repo(split);
        assert!(store.close_group(&split).is_err());
        assert_eq!(store.closed_groups().expect("reads"), HashSet::new());
        store.open_group(&split).expect("nothing to open");
    }

    #[test]
    fn a_line_of_closed_that_cant_be_read_is_kept_and_closes_nothing() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let closed = dir.path().join("closed");
        std::fs::write(&closed, b"tag:later\n\xff\0\none-offs").expect("writes");
        let store = FsStore::new(dir.path().to_path_buf());
        let read = || store.closed_groups().expect("reads");
        assert_eq!(read(), HashSet::from([Group::OneOffs]));
        store.open_group(&Group::OneOffs).expect("writes");
        assert_eq!(read(), HashSet::new());
        let left = std::fs::read(&closed).expect("reads");
        assert_eq!(left, b"tag:later\n\xff\0\n");
    }

    #[test]
    fn a_closed_file_that_cant_be_opened_is_an_error() {
        let dir = tempfile::tempdir().expect("a temp dir");
        std::fs::create_dir(dir.path().join("closed")).expect("creates");
        let store = FsStore::new(dir.path().to_path_buf());
        assert!(store.closed_groups().is_err());
        assert!(store.close_group(&Group::OneOffs).is_err());
    }

    #[test]
    fn concurrent_pins_are_not_lost() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().to_path_buf();
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let path = path.clone();
                std::thread::spawn(move || {
                    FsStore::new(path)
                        .pin(&name(&format!("a{i}")))
                        .expect("succeeds");
                })
            })
            .collect();
        for h in handles {
            h.join().expect("succeeds");
        }
        assert_eq!(FsStore::new(path).pinned().expect("succeeds").len(), 8);
    }
}
