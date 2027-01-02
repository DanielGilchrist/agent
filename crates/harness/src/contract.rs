//! What `core` and the TUI count on from every harness, run against each one in
//! the registry. A harness says how its conversations look in [`Bench`].

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use agent_core::activity::{AgentId, Current, Event, Input, MainEvent, Talk, TranscriptRef};
use agent_core::conversation::OwnConversation;
use agent_core::names::Prompt;
use agent_core::ports::{Harness, LaunchCtx, Launching, Maker};
use agent_core::record::PendingPrompt;
use agent_core::testing::{last_in, never_launched, unrecorded};
use agent_core::transcript::{CommandOutput, Progress, TranscriptSpeaker};
use serde_json::json;

use crate::registry::{Entry, builtins};

pub(crate) trait Bench: Harness {
    /// Writes a conversation that was held in `workdir`, with its links
    /// resolved, as the harness would have left it.
    fn hold(&self, workdir: &Path, held: &Held) -> TranscriptRef;
    /// The title it gave what was `held`, if it gives any.
    fn title_of(&self, held: &Held) -> Option<&'static str> {
        Some(held.title)
    }
    /// The payload its hook sends when the user prompts the agent in `at`.
    fn prompted(&self, at: &TranscriptRef, prompt: &str) -> String;
}

/// A conversation of one prompt and its answer, held at `hour` of the 28th of
/// December 2026 UTC, which is from 1 to 11.
pub(crate) struct Held {
    pub(crate) prompt: &'static str,
    pub(crate) answer: &'static str,
    pub(crate) title: &'static str,
    pub(crate) hour: u32,
}

impl Held {
    pub(crate) fn at(hour: u32) -> Self {
        Self {
            prompt: "Fix the login",
            answer: "The login is fixed.",
            title: "Login fix",
            hour,
        }
    }

    pub(crate) fn time(&self) -> SystemTime {
        const DAY: Duration = Duration::from_hours(499_560);
        SystemTime::UNIX_EPOCH + DAY + Duration::from_hours(self.hour.into())
    }

    pub(crate) fn millis(&self) -> u128 {
        let since = self.time().duration_since(SystemTime::UNIX_EPOCH);
        since.expect("after the epoch").as_millis()
    }

    pub(crate) fn stamp(&self) -> String {
        format!("2026-12-28T{:02}:00:00.000Z", self.hour)
    }
}

pub(crate) fn create_db(db: &Path, sql: &str) {
    std::fs::create_dir_all(db.parent().expect("parent")).expect("dir");
    let status = Command::new("sqlite3")
        .arg(db)
        .arg(sql)
        .status()
        .expect("sqlite3 runs");
    assert!(status.success());
}

struct Setup {
    _temp: tempfile::TempDir,
    builtin: Entry,
    id: String,
    bench: Box<dyn Bench>,
    work: PathBuf,
    scratch: PathBuf,
}

impl Setup {
    fn of(builtin: Entry) -> Self {
        let temp = tempfile::tempdir().expect("a temp dir");
        let root = temp.path().canonicalize().expect("resolves");
        let [home, work, scratch] = ["home", "work", "scratch"].map(|name| root.join(name));
        for dir in [&home, &work, &scratch] {
            std::fs::create_dir(dir).expect("a dir");
        }
        Self {
            _temp: temp,
            builtin,
            id: (builtin.id)().to_string(),
            bench: (builtin.bench)(&home),
            work,
            scratch,
        }
    }

    fn hold(&self, hour: u32) -> TranscriptRef {
        self.bench.hold(&self.work, &Held::at(hour))
    }

    fn launch(&self, conversation: &OwnConversation, bootstrap: Option<&Prompt>) -> Launching {
        let launching = self.bench.launch(&LaunchCtx {
            session: &"fix".parse().expect("a name"),
            workdir: &self.work,
            conversation,
            bootstrap,
            report: Path::new("/bin/agent"),
            scratch: Some(&self.scratch),
            model: None,
        });
        launching.unwrap_or_else(|e| panic!("{}: {e}", self.id))
    }
}

fn each(test: impl Fn(&Setup)) {
    for &builtin in builtins() {
        test(&Setup::of(builtin));
    }
}

fn said_in(at: &TranscriptRef) -> Current {
    Current {
        at: at.clone(),
        talk: Talk::Spoken,
    }
}

fn spoken(at: &TranscriptRef) -> OwnConversation {
    last_in(said_in(at), [])
}

fn pending(prompt: &str, since: SystemTime) -> PendingPrompt {
    serde_json::from_value(json!({ "prompt": prompt, "since": since })).expect("a pending prompt")
}

fn files_under(dir: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(dir).expect("lists");
    entries
        .map(|entry| entry.expect("an entry").path())
        .flat_map(|path| {
            if path.is_dir() {
                files_under(&path)
            } else {
                vec![path]
            }
        })
        .collect()
}

#[test]
fn a_harness_goes_by_its_own_id_name_and_tag() {
    let mut taken = Vec::new();
    for &builtin in builtins() {
        let Setup { id, bench, .. } = Setup::of(builtin);
        assert_eq!(bench.id().to_string(), id);
        let marks = [
            id.clone(),
            bench.label().into(),
            format!("{:?}", bench.tag()),
        ];
        for mark in marks {
            assert!(!taken.contains(&mark), "{id}: {mark} is another's");
            taken.push(mark);
        }
    }
}

#[test]
fn a_table_with_a_key_the_harness_does_not_know_is_refused() {
    for &builtin in builtins() {
        let configured = |text: &str| {
            let table = text.parse().expect("toml");
            (builtin.configured)(Path::new("/h"), table)
        };
        assert!(configured("").is_ok(), "{}", (builtin.id)());
        assert!(configured("nope = 1").is_err(), "{}", (builtin.id)());
    }
}

#[test]
fn an_agent_never_launched_starts_a_conversation_of_its_own() {
    each(|at| {
        let found = at.hold(1);
        let opens = at.launch(&never_launched(), None).opens().clone();
        assert_eq!(opens.talk, Talk::Unspoken, "{}", at.id);
        assert_ne!(opens.at, found, "{}", at.id);
    });
}

#[test]
fn an_agent_goes_on_in_its_own_conversation_and_not_a_newer_one() {
    each(|at| {
        let own = at.hold(1);
        at.hold(2);
        let launching = at.launch(&spoken(&own), None);
        assert_eq!(*launching.opens(), said_in(&own), "{}", at.id);
        assert!(launching.spec().notes().is_empty(), "{}", at.id);
    });
}

#[test]
fn a_conversation_that_is_gone_is_said_and_no_other_takes_its_place() {
    each(|at| {
        let gone = Setup::of(at.builtin);
        let gone = TranscriptRef::new(gone.hold(1).as_str().replace(
            &*gone.work.parent().expect("a root").to_string_lossy(),
            &at.work.parent().expect("a root").to_string_lossy(),
        ));
        let other = at.hold(2);
        let launching = at.launch(&spoken(&gone), None);
        assert_eq!(launching.opens().talk, Talk::Unspoken, "{}", at.id);
        assert_ne!(launching.opens().at, other, "{}", at.id);
        assert_eq!(launching.spec().notes().len(), 1, "{}", at.id);
    });
}

#[test]
fn an_agent_whose_conversation_is_not_known_takes_the_newest_that_is_no_others() {
    each(|at| {
        let [older, newer] = [1, 2].map(|hour| at.hold(hour));
        let opens = |others: &[&TranscriptRef]| {
            let own = unrecorded(others.iter().map(|at| (*at).clone()));
            at.launch(&own, None).opens().clone()
        };
        assert_eq!(opens(&[]).at, newer, "{}", at.id);
        assert_eq!(opens(&[&newer]).at, older, "{}", at.id);
        assert_eq!(opens(&[&newer, &older]).talk, Talk::Unspoken, "{}", at.id);
    });
}

#[test]
fn a_launch_runs_the_program_in_the_working_directory_and_passes_the_prompt() {
    each(|at| {
        let own = spoken(&at.hold(1));
        for (conversation, prompt) in [
            (never_launched(), "Fix the\nlogout"),
            (own, "Fix the\nsignup"),
        ] {
            let prompt: Prompt = prompt.parse().expect("a prompt");
            let launching = at.launch(&conversation, Some(&prompt));
            let spec = launching.spec();
            assert_eq!(spec.program(), at.bench.program(), "{}", at.id);
            assert_eq!(spec.working_dir(), Some(&*at.work), "{}", at.id);
            let holds = |text: &str| text.contains(prompt.as_str());
            let typed = spec.argv().any(|arg| holds(&arg.to_string_lossy()));
            let kept = || {
                let files = files_under(&at.scratch);
                files
                    .iter()
                    .any(|file| std::fs::read_to_string(file).is_ok_and(|text| holds(&text)))
            };
            assert!(typed || kept(), "{}", at.id);
        }
    });
}

#[test]
fn what_a_launch_leaves_in_the_scratch_directory_is_the_harnesss() {
    each(|at| {
        at.launch(&never_launched(), None);
        for file in files_under(&at.scratch) {
            let inside = file.strip_prefix(&at.scratch).expect("inside");
            let maker = at.bench.maker(inside);
            assert_eq!(maker, Maker::Harness, "{}: {}", at.id, inside.display());
        }
        let maker = at.bench.maker(Path::new("notes.md"));
        assert_eq!(maker, Maker::Agent, "{}", at.id);
    });
}

#[test]
fn a_prompt_is_typed_whole_and_submitted() {
    each(|at| {
        let typed = at.bench.submit(&"two\nlines".parse().expect("a prompt"));
        let typed = String::from_utf8(typed).expect("text");
        assert!(typed.contains("two\nlines"), "{}: {typed:?}", at.id);
        assert!(typed.ends_with('\r'), "{}: {typed:?}", at.id);
    });
}

#[test]
fn a_prompt_is_reported_from_the_conversation_it_was_typed_in() {
    each(|at| {
        let own = at.hold(1);
        let payload = at.bench.prompted(&own, "Fix the logout");
        let reported = at.bench.event(&payload, &[&own]);
        let reported = reported.unwrap_or_else(|| panic!("{}: no event", at.id));
        let Event::Main(MainEvent::Prompted(Input::User(words))) = reported.event else {
            panic!("{}: {:?}", at.id, reported.event);
        };
        assert_eq!(String::from(words), "Fix the logout", "{}", at.id);
        let from = reported.conversation.map(|from| from.at);
        assert_eq!(from, Some(own), "{}", at.id);
    });
}

#[test]
fn a_payload_that_makes_no_sense_reports_nothing() {
    each(|at| {
        for payload in ["", "{", "[]", "{}", r#"{"hook_event_name":"Nope"}"#] {
            let reported = at.bench.event(payload, &[]);
            assert!(reported.is_none(), "{}: {payload}", at.id);
        }
    });
}

#[test]
fn a_prompt_counts_as_seen_only_from_when_it_was_sent() {
    each(|at| {
        let held = Held::at(2);
        let own = spoken(&at.hold(2));
        let seen = |prompt: &str, since| {
            let pending = pending(prompt, since);
            let seen = at.bench.acknowledged(&at.work, &own, &pending);
            seen.unwrap_or_else(|e| panic!("{}: {e}", at.id)).is_some()
        };
        let day = Duration::from_hours(24);
        assert!(seen(held.prompt, held.time() - day), "{}", at.id);
        let later = SystemTime::now() + day;
        assert!(!seen(held.prompt, later), "{}", at.id);
    });
}

#[test]
fn what_was_said_is_read_back() {
    each(|at| {
        let held = Held::at(1);
        let transcript = at.hold(1);
        let own = spoken(&transcript);

        let history = at.bench.conversation(&at.work, &own).expect("reads");
        let history = history.unwrap_or_else(|| panic!("{}: no conversation", at.id));
        let turns: Vec<_> = history
            .turns()
            .iter()
            .map(|turn| (turn.speaker, turn.text.as_str()))
            .collect();
        let said = [
            (TranscriptSpeaker::User, held.prompt),
            (TranscriptSpeaker::Assistant, held.answer),
        ];
        assert_eq!(turns, said, "{}", at.id);

        let detail = at.bench.activity_detail(&at.work, &own).expect("reads");
        let detail = detail.unwrap_or_else(|| panic!("{}: no activity", at.id));
        assert_eq!(detail.log.prompt.as_deref(), Some(held.prompt), "{}", at.id);
        let over = matches!(detail.progress, Progress::Finished { .. });
        assert!(over, "{}: {:?}", at.id, detail.progress);

        let Some(title) = at.bench.title_of(&held) else {
            return;
        };
        let read = at.bench.title(&transcript, None).expect("reads");
        let read = read.unwrap_or_else(|| panic!("{}: no title", at.id));
        let given = read.newest.as_ref().map(|given| given.title().as_str());
        assert_eq!(given, Some(title), "{}", at.id);
        let again = at.bench.title(&transcript, Some(&read.to)).expect("reads");
        let again = again.unwrap_or_else(|| panic!("{}: no title", at.id));
        assert_eq!((again.newest, again.to), (None, read.to), "{}", at.id);
    });
}

#[test]
fn an_agent_never_launched_has_nothing_to_read() {
    each(|at| {
        at.hold(1);
        let own = never_launched();
        let read = at.bench.conversation(&at.work, &own).expect("reads");
        assert_eq!(read, None, "{}", at.id);
        let read = at.bench.activity_detail(&at.work, &own).expect("reads");
        assert_eq!(read, None, "{}", at.id);
        let waiting = pending("Fix the login", SystemTime::UNIX_EPOCH);
        let seen = at.bench.acknowledged(&at.work, &own, &waiting);
        assert!(seen.expect("reads").is_none(), "{}", at.id);
    });
}

#[test]
fn a_subagent_or_command_that_was_never_started_is_not_found() {
    each(|at| {
        let own = spoken(&at.hold(1));
        for id in ["nope", "../../escape", "/etc/passwd"] {
            let log = at.bench.subagent(&at.work, &own, &AgentId::new(id));
            assert_eq!(log.expect("reads"), None, "{}: {id}", at.id);
            let task = id.parse().expect("a task");
            let output = at
                .bench
                .command_output(&at.work, Some(&at.scratch), &own, &task);
            let found = matches!(output, Ok(CommandOutput::Tail(_)));
            assert!(!found, "{}: {id}", at.id);
        }
    });
}
