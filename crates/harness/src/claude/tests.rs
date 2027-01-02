use agent_core::activity::{Activity, Join, Launched, Lineage, Run};
use agent_core::ports::Store;
use agent_core::testing::{MemStore, last_in, never_launched, unrecorded};
use agent_core::transcript::{CallState, LogEntry};

use super::*;
use crate::claude::reading::Tail;
use crate::contract::{Bench, Held};

impl Bench for Claude {
    fn hold(&self, workdir: &Path, held: &Held) -> TranscriptRef {
        let id = SessionId::unused();
        let dir = self.project_dir(workdir);
        std::fs::create_dir_all(&dir).expect("a project");
        let path = dir.join(format!("{}.jsonl", id.as_str()));
        let title = serde_json::json!({
            "type": "ai-title",
            "aiTitle": held.title,
            "sessionId": id.as_str(),
        });
        let lines = [
            fixtures::typed("p", &held.stamp(), held.prompt),
            fixtures::said(&held.stamp(), held.answer),
            fixtures::ended(&held.stamp(), 1000),
            title.to_string(),
        ];
        std::fs::write(&path, lines.join("\n") + "\n").expect("writes");
        let file = std::fs::File::open(&path).expect("opens");
        // One last written before the worktree was made is a previous agent's.
        let made = std::fs::metadata(workdir).and_then(|m| m.modified());
        let hours = std::time::Duration::from_hours(held.hour.into());
        file.set_modified(made.expect("a time") + hours)
            .expect("sets mtime");
        transcript_ref(&path)
    }

    fn prompted(&self, at: &TranscriptRef, prompt: &str) -> String {
        serde_json::json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": session_of(at.path()).expect("an id").as_str(),
            "transcript_path": at.as_str(),
            "prompt": prompt,
        })
        .to_string()
    }
}

fn last<const N: usize>(at: &TranscriptRef, earlier: [&TranscriptRef; N]) -> OwnConversation {
    let current = Current {
        at: at.clone(),
        talk: Talk::Spoken,
    };
    let left = SystemTime::now() + std::time::Duration::from_secs(60);
    last_in(current, earlier.map(|at| (at.clone(), left)))
}

fn unspoken_in(at: &TranscriptRef, earlier: Option<&TranscriptRef>) -> OwnConversation {
    let current = Current {
        at: at.clone(),
        talk: Talk::Unspoken,
    };
    last_in(current, earlier.map(|at| (at.clone(), SystemTime::now())))
}

#[test]
fn claude_pastes_an_image_with_ctrl_v_alone() {
    let claude = Claude::new(Path::new("/h"), ClaudeSettings::default());
    assert_eq!(claude.paste_image(), Some(vec![0x16]));
}

#[test]
fn project_dir_matches_claude_codes_slugs() {
    let claude = Claude::new(Path::new("/h"), ClaudeSettings::default());
    assert_eq!(
        claude.project_dir(Path::new("/Users/d/.config")),
        Path::new("/h/.claude/projects/-Users-d--config")
    );
    assert_eq!(
        claude.project_dir(Path::new("/Users/d/repos/tools_cli")),
        Path::new("/h/.claude/projects/-Users-d-repos-tools-cli")
    );
}

#[test]
fn a_permission_mode_is_passed_only_when_one_is_chosen() {
    let home = tempfile::tempdir().expect("a temp dir");
    let launched = |mode: Option<&str>| {
        let mut claude = Claude::with_program(home.path(), "/usr/bin/true".into());
        claude.settings.permission_mode =
            mode.map(|mode| mode.to_owned().try_into().expect("a word"));
        let spec = claude
            .launch(&LaunchCtx {
                session: &"fix".parse().expect("parses"),
                workdir: home.path(),
                conversation: &never_launched(),
                bootstrap: None,
                report: Path::new("/bin/agent"),
                scratch: None,
                model: None,
            })
            .expect("succeeds")
            .spec()
            .clone();
        spec.arguments()
            .iter()
            .skip_while(|arg| *arg != "--permission-mode")
            .nth(1)
            .map(|mode| mode.to_string_lossy().into_owned())
    };
    assert_eq!(launched(None), None);
    assert_eq!(launched(Some("plan")).as_deref(), Some("plan"));
}

#[test]
fn the_scratch_directory_is_one_the_agent_may_write_to() {
    let home = tempfile::tempdir().expect("a temp dir");
    let work = tempfile::tempdir().expect("a temp dir");
    let claude = Claude::with_program(home.path(), "/usr/bin/true".into());
    let session = "fix".parse().expect("parses");
    let spec = claude
        .launch(&LaunchCtx {
            session: &session,
            workdir: work.path(),
            conversation: &never_launched(),
            bootstrap: None,
            report: Path::new("/bin/agent"),
            scratch: Some(Path::new("/state/scratch/fix")),
            model: None,
        })
        .expect("succeeds")
        .spec()
        .clone();
    let settings = spec
        .arguments()
        .iter()
        .skip_while(|a| *a != "--settings")
        .nth(1)
        .and_then(|a| a.to_str())
        .expect("settings");
    let settings: serde_json::Value = serde_json::from_str(settings).expect("json");
    assert_eq!(
        settings.pointer("/permissions/additionalDirectories"),
        Some(&serde_json::json!(["/state/scratch/fix"]))
    );
}

#[test]
fn only_what_claude_keeps_for_itself_in_a_temporary_root_is_its_own() {
    for own in [
        "cc-socks/70238.sock",
        "claude-host-501",
        "claude-security-guidance-501/slot0.lock",
        "claude-501/bash-edit-diff",
        "claude-501/-w-stats/9a5b3284-9d64-4ec3-8bf7-a0344080ac80/started",
        "claude-501/-w-stats/9a5b3284-9d64-4ec3-8bf7-a0344080ac80/tasks/b1.output",
        "claude-501/-w-stats/9a5b3284-9d64-4ec3-8bf7-a0344080ac80/images",
    ] {
        assert_eq!(
            made_in_temp_root(Path::new(own), "501"),
            Maker::Harness,
            "{own}"
        );
    }
    for theirs in [
        "notes.md",
        "claude-501",
        "claude-501/hits.txt",
        "claude-501/-w-stats",
        "claude-501/-w-stats/9a5b3284-9d64-4ec3-8bf7-a0344080ac80",
        "claude-501/-w-stats/9a5b3284-9d64-4ec3-8bf7-a0344080ac80/scratchpad/a.md",
        "claude-501/-w-stats/9a5b3284-9d64-4ec3-8bf7-a0344080ac80/notes/a.md",
        "claude-501/dod/src/tasks/plan.md",
        "claude-501/dod/9a5b3284-9d64-4ec3-8bf7-a0344080ac80/tasks/plan.md",
        "claude-501/-w-stats/src/tasks/plan.md",
        "claude-501/s/notes.md",
        "claude-501/s/652802808078/scratchpad/plan.md",
        "claude-502/s",
        "claude-notes/tasks",
        "tasks",
    ] {
        assert_eq!(
            made_in_temp_root(Path::new(theirs), "501"),
            Maker::Agent,
            "{theirs}"
        );
    }
}

#[test]
fn claudes_temporary_root_moves_into_the_scratch_directory_only_when_there_is_one() {
    let home = tempfile::tempdir().expect("a temp dir");
    let work = tempfile::tempdir().expect("a temp dir");
    let claude = Claude::with_program(home.path(), "/usr/bin/true".into());
    let session = "fix".parse().expect("parses");
    let launch = |scratch| {
        claude
            .launch(&LaunchCtx {
                session: &session,
                workdir: work.path(),
                conversation: &never_launched(),
                bootstrap: None,
                report: Path::new("/bin/agent"),
                scratch,
                model: None,
            })
            .expect("succeeds")
            .spec()
            .clone()
    };
    let temp_root = |spec: &LaunchSpec| {
        spec.environment()
            .iter()
            .find(|(k, _)| k == "CLAUDE_CODE_TMPDIR")
            .map(|(_, v)| v.clone())
    };
    assert_eq!(
        temp_root(&launch(Some(Path::new("/state/scratch/fix")))),
        Some("/state/scratch/fix".into())
    );
    assert_eq!(temp_root(&launch(None)), None);
}

#[test]
fn launches_fresh_with_the_bootstrap_then_resumes_the_newest_spoken_transcript() {
    let home = tempfile::tempdir().expect("a temp dir");
    let work = tempfile::tempdir().expect("a temp dir");
    let claude = Claude::with_program(home.path(), "/usr/bin/true".into());

    let go: Prompt = "--go".parse().expect("parses");
    let session = "fix".parse().expect("parses");
    let old = unrecorded([]);
    let ctx = |bootstrap| LaunchCtx {
        session: &session,
        workdir: work.path(),
        conversation: &old,
        bootstrap,
        report: Path::new("/bin/agent"),
        scratch: None,
        model: None,
    };
    let fresh = claude
        .launch(&ctx(Some(&go)))
        .expect("succeeds")
        .spec()
        .clone();
    let tail: Vec<_> = fresh.arguments().iter().rev().take(2).collect();
    assert_eq!(
        tail,
        ["--go", "--"],
        "the prompt can't be mistaken for a flag"
    );
    assert!(
        fresh
            .removed_environment()
            .iter()
            .any(|k| k == "CLAUDECODE")
    );

    let dir = claude.project_dir(&work.path().canonicalize().expect("exists"));
    std::fs::create_dir_all(&dir).expect("creates");
    let user = r#"{"type":"user","message":{"role":"user","content":"hi"}}"#;
    let at = |secs: u64, name: &str, body: &str| {
        let path = dir.join(format!("{name}.jsonl"));
        std::fs::write(&path, body).expect("writes");
        std::fs::File::open(&path)
            .expect("opens")
            .set_modified(SystemTime::now() + std::time::Duration::from_secs(secs))
            .expect("sets mtime");
    };
    at(
        1,
        "before-clear",
        &format!("{user}\n{user}\n{user}\n{user}\n"),
    );
    at(2, "after-clear", &format!("{user}\n"));
    at(3, "died-at-launch", r#"{"type":"summary"}"#);
    let resumed = claude.launch(&ctx(None)).expect("succeeds").spec().clone();
    let args = resumed.arguments();
    assert_eq!(
        args[args.len() - 2..],
        ["--resume", "after-clear"],
        "the newest the user spoke in, not the largest or the empty newer one"
    );
}

mod background_sessions {
    use agent_core::process::Argv;

    use super::*;
    use crate::claude::background::{Found, JobField, ProcStart, Unaddressed};
    use crate::claude::conversation::SessionId;
    use crate::claude::fixtures::{continued, user_line, write_at};
    use agent_core::ports::SurvivorState;
    use std::sync::{Arc, Mutex};

    fn is_background(argv: &[&str]) -> bool {
        let argv = Argv::new(argv.iter().map(|&arg| arg.to_owned()));
        background::is_background(&argv.expect("a program"))
    }

    #[test]
    fn claude_runs_its_background_sessions_in_a_daemon_a_pty_host_and_a_worker() {
        for argv in [
            &["/home/me/.local/bin/claude", "daemon", "run", "--origin"][..],
            &["/Users/My Name/bin/claude", "daemon", "run"],
            &["claude bg-pty-host", "--bg-pty-host", "/tmp/x", "200"],
            &["claude bg-spare", "--bg-spare", "/tmp/x"],
            &["claude bg-spare --bg-spare /tmp/x"],
        ] {
            assert!(is_background(argv), "{argv:?}");
        }
    }

    #[test]
    fn a_program_that_only_looks_like_a_background_session_is_none() {
        for argv in [
            &["claude"][..],
            &["claude", "--permission-mode", "auto"],
            &["claude", "bg-other"],
            &["/bin/zsh", "-c", "claude daemon run"],
            &["node", "bg-sync.js"],
            &["foo", "daemon", "run"],
            &["bash", "daemon run.sh"],
        ] {
            assert!(!is_background(argv), "{argv:?}");
        }
    }

    /// Processes that exit when told to stop and are never signalled,
    /// since a registered pid in these tests is the test's own.
    #[derive(Default)]
    struct Cooperative {
        stopped: Mutex<Vec<String>>,
    }

    impl Processes for Cooperative {
        fn started(&self, pid: agent_core::activity::Pid) -> Option<ProcStart> {
            let stopped = self.stopped.lock().expect("lock").is_empty();
            stopped.then(|| ProcStart::of(pid)).flatten()
        }

        fn stop_job(&self, job: &JobId) -> io::Result<()> {
            self.stopped
                .lock()
                .expect("lock")
                .push(job.as_str().to_string());
            Ok(())
        }

        fn terminate(&self, _: agent_core::activity::Pid) -> io::Result<()> {
            panic!("a test never signals a process")
        }
    }

    struct Project {
        _home: tempfile::TempDir,
        work: tempfile::TempDir,
        claude: Claude,
        dir: PathBuf,
        processes: Arc<Cooperative>,
    }

    impl Project {
        fn new() -> Self {
            let home = tempfile::tempdir().expect("a temp dir");
            let work = tempfile::tempdir().expect("a temp dir");
            let mut claude = Claude::with_program(home.path(), "/usr/bin/true".into());
            let processes = Arc::new(Cooperative::default());
            claude.processes = processes.clone();
            let dir = claude.project_dir(&work.path().canonicalize().expect("exists"));
            std::fs::create_dir_all(&dir).expect("creates");
            std::fs::create_dir_all(&claude.sessions).expect("creates");
            Self {
                _home: home,
                work,
                claude,
                dir,
                processes,
            }
        }

        fn transcript(&self, id: &str, lines: &[String], secs: u64) {
            write_at(&self.dir, id, lines, secs);
        }

        fn register(&self, file: &str, entry: Entry) {
            let pid = agent_core::activity::Pid::new(entry.pid).expect("a pid");
            let started = entry.started.unwrap_or_else(|| {
                ProcStart::of(pid)
                    .map(|s| s.to_string())
                    .unwrap_or_default()
            });
            let mut json = serde_json::json!({
                "pid": entry.pid,
                "sessionId": entry.session,
                "kind": entry.kind,
                "cwd": entry.cwd.unwrap_or_else(|| self.work.path().to_path_buf()),
                "procStart": started,
            });
            if let Some(job) = entry.job {
                json["jobId"] = job.into();
            }
            if entry.spare {
                json["spare"] = true.into();
            }
            if let Some(status) = entry.status {
                json["status"] = status.into();
            }
            std::fs::write(self.claude.sessions.join(file), json.to_string()).expect("writes");
        }

        fn launched(&self, bootstrap: Option<&Prompt>) -> Result<LaunchSpec, HarnessError> {
            self.launched_in(&unrecorded([]), bootstrap)
                .map(|launching| launching.spec().clone())
        }

        fn launched_in(
            &self,
            conversation: &OwnConversation,
            bootstrap: Option<&Prompt>,
        ) -> Result<Launching, HarnessError> {
            let session = "fix".parse().expect("parses");
            self.claude.launch(&LaunchCtx {
                session: &session,
                workdir: self.work.path(),
                conversation,
                bootstrap,
                report: Path::new("/bin/agent"),
                scratch: None,
                model: None,
            })
        }

        fn at(&self, id: &str) -> TranscriptRef {
            transcript_ref(&self.dir.join(format!("{id}.jsonl")))
        }

        fn tail(&self, bootstrap: Option<&Prompt>, n: usize) -> Vec<String> {
            let spec = self.launched(bootstrap).expect("launches");
            let args: Vec<String> = spec
                .arguments()
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            args[args.len().saturating_sub(n)..].to_vec()
        }

        fn search(&self, ids: &[&str]) -> crate::claude::background::Search {
            let mut ids = ids.iter().map(|id| SessionId::parse(id).expect("an id"));
            let first = ids.next().expect("an id");
            let conversation =
                crate::claude::conversation::Conversation::of(&self.dir, first).expect("reads");
            crate::claude::background::find(
                &self.claude.sessions,
                &conversation,
                Some(&self.work.path().canonicalize().expect("exists")),
            )
            .expect("reads")
        }
    }

    struct Entry<'a> {
        pid: u32,
        session: &'a str,
        kind: &'a str,
        job: Option<&'a str>,
        spare: bool,
        cwd: Option<PathBuf>,
        started: Option<String>,
        status: Option<&'a str>,
    }

    impl<'a> Entry<'a> {
        fn bg(session: &'a str, job: &'a str) -> Self {
            Self {
                pid: std::process::id(),
                session,
                kind: "bg",
                job: Some(job),
                spare: false,
                cwd: None,
                started: None,
                status: None,
            }
        }
    }

    fn jobs_of(found: Option<Found>) -> Option<String> {
        match found {
            Some(Found::Attachable(survivor)) => Some(survivor.job.as_str().to_string()),
            Some(Found::Unaddressable { .. } | Found::Pending(_) | Found::Elsewhere) | None => None,
        }
    }

    #[test]
    fn a_running_background_session_is_attached_to_by_its_job_id() {
        let project = Project::new();
        project.transcript("after-clear", &[user_line()], 1);
        assert_eq!(project.tail(None, 2), ["--resume", "after-clear"]);
        project.register("alive.json", Entry::bg("after-clear", "470bb73a"));
        let spec = project.launched(None).expect("launches");
        assert_eq!(spec.arguments(), ["attach", "470bb73a"]);
    }

    #[test]
    fn a_prompt_stops_the_background_session_and_resumes_the_conversation() {
        let project = Project::new();
        project.transcript("after-clear", &[user_line()], 1);
        project.register("alive.json", Entry::bg("after-clear", "470bb73a"));
        let go: Prompt = "--go".parse().expect("parses");
        assert_eq!(
            project.tail(Some(&go), 4),
            ["--resume", "after-clear", "--", "--go"]
        );
        assert_eq!(
            *project.processes.stopped.lock().expect("lock"),
            ["470bb73a"]
        );
    }

    #[test]
    fn a_transcript_the_conversation_left_with_the_newer_mtime_still_finds_its_fork() {
        let project = Project::new();
        project.transcript("old", &[user_line(), continued("old", "new")], 5);
        project.transcript("new", &[user_line(), user_line()], 1);
        assert_eq!(
            project.tail(None, 2),
            ["--resume", "new"],
            "the id that holds the messages, not the one named most recently"
        );
        project.register("alive.json", Entry::bg("new", "470bb73a"));
        let spec = project.launched(None).expect("launches");
        assert_eq!(spec.arguments(), ["attach", "470bb73a"]);
    }

    #[test]
    fn a_session_registered_under_any_id_of_the_chain_is_the_conversations() {
        let project = Project::new();
        project.transcript("a", &[user_line(), continued("a", "b")], 3);
        project.transcript("b", &[user_line(), continued("b", "c")], 2);
        project.transcript("c", &[user_line()], 1);
        for (i, id) in ["a", "b", "c"].into_iter().enumerate() {
            project.register("alive.json", Entry::bg(id, &format!("job{i}")));
            let spec = project.launched(None).expect("launches");
            assert_eq!(spec.arguments(), ["attach", format!("job{i}").as_str()]);
        }
    }

    #[test]
    fn a_fork_with_no_messages_is_attached_to_but_the_conversation_resumes_from_its_origin() {
        let project = Project::new();
        project.transcript("old", &[user_line(), continued("old", "stub")], 2);
        project.transcript("stub", &[r#"{"type":"summary"}"#.to_string()], 1);
        assert_eq!(project.tail(None, 2), ["--resume", "old"]);
        project.register("alive.json", Entry::bg("stub", "470bb73a"));
        let spec = project.launched(None).expect("launches");
        assert_eq!(spec.arguments(), ["attach", "470bb73a"]);
    }

    fn survivor_state(project: &Project, own: &OwnConversation) -> Option<SurvivorState> {
        match project
            .claude
            .survivor(Some(project.work.path()), own)
            .expect("looks")
        {
            Lookup::Survivor(survivor) => Some(survivor.state()),
            Lookup::NotYet(_) | Lookup::Elsewhere | Lookup::Gone => None,
        }
    }

    fn lookup(project: &Project) -> Lookup {
        project
            .claude
            .survivor(Some(project.work.path()), &unrecorded([]))
            .expect("looks")
    }

    #[test]
    fn stopping_runs_claude_stop_with_the_job_id_and_signalling_is_a_plain_sigterm() {
        let JobField::Valid(job) =
            serde_json::from_str::<JobField>(r#""470bb73a""#).expect("parses")
        else {
            panic!("a valid job id")
        };
        let stop = stop_command(OsStr::new("claude"), &job);
        assert_eq!(stop.get_program(), "claude");
        assert_eq!(stop.get_args().collect::<Vec<_>>(), ["stop", "470bb73a"]);
        let pid = agent_core::activity::Pid::new(4242).expect("a pid");
        let term = term_command(pid);
        assert_eq!(term.get_program(), "kill");
        assert_eq!(term.get_args().collect::<Vec<_>>(), ["-TERM", "4242"]);
    }

    #[test]
    fn a_process_still_registered_as_interactive_is_not_gone_but_not_stoppable_yet() {
        let project = Project::new();
        project.transcript("mine", &[user_line()], 1);
        project.register(
            "terminal.json",
            Entry {
                kind: "interactive",
                status: Some("busy"),
                ..Entry::bg("mine", "470bb73a")
            },
        );
        assert!(matches!(
            lookup(&project),
            Lookup::NotYet(SurvivorState::Busy)
        ));
        project.register("terminal.json", Entry::bg("mine", "470bb73a"));
        assert!(matches!(lookup(&project), Lookup::Survivor(_)));
    }

    #[test]
    fn an_interactive_process_in_another_directory_is_open_elsewhere_not_pending() {
        let project = Project::new();
        project.transcript("mine", &[user_line()], 1);
        let elsewhere = tempfile::tempdir().expect("a temp dir");
        project.register(
            "terminal.json",
            Entry {
                kind: "interactive",
                cwd: Some(elsewhere.path().to_path_buf()),
                ..Entry::bg("mine", "470bb73a")
            },
        );
        assert!(matches!(lookup(&project), Lookup::Elsewhere));
    }

    #[test]
    fn an_interactive_process_that_is_gone_a_spare_or_another_conversations_is_not_there() {
        let project = Project::new();
        project.transcript("mine", &[user_line()], 1);
        for (file, entry) in [
            (
                "gone",
                Entry {
                    kind: "interactive",
                    pid: 999_999_999,
                    ..Entry::bg("mine", "j1")
                },
            ),
            (
                "spare",
                Entry {
                    kind: "interactive",
                    spare: true,
                    ..Entry::bg("mine", "j2")
                },
            ),
            (
                "other",
                Entry {
                    kind: "interactive",
                    ..Entry::bg("someone-elses", "j3")
                },
            ),
        ] {
            project.register(&format!("{file}.json"), entry);
        }
        assert!(matches!(lookup(&project), Lookup::Gone));
    }

    #[test]
    fn a_survivor_is_the_conversations_process_and_says_whether_it_is_mid_task() {
        let project = Project::new();
        project.transcript("mine", &[user_line()], 1);
        assert_eq!(survivor_state(&project, &unrecorded([])), None);
        project.register("alive.json", Entry::bg("mine", "470bb73a"));
        assert_eq!(
            survivor_state(&project, &unrecorded([])),
            Some(SurvivorState::Idle)
        );
        project.register(
            "alive.json",
            Entry {
                status: Some("busy"),
                ..Entry::bg("mine", "470bb73a")
            },
        );
        assert_eq!(
            survivor_state(&project, &unrecorded([])),
            Some(SurvivorState::Busy)
        );
    }

    #[test]
    fn a_conversations_process_is_found_when_the_agents_directory_is_gone_or_unknown() {
        let project = Project::new();
        project.transcript("mine", &[user_line()], 1);
        project.register("alive.json", Entry::bg("mine", "470bb73a"));
        let mine = TranscriptRef::new(project.dir.join("mine.jsonl").to_string_lossy());
        let gone = project.work.path().join("gone");
        for workdir in [Some(gone.as_path()), None] {
            let look = |own: &_| project.claude.survivor(workdir, own).expect("looks");
            assert!(matches!(look(&last(&mine, [])), Lookup::Survivor(_)));
            assert!(matches!(look(&unrecorded([])), Lookup::Gone));
        }
    }

    #[test]
    fn a_process_running_a_session_cleared_without_a_message_is_found_through_the_hooks_transcript()
    {
        let project = Project::new();
        project.transcript("before", &[user_line()], 1);
        project.transcript("cleared", &[r#"{"type":"summary"}"#.to_string()], 2);
        project.register("alive.json", Entry::bg("cleared", "470bb73a"));
        assert_eq!(
            survivor_state(&project, &unrecorded([])),
            None,
            "nothing in the resumable chain names it"
        );
        let hooked = TranscriptRef::new(project.dir.join("cleared.jsonl").to_string_lossy());
        assert_eq!(
            survivor_state(&project, &last(&hooked, [])),
            Some(SurvivorState::Idle)
        );
    }

    #[test]
    fn a_clear_followed_by_a_message_resumes_the_new_session_and_one_without_resumes_the_old() {
        let project = Project::new();
        project.transcript("before", &[user_line()], 1);
        project.transcript("cleared", &[r#"{"type":"summary"}"#.to_string()], 2);
        assert_eq!(project.tail(None, 2), ["--resume", "before"]);
        project.transcript("cleared", &[user_line()], 2);
        assert_eq!(project.tail(None, 2), ["--resume", "cleared"]);
    }

    #[test]
    fn an_unreadable_registry_entry_of_the_conversation_is_an_error_for_a_stop() {
        let project = Project::new();
        project.transcript("mine", &[user_line()], 1);
        std::fs::write(
            project.claude.sessions.join("odd.json"),
            r#"{"pid":1,"sessionId":"mine","kind":"bg"}"#,
        )
        .expect("writes");
        assert!(
            project
                .claude
                .survivor(Some(project.work.path()), &unrecorded([]))
                .is_err()
        );
    }

    #[test]
    fn entries_that_are_not_this_conversations_running_worker_are_ignored() {
        let project = Project::new();
        project.transcript("mine", &[user_line()], 1);
        let ignored = [
            (
                "spare",
                Entry {
                    spare: true,
                    ..Entry::bg("mine", "j1")
                },
            ),
            (
                "spare-kind",
                Entry {
                    kind: "bg-spare",
                    ..Entry::bg("mine", "j2")
                },
            ),
            (
                "interactive",
                Entry {
                    kind: "interactive",
                    ..Entry::bg("mine", "j3")
                },
            ),
            ("other-conversation", Entry::bg("someone-elses", "j4")),
            (
                "gone",
                Entry {
                    pid: 999_999_999,
                    ..Entry::bg("mine", "j6")
                },
            ),
            (
                "pid-reused",
                Entry {
                    started: Some("Mon Jan  1 00:00:00 1990".into()),
                    ..Entry::bg("mine", "j7")
                },
            ),
        ];
        for (file, entry) in ignored {
            project.register(&format!("{file}.json"), entry);
        }
        std::fs::write(project.claude.sessions.join("junk.json"), "{").expect("writes");
        std::fs::write(project.claude.sessions.join("binary.json"), [0xff, 0xfe]).expect("writes");
        assert_eq!(project.tail(None, 2), ["--resume", "mine"]);
    }

    #[test]
    fn a_worker_in_another_directory_still_counts_but_one_in_the_agents_is_preferred() {
        let project = Project::new();
        project.transcript("mine", &[user_line()], 1);
        let elsewhere = tempfile::tempdir().expect("a temp dir");
        project.register(
            "a.json",
            Entry {
                cwd: Some(elsewhere.path().to_path_buf()),
                ..Entry::bg("mine", "faraway")
            },
        );
        let found = project.search(&["mine"]).found;
        assert_eq!(jobs_of(found).as_deref(), Some("faraway"));
        project.register("b.json", Entry::bg("mine", "nearby"));
        let found = project.search(&["mine"]).found;
        assert_eq!(jobs_of(found).as_deref(), Some("nearby"));
    }

    #[test]
    fn a_worker_with_a_job_id_is_preferred_to_one_without() {
        let project = Project::new();
        project.transcript("mine", &[user_line()], 1);
        project.register(
            "a.json",
            Entry {
                job: None,
                ..Entry::bg("mine", "")
            },
        );
        project.register("b.json", Entry::bg("mine", "reachable"));
        let found = project.search(&["mine"]).found;
        assert_eq!(jobs_of(found).as_deref(), Some("reachable"));
    }

    #[test]
    fn a_running_session_without_a_usable_job_id_is_reported_with_why_and_its_pid() {
        let project = Project::new();
        project.transcript("mine", &[user_line()], 1);
        project.register(
            "alive.json",
            Entry {
                job: None,
                ..Entry::bg("mine", "")
            },
        );
        let error = project.launched(None).expect_err("can't be attached");
        assert!(
            error.context.contains("no job id")
                && error.context.contains(&std::process::id().to_string()),
            "{}",
            error.context
        );
        assert!(
            project
                .launched(Some(&"go".parse().expect("parses")))
                .is_err(),
            "it can't be stopped either"
        );
    }

    #[test]
    fn a_job_id_that_could_pass_for_a_flag_is_malformed_and_said_so() {
        let project = Project::new();
        project.transcript("mine", &[user_line()], 1);
        project.register("alive.json", Entry::bg("mine", "--help"));
        let found = project.search(&["mine"]).found;
        assert!(
            matches!(
                found,
                Some(Found::Unaddressable {
                    why: Unaddressed::Malformed(ref raw),
                    ..
                }) if raw == "--help"
            ),
            "{found:?}"
        );
        let error = project.launched(None).expect_err("refused");
        assert!(error.context.contains("--help"), "{}", error.context);
    }

    #[test]
    fn job_ids_read_as_missing_malformed_or_valid() {
        let field = |json: &str| serde_json::from_str::<JobField>(json).expect("parses");
        assert_eq!(field("null"), JobField::Missing);
        assert!(matches!(field("\"470bb73a\""), JobField::Valid(_)));
        assert_eq!(field("\"-x\""), JobField::Malformed("-x".into()));
        assert_eq!(field("12"), JobField::Malformed("12".into()));
    }

    #[test]
    fn unreadable_entries_reach_the_launch_as_notes_not_as_output() {
        let project = Project::new();
        project.transcript("mine", &[user_line()], 1);
        std::fs::write(
            project.claude.sessions.join("odd.json"),
            r#"{"pid":1,"sessionId":"mine","kind":"bg"}"#,
        )
        .expect("writes");
        let spec = project.launched(None).expect("launches");
        assert!(
            spec.notes().iter().any(|n| n.contains("odd.json")),
            "{:?}",
            spec.notes()
        );
    }

    #[test]
    fn an_entry_of_the_conversation_that_cannot_be_read_is_reported_not_skipped_silently() {
        let project = Project::new();
        project.transcript("mine", &[user_line()], 1);
        std::fs::write(
            project.claude.sessions.join("odd.json"),
            r#"{"pid":1,"sessionId":"mine","kind":"bg"}"#,
        )
        .expect("writes");
        std::fs::write(
            project.claude.sessions.join("other.json"),
            r#"{"pid":1,"sessionId":"theirs"}"#,
        )
        .expect("writes");
        let search = project.search(&["mine"]);
        assert_eq!(search.found, None);
        assert_eq!(
            search.unreadable,
            [project.claude.sessions.join("odd.json")]
        );
    }

    #[test]
    fn a_conversation_is_looked_up_again_only_when_a_transcript_of_its_chain_changed() {
        let project = Project::new();
        project.transcript("a", &[user_line(), continued("a", "b")], 2);
        project.transcript("b", &[user_line()], 1);
        let id = |raw: &str| SessionId::parse(raw).expect("an id");
        let first = project
            .claude
            .chains
            .of(&project.dir, id("a"))
            .expect("reads");
        assert_eq!(first.resumable().as_str(), "b");
        std::fs::remove_file(project.dir.join("b.jsonl")).expect("removes");
        let again = project
            .claude
            .chains
            .of(&project.dir, id("a"))
            .expect("reads");
        assert_eq!(
            again.resumable().as_str(),
            "a",
            "the fork's transcript changed, so the chain is read again"
        );
    }

    #[test]
    fn a_transcript_is_continued_only_by_the_forks_made_from_it() {
        let project = Project::new();
        project.transcript("a", &[user_line(), continued("a", "b")], 2);
        project.transcript("b", &[user_line()], 1);
        project.transcript("other", &[user_line()], 1);
        let at = |id: &str| {
            TranscriptRef::new(project.dir.join(format!("{id}.jsonl")).to_string_lossy())
        };
        assert!(project.claude.continued(&at("a"), &at("b")));
        assert!(!project.claude.continued(&at("a"), &at("other")));
        assert!(!project.claude.continued(&at("b"), &at("a")));
    }

    fn unspoken() -> String {
        r#"{"type":"summary"}"#.to_string()
    }

    fn args_of(launching: &Launching) -> Vec<String> {
        let args = launching.spec().arguments().iter();
        let args: Vec<_> = args.map(|a| a.to_string_lossy().into_owned()).collect();
        args[args.len() - 2..].to_vec()
    }

    #[test]
    fn a_fork_with_no_messages_resumes_the_conversation_the_agent_was_in_before_it() {
        let project = Project::new();
        project.transcript("old", &[user_line(), continued("old", "stub")], 1);
        project.transcript("another", &[user_line()], 5);
        for written in [false, true] {
            if written {
                project.transcript("stub", &[unspoken()], 2);
            }
            let own = last(&project.at("stub"), [&project.at("old")]);
            let launching = project.launched_in(&own, None).expect("launches");
            assert_eq!(args_of(&launching), ["--resume", "old"]);
            assert_eq!(launching.opens().at, project.at("old"));
            assert_eq!(launching.spec().notes(), [""; 0]);
        }
    }

    #[test]
    fn a_clear_with_no_message_after_it_starts_a_new_conversation_and_not_the_one_cleared() {
        let project = Project::new();
        project.transcript("before", &[user_line()], 1);
        project.transcript("cleared", &[unspoken()], 2);
        let own = unspoken_in(&project.at("cleared"), Some(&project.at("before")));
        let launching = project.launched_in(&own, None).expect("launches");
        let args = args_of(&launching);
        assert_eq!(args[0], "--session-id");
        assert_eq!(launching.opens().at, project.at(&args[1]));
        assert!(
            launching.spec().notes().is_empty(),
            "nothing said in it is gone"
        );
    }

    #[test]
    fn the_newest_conversation_is_not_taken_from_an_agent_known_by_either_end_of_its_chain() {
        let project = Project::new();
        project.transcript("mine", &[user_line()], 1);
        project.transcript("a", &[user_line(), continued("a", "b")], 3);
        project.transcript("b", &[user_line()], 2);
        for theirs in ["a", "b"] {
            let own = unrecorded([project.at(theirs)]);
            let launching = project.launched_in(&own, None).expect("launches");
            assert_eq!(args_of(&launching), ["--resume", "mine"], "{theirs}");
        }
    }

    #[test]
    fn a_survivor_is_looked_for_in_the_agents_own_conversation_and_not_a_newer_one() {
        let project = Project::new();
        project.transcript("mine", &[user_line()], 1);
        project.transcript("another", &[user_line()], 2);
        project.register("alive.json", Entry::bg("another", "470bb73a"));
        let own = last(&project.at("mine"), []);
        assert_eq!(survivor_state(&project, &own), None);
        assert_eq!(survivor_state(&project, &never_launched()), None);
        project.register("alive.json", Entry::bg("mine", "470bb73a"));
        assert_eq!(survivor_state(&project, &own), Some(SurvivorState::Idle));
    }

    #[test]
    fn a_prompt_is_seen_only_once_a_conversation_of_the_agents_own_is_written_to() {
        let project = Project::new();
        let pending = agent_core::record::AgentRecord::new(
            Claude::harness_id(),
            Some("go".parse().expect("parses")),
        );
        let pending = pending.pending().expect("a prompt");
        let seen = |own: &OwnConversation| {
            project
                .claude
                .acknowledged(project.work.path(), own, pending)
                .expect("reads")
                .is_some()
        };
        project.transcript("another", &[user_line()], 5);
        let own = last(&project.at("mine"), []);
        assert!(!seen(&own));
        assert!(!seen(&never_launched()));
        assert!(!seen(&unrecorded([project.at("another")])));
        assert!(seen(&unrecorded([])));

        project.transcript("mine", &[user_line()], 1);
        assert!(seen(&own));
        let cleared_at = |left| {
            let own = last(&project.at("cleared"), []);
            let OwnConversation::Last { current, .. } = own else {
                panic!("in one");
            };
            last_in(current.current, [(project.at("mine"), left)])
        };
        let second = std::time::Duration::from_secs(1);
        assert!(
            seen(&cleared_at(pending.since + second)),
            "it was seen before the user cleared it away"
        );
        assert!(
            !seen(&cleared_at(pending.since - second)),
            "another agent went on in one this one had left"
        );
    }

    fn prompted(text: &str) -> String {
        crate::claude::fixtures::typed("p", "2026-11-08T10:00:00.000Z", text)
    }

    #[test]
    fn the_activity_is_read_from_the_conversations_live_transcript_not_a_superseded_one() {
        let project = Project::new();
        project.transcript(
            "old",
            &[prompted("from the old"), continued("old", "new")],
            5,
        );
        project.transcript("new", &[prompted("from the fork")], 1);

        let read = |own: &OwnConversation| {
            project
                .claude
                .activity_detail(project.work.path(), own)
                .expect("reads")
                .and_then(|t| t.log.prompt)
        };
        let hooked = TranscriptRef::new(project.dir.join("old.jsonl").to_string_lossy());
        assert_eq!(read(&last(&hooked, [])).as_deref(), Some("from the fork"));
        assert_eq!(read(&unrecorded([])).as_deref(), Some("from the fork"));
    }

    #[test]
    fn an_interrupt_is_looked_for_in_the_live_transcript_of_the_conversation() {
        let project = Project::new();
        project.transcript("old", &[prompted("go"), continued("old", "new")], 5);
        project.transcript(
            "new",
            &[
                prompted("go"),
                crate::claude::fixtures::stopped(
                    "p",
                    "2026-11-08T10:00:05.000Z",
                    "[Request interrupted by user]",
                ),
            ],
            1,
        );
        let hooked = TranscriptRef::new(project.dir.join("old.jsonl").to_string_lossy());
        let going = going_since("2026-11-08T10:00:00.000Z");
        let probe = project.claude.probe(&hooked, &going, None).expect("reads");
        assert!(matches!(probe, Probe::Interrupted(..)), "{probe:?}");
    }
}

/// `previous` after its hooks reported `event` at `stamp`.
fn hooked(previous: Option<Activity>, event: impl Into<MainEvent>, stamp: &str) -> Activity {
    Activity::next(
        previous,
        Reported::main(event)
            .interrupted_in_transcript()
            .at_transcript(Some(TranscriptRef::new("/p/s.jsonl"))),
        crate::kit::time::parse_time(stamp).expect("a time"),
    )
}

fn prompted_at(stamp: &str) -> Activity {
    hooked(None, MainEvent::Prompted(Input::User("go".into())), stamp)
}

fn standing_of(activity: &Activity) -> Standing {
    activity.probeable().expect("going").1
}

fn going_since(stamp: &str) -> Standing {
    standing_of(&prompted_at(stamp))
}

#[test]
fn launches_report_every_state_change_through_the_agent_binary() {
    let settings: serde_json::Value = serde_json::from_str(&launch_settings(
        Path::new("/my bin/agent"),
        "fix",
        &[PathBuf::from("/tmp")],
    ))
    .expect("json");
    let command = settings
        .pointer("/hooks/Stop/0/hooks/0/command")
        .and_then(serde_json::Value::as_str);
    assert_eq!(command, Some("'/my bin/agent' event fix"));
    assert_eq!(
        settings
            .pointer("/hooks/Notification/0/matcher")
            .and_then(serde_json::Value::as_str),
        Some("elicitation_dialog")
    );
    assert_eq!(
        settings.pointer("/permissions/additionalDirectories/0"),
        Some(&serde_json::json!("/tmp")),
        "directories go in the settings, as --add-dir asks to trust them on every launch"
    );
}

#[test]
fn hook_payloads_become_events() {
    let event = claude_event;
    let main = |e: MainEvent| Some(Reported::main(e));
    let common = |c: Common| Some(Reported::main(c));
    assert_eq!(
        event(
            r#"{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":"t1","tool_input":{"command":"cargo test\n--all"}}"#
        ),
        common(Common::ToolStarted {
            id: ToolId::new("t1"),
            tool: "Bash".into(),
            target: Some("cargo test".into())
        })
    );
    assert_eq!(
        event(
            r#"{"hook_event_name":"PermissionRequest","tool_name":"Bash","tool_input":{"command":"rm -rf tmp"}}"#
        ),
        common(Common::Asked {
            question: "Bash: rm -rf tmp".into(),
            about: About::Call {
                tool: "Bash".into(),
                target: Some("rm -rf tmp".into())
            }
        })
    );
    assert_eq!(
        event(
            r#"{"hook_event_name":"PreToolUse","tool_name":"AskUserQuestion","tool_use_id":"q1","tool_input":{"questions":[{"question":"Which DB?"}]}}"#
        ),
        common(Common::Asked {
            question: "Which DB?".into(),
            about: About::Tool(ToolId::new("q1"))
        })
    );
    assert_eq!(
        event(r#"{"hook_event_name":"SessionStart","source":"compact"}"#),
        main(MainEvent::Compacted)
    );
    assert_eq!(
        event(r#"{"hook_event_name":"SessionStart","source":"resume"}"#),
        main(MainEvent::Started)
    );
    assert_eq!(
        event(r#"{"hook_event_name":"StopFailure","error":"rate_limit"}"#),
        main(MainEvent::Failed("rate limit".into()))
    );
    assert_eq!(
        event(
            r#"{"hook_event_name":"UserPromptSubmit","prompt":"<agent-message from=\"a1\">done</agent-message>"}"#
        ),
        main(MainEvent::Prompted(Input::Notification))
    );
}

#[test]
fn subagent_payloads_say_which_subagent_they_came_from() {
    let event = claude_event;
    let a1 = |e: SubagentEvent| Some(Reported::subagent(AgentId::new("a1"), e));
    let a1_common = |c: Common| Some(Reported::subagent(AgentId::new("a1"), c));
    assert_eq!(
        event(
            r#"{"hook_event_name":"PermissionRequest","tool_name":"Bash","agent_id":"a1","tool_input":{"command":"ls"}}"#
        ),
        a1_common(Common::Asked {
            question: "Bash: ls".into(),
            about: About::Call {
                tool: "Bash".into(),
                target: Some("ls".into())
            }
        })
    );
    assert_eq!(
        event(r#"{"hook_event_name":"SubagentStart","agent_id":"a1","agent_type":"Explore"}"#),
        a1(SubagentEvent::Started {
            kind: "Explore".into()
        })
    );
    assert_eq!(
        event(r#"{"hook_event_name":"SubagentStop","agent_id":"a1"}"#),
        a1(SubagentEvent::Stopped)
    );
    assert_eq!(
        event(
            r#"{"hook_event_name":"PostToolUse","tool_name":"Agent","agent_id":null,"tool_use_id":"t9","tool_input":{"subagent_type":"general-purpose","description":"review"},"tool_response":{"status":"async_launched","agentId":"a1","description":"Adversarial review"}}"#
        ),
        a1(SubagentEvent::Launched {
            tool: ToolId::new("t9"),
            kind: "general-purpose".into(),
            description: "Adversarial review".into()
        })
    );
    assert_eq!(
        event(
            r#"{"hook_event_name":"Stop","agent_id":null,"last_assistant_message":"Waiting.","background_tasks":[{"id":"a1","type":"subagent","status":"running","agent_type":"Explore","description":"look"},{"id":"s1","type":"shell","status":"running","command":"cargo test","description":"tests"},{"id":"a2","type":"subagent","status":"completed"}]}"#
        ),
        Some(Reported::main(MainEvent::Finished {
            summary: Some("Waiting.".into()),
            running: vec![Background {
                id: AgentId::new("a1"),
                kind: "Explore".into(),
                description: Some("look".into())
            }],
            commands: CommandListing::Listed(vec![shell("s1", "cargo test", Some("tests"))])
        }))
    );
}

fn shell(id: &str, command: &str, description: Option<&str>) -> ListedCommand {
    ListedCommand {
        id: id.parse().expect("shows"),
        command: command.parse().expect("not blank"),
        description: description.map(Into::into),
    }
}

fn stop_listing(commands: CommandListing) -> Reported {
    Reported::main(MainEvent::Finished {
        summary: None,
        running: Vec::new(),
        commands,
    })
}

#[test]
fn a_stop_lists_only_shells_that_are_still_going() {
    assert_eq!(
        claude_event(
            r#"{"hook_event_name":"Stop","background_tasks":[{"id":"s1","type":"shell","status":"completed","command":"ls"},{"id":"s2","type":"shell","command":"make"},{"id":"s3","type":"shell","status":"pending","command":"npm start"},{"id":"s4","type":"shell","status":null,"command":"top"},{"id":"m1","type":"monitor","status":"running","command":"tail"}]}"#
        ),
        Some(stop_listing(CommandListing::Listed(vec![
            shell("s2", "make", None),
            shell("s3", "npm start", None),
            shell("s4", "top", None),
        ])))
    );
}

#[test]
fn an_unreadable_shell_does_not_hide_the_others() {
    assert_eq!(
        claude_event(
            r#"{"hook_event_name":"Stop","background_tasks":[7,{"id":"","type":"shell","command":"a"},{"id":"s0","type":"shell"},{"id":"s1","type":"shell","command":7},{"id":"s5","type":"shell","command":" \n "},{"id":"s2","type":"shell","command":"b"}]}"#
        ),
        Some(stop_listing(CommandListing::Listed(vec![shell(
            "s2", "b", None
        )])))
    );
}

#[test]
fn a_shell_whose_id_shows_nothing_is_skipped_like_one_with_no_id() {
    for blank in ["", " ", "\\u200b", "\\u0007", "\\ufe0f"] {
        let payload = format!(
            r#"{{"hook_event_name":"Stop","background_tasks":[{{"id":"{blank}","type":"shell","command":"a"}},{{"id":"s2","type":"shell","command":"b"}}]}}"#
        );
        assert_eq!(
            claude_event(&payload),
            Some(stop_listing(CommandListing::Listed(vec![shell(
                "s2", "b", None
            )]))),
            "{blank}"
        );
    }
}

#[test]
fn a_shells_command_and_description_are_kept_whole() {
    let long = "x".repeat(SNIPPET + 40);
    let payload = format!(
        r#"{{"hook_event_name":"Stop","background_tasks":[{{"id":"s1","type":"shell","command":"{long}\nsecond","description":"first\nsecond"}}]}}"#
    );
    assert_eq!(
        claude_event(&payload),
        Some(stop_listing(CommandListing::Listed(vec![shell(
            "s1",
            &format!("{long}\nsecond"),
            Some("first\nsecond")
        )])))
    );
}

#[test]
fn a_stop_without_a_readable_task_list_says_the_commands_are_unknown() {
    for payload in [
        r#"{"hook_event_name":"Stop"}"#,
        r#"{"hook_event_name":"Stop","background_tasks":null}"#,
        r#"{"hook_event_name":"Stop","background_tasks":"none"}"#,
        r#"{"hook_event_name":"Stop","background_tasks":{"id":"s1"}}"#,
    ] {
        assert_eq!(
            claude_event(payload),
            Some(stop_listing(CommandListing::Unknown)),
            "{payload}"
        );
    }
}

#[test]
fn a_non_string_command_does_not_drop_a_running_subagent_and_skips_a_shell() {
    assert_eq!(
        claude_event(
            r#"{"hook_event_name":"Stop","background_tasks":[{"id":"a1","type":"subagent","status":"running","command":["x"]},{"id":"s1","type":"shell","command":["x"]}]}"#
        ),
        Some(Reported::main(MainEvent::Finished {
            summary: None,
            running: vec![Background {
                id: AgentId::new("a1"),
                kind: "subagent".into(),
                description: None
            }],
            commands: CommandListing::Listed(Vec::new())
        }))
    );
}

#[test]
fn a_stop_with_an_empty_task_list_lists_no_commands() {
    assert_eq!(
        claude_event(r#"{"hook_event_name":"Stop","background_tasks":[]}"#),
        Some(stop_listing(CommandListing::Listed(Vec::new())))
    );
}

#[test]
fn a_subagent_stop_carrying_shells_reports_only_the_subagent_stopping() {
    assert_eq!(
        claude_event(
            r#"{"hook_event_name":"SubagentStop","agent_id":"a1","background_tasks":[{"id":"s1","type":"shell","command":"make"}]}"#
        ),
        Some(Reported::subagent(
            AgentId::new("a1"),
            SubagentEvent::Stopped
        ))
    );
}

#[test]
fn hooks_only_one_side_fires_are_dropped_from_the_other() {
    let event = claude_event;
    assert_eq!(event(r#"{"hook_event_name":"Stop","agent_id":"a1"}"#), None);
    assert_eq!(event(r#"{"hook_event_name":"SubagentStop"}"#), None);
}

#[test]
fn hooks_missing_an_id_they_need_are_dropped() {
    for payload in [
        r#"{"hook_event_name":"PreToolUse","tool_name":"Bash"}"#,
        r#"{"hook_event_name":"PreToolUse","tool_use_id":"t1"}"#,
        r#"{"hook_event_name":"PreToolUse","tool_use_id":"t1","tool_name":""}"#,
        r#"{"hook_event_name":"PermissionRequest","tool_input":{"command":"ls"}}"#,
        r#"{"hook_event_name":"PermissionDenied","tool_use_id":""}"#,
        r#"{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":""}"#,
        r#"{"hook_event_name":"PostToolUse","tool_input":{}}"#,
        r#"{"hook_event_name":"PostToolUseFailure"}"#,
        r#"{"hook_event_name":"SubagentStart","agent_id":""}"#,
        r#"{"hook_event_name":"Unheard","tool_use_id":"t1"}"#,
        r#"{"tool_use_id":"t1"}"#,
        "not json",
    ] {
        assert_eq!(claude_event(payload), None, "{payload}");
    }
}

#[test]
fn claude_tells_of_an_interrupt_only_in_its_transcript() {
    let reported = Claude::with_program(Path::new("/h"), "/usr/bin/true".into())
        .event(r#"{"hook_event_name":"Stop"}"#, &[])
        .expect("an event");
    assert_eq!(
        reported.interrupts,
        agent_core::activity::InterruptSignal::Transcript
    );
}

#[test]
fn a_conversation_resumed_in_a_moved_folder_stays_at_the_transcript_it_has() {
    let home = tempfile::tempdir().expect("a temp dir");
    let claude = Claude::with_program(home.path(), "/usr/bin/true".into());
    let projects = home.path().join(".claude/projects");
    let old = projects.join("-w--no-repo-stats");
    std::fs::create_dir_all(&old).expect("creates");
    for session in ["s0", "s1"] {
        crate::claude::fixtures::write_at(
            &old,
            session,
            &[crate::claude::fixtures::user_line()],
            0,
        );
    }
    let real = |session: &str| transcript_ref(&old.join(format!("{session}.jsonl")));
    let new = projects.join("-repos-stats");
    let promised = |session: &str| transcript_ref(&new.join(format!("{session}.jsonl")));

    let store = MemStore::default();
    let name = "stats".parse().expect("parses");
    let launched = Launched::Into {
        join: Join::Untraced,
        opens: Current {
            at: real("s1"),
            talk: Talk::Spoken,
        },
        run: Run::First {
            current: None,
            earlier: BTreeMap::from([(real("s0"), SystemTime::UNIX_EPOCH)]),
        },
    };
    let launched = Reported::main(MainEvent::Launched(launched));
    store.report(&name, launched).expect("reports");
    let hook = |hook: &str, session: &str, at: &TranscriptRef| {
        let at = at.as_str();
        let payload = format!(
            r#"{{"session_id":"{session}","transcript_path":"{at}","hook_event_name":{hook}}}"#
        );
        agent_core::ops::report(&store, &claude, &name, &payload, || Lineage::Untraced)
            .expect("reports");
        let activity = store.activity(&name).expect("reads").expect("one");
        let earlier: Vec<_> = activity.earlier().keys().cloned().collect();
        (activity.transcript().cloned().expect("in one"), earlier)
    };
    let resumed = r#""SessionStart","source":"resume""#;
    for (event, at) in [
        (resumed, promised("s1")),
        (r#""UserPromptSubmit","prompt":"more""#, real("s1")),
        (r#""Stop""#, real("s1")),
    ] {
        let now = hook(event, "s1", &at);
        assert_eq!(now, (real("s1"), vec![real("s0")]), "{event}");
    }
    let back = hook(resumed, "s0", &promised("s0"));
    assert_eq!(back, (real("s0"), vec![real("s1")]));
    let cleared = hook(r#""SessionStart","source":"clear""#, "s2", &promised("s2"));
    assert_eq!(cleared, (promised("s2"), vec![real("s0"), real("s1")]));
}

#[test]
fn the_subagents_of_a_moved_agent_are_beside_the_conversations_it_was_in() {
    let home = tempfile::tempdir().expect("a temp dir");
    let work = tempfile::tempdir().expect("a temp dir");
    let claude = Claude::with_program(home.path(), "/usr/bin/true".into());
    let old = home.path().join(".claude/projects/-w--no-repo-stats");
    let id = AgentId::new("a1");
    let dir = old.join("s1/subagents");
    std::fs::create_dir_all(&dir).expect("creates");
    std::fs::write(dir.join("agent-a1.jsonl"), PROMPT_LINE).expect("writes");
    let find = |own: &OwnConversation| claude.subagent(work.path(), own, &id).expect("reads");
    let was_in = |transcript: &Path| {
        let at = transcript_ref(transcript);
        let talk = Talk::Spoken;
        last_in(Current { at, talk }, [])
    };
    assert!(find(&was_in(&old.join("s1.jsonl"))).is_some());
    assert_eq!(find(&never_launched()), None);
    let outside = home.path().join("s1.jsonl");
    assert_eq!(find(&was_in(&outside)), None);
}

#[test]
fn a_denial_without_a_call_is_a_decline() {
    assert_eq!(
        claude_event(r#"{"hook_event_name":"PermissionDenied"}"#),
        Some(Reported::main(Common::Declined))
    );
}

#[test]
fn one_unreadable_background_task_does_not_hide_the_others() {
    assert_eq!(
        claude_event(
            r#"{"hook_event_name":"Stop","background_tasks":[7,{"id":"","type":"subagent"},{"id":"a1","type":"subagent"}]}"#
        ),
        Some(Reported::main(MainEvent::Finished {
            summary: None,
            running: vec![Background {
                id: AgentId::new("a1"),
                kind: "subagent".into(),
                description: None
            }],
            commands: CommandListing::Listed(Vec::new())
        }))
    );
}

#[test]
fn fields_of_an_unexpected_shape_are_left_out_not_fatal() {
    assert_eq!(
        claude_event(
            r#"{"hook_event_name":"PostToolUse","tool_use_id":"t1","tool_input":"ls","tool_response":"done"}"#
        ),
        Some(Reported::main(Common::ToolFinished {
            id: ToolId::new("t1")
        }))
    );
    assert_eq!(
        claude_event(
            r#"{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":"t1","tool_input":{"command":7,"url":"http://x"}}"#
        ),
        Some(Reported::main(Common::ToolStarted {
            id: ToolId::new("t1"),
            tool: "Bash".into(),
            target: Some("http://x".into())
        }))
    );
}

#[test]
fn line_prefixes_bound_a_long_line_and_keep_the_ones_after() {
    let text = format!("{}\nshort\nlast", "x".repeat(50));
    let read = |text: &[u8], max| -> Vec<Vec<u8>> {
        let lines = LinePrefixes::new(text, max).map(|line| Ok(line?.text));
        lines.collect::<io::Result<_>>().expect("reads")
    };
    let lines = read(text.as_bytes(), 10);
    assert_eq!(
        lines,
        [
            b"xxxxxxxxxx".to_vec(),
            b"short\n".to_vec(),
            b"last".to_vec()
        ]
    );
    assert_eq!(read(b"abcd", 4), [b"abcd".to_vec()]);
}

/// Gives one part at a time, with the end of the file after each.
struct Growing(Vec<&'static [u8]>, bool);

impl Read for Growing {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.1 = !self.1;
        if !self.1 || self.0.is_empty() {
            return Ok(0);
        }
        let part = self.0.remove(0);
        buf[..part.len()].copy_from_slice(part);
        Ok(part.len())
    }
}

#[test]
fn whole_lines_stop_at_one_being_written_even_if_it_is_finished_meanwhile() {
    for max in [2, 100] {
        let growing = Growing(vec![b"one\ntwo", b"-and-half\nthree\n"], false);
        let mut seen = Vec::new();
        let each = |line: &[u8]| seen.push(line.to_vec());
        let next = read_whole_lines(io::BufReader::new(growing), 5..u64::MAX, max, each);
        assert_eq!(next.expect("reads"), 5 + 4, "{max}");
        assert_eq!(seen.len(), 1, "{max}: {seen:?}");
    }
}

#[test]
fn a_user_prompt_after_a_huge_record_is_still_found() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let path = dir.path().join("t.jsonl");
    let huge = "y".repeat(usize::try_from(LINE_PREFIX_BYTES).expect("fits") * 3);
    std::fs::write(&path, format!("{{\"type\":\"queue\",\"x\":\"{huge}\"}}\n")).expect("writes");
    assert!(!has_user_prompt(&path).expect("reads"));
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .expect("opens");
    std::io::Write::write_all(&mut file, br#"{"type":"user","message":{}}"#).expect("writes");
    assert!(has_user_prompt(&path).expect("reads"));
}

#[test]
fn a_tail_says_whether_it_reaches_the_start() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let path = dir.path().join("t.jsonl");
    std::fs::write(&path, "aaaa\nbbbb\n").expect("writes");
    let mut file = std::fs::File::open(&path).expect("opens");
    assert_eq!(
        read_tail(&mut file, 10, 100, 100).expect("reads"),
        Tail::FromStart("aaaa\nbbbb\n".into())
    );
    assert_eq!(
        read_tail(&mut file, 10, 5, 5).expect("reads"),
        Tail::Partial("bbbb\n".into())
    );
}

const PROMPT_LINE: &str = r#"{"type":"user","isSidechain":true,"message":{"role":"user","content":"Review the diff.\nBe harsh."}}"#;
const CALL_LINE: &str = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Looking."},{"type":"tool_use","id":"tu1","name":"Read","input":{"file_path":"/a/b.rs"}}]}}"#;
const RESULT_LINE: &str = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu1","content":"fn main() {}\nmore"}]}}"#;
const LATER_LINE: &str = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"tu2","name":"Bash","input":{"command":"cargo test"}}]}}"#;

#[test]
fn a_subagent_transcript_reads_as_a_prompt_and_a_log() {
    assert_eq!(
        serde_json::from_str(PROMPT_LINE)
            .ok()
            .and_then(|r| prompt_of(&r))
            .as_deref(),
        Some("Review the diff.\nBe harsh.")
    );
    let text =
        format!("{PROMPT_LINE}\n{CALL_LINE}\n{RESULT_LINE}\n{LATER_LINE}\n{{\"type\":\"assi");
    let log = transcript::parse(&text).log;
    assert_eq!(log.len(), 3, "a record cut off mid-write is skipped");
    assert!(matches!(&log[0], LogEntry::Said { text, .. } if text == "Looking."));
    assert!(
        matches!(&log[2], LogEntry::Called(c) if c.state == CallState::Running && c.tool == "Bash")
    );
}

#[test]
fn the_log_keeps_only_the_newest_entries() {
    let text: String = (0..crate::kit::text::LOG_ENTRIES + 5)
        .map(|i| {
            format!(
                r#"{{"type":"assistant","message":{{"content":[{{"type":"text","text":"t{i}"}}]}}}}"#
            ) + "\n"
        })
        .collect();
    let parsed = transcript::parse(&text);
    assert_eq!(parsed.log.len(), crate::kit::text::LOG_ENTRIES);
    assert!(parsed.dropped);
    assert!(matches!(&parsed.log[0], LogEntry::Said { text, .. } if text == "t5"));
}

#[test]
fn a_finished_subagent_reports_its_last_message_and_its_model_and_times() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let path = dir.path().join("agent-a1.jsonl");
    let first =
        r#"{"type":"user","timestamp":"2026-11-08T10:00:00.000Z","message":{"content":"Do it."}}"#;
    let last = r#"{"type":"assistant","timestamp":"2026-11-08T10:06:02.000Z","message":{"content":[{"type":"text","text":"Done: all green."}]}}"#;
    std::fs::write(&path, format!("{first}\n{last}\n")).expect("writes");
    std::fs::write(
        dir.path().join("agent-a1.meta.json"),
        r#"{"finished":true,"model":"sonnet"}"#,
    )
    .expect("writes");
    let detail = read_subagent(&path).expect("reads");
    assert_eq!(
        detail.outcome,
        Outcome::Finished {
            report: Some("Done: all green.".into())
        }
    );
    assert_eq!(detail.log, [], "the report isn't also an entry");
    assert_eq!(detail.model.as_deref(), Some("sonnet"));
    assert!(!detail.truncated);
    let took = detail
        .last_heard
        .zip(detail.started)
        .map(|(end, start)| end.duration_since(start).expect("after").as_secs());
    assert_eq!(took, Some(362));

    std::fs::remove_file(dir.path().join("agent-a1.meta.json")).expect("removes");
    let running = read_subagent(&path).expect("reads");
    assert_eq!(running.outcome, Outcome::Running);
    assert_eq!(
        running.log.len(),
        1,
        "unfinished: its last words stay in the log"
    );
}

#[test]
fn a_subagent_is_running_stopped_or_finished_and_never_two_at_once() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let path = dir.path().join("agent-a1.jsonl");
    let meta = dir.path().join("agent-a1.meta.json");
    let first =
        r#"{"type":"user","timestamp":"2026-11-08T10:00:00.000Z","message":{"content":"Do it."}}"#;
    let error = r#"{"type":"assistant","isApiErrorMessage":true,"timestamp":"2026-11-08T10:00:05.000Z","message":{"content":[{"type":"text","text":"API Error: overloaded"}]}}"#;
    std::fs::write(&path, format!("{first}\n{error}\n")).expect("writes");
    assert_eq!(
        read_subagent(&path).expect("reads").outcome,
        Outcome::Stopped {
            reason: "API Error: overloaded".into()
        }
    );
    std::fs::write(&meta, r#"{"finished":true}"#).expect("writes");
    assert!(
        matches!(
            read_subagent(&path).expect("reads").outcome,
            Outcome::Finished { .. }
        ),
        "a finished subagent isn't stopped"
    );
}

#[test]
fn subagents_are_found_by_id_in_any_session_and_missing_or_partial_files_dont_fail() {
    let home = tempfile::tempdir().expect("a temp dir");
    let work = tempfile::tempdir().expect("a temp dir");
    let claude = Claude::with_program(home.path(), "/usr/bin/true".into());
    let work_path = work.path().canonicalize().expect("exists");
    let id = AgentId::new("a1");
    assert_eq!(
        claude
            .subagent(&work_path, &never_launched(), &id)
            .expect("no project"),
        None
    );

    let dir = claude.project_dir(&work_path).join("sess1/subagents");
    std::fs::create_dir_all(&dir).expect("creates");
    assert_eq!(
        claude
            .subagent(&work_path, &never_launched(), &id)
            .expect("no file"),
        None
    );

    let transcript = dir.join("agent-a1.jsonl");
    std::fs::write(&transcript, format!("{PROMPT_LINE}\n{CALL_LINE}\n{{\"type")).expect("writes");
    std::fs::write(dir.join("agent-a1.meta.json"), r#"{"finished":true}"#).expect("writes");
    let detail = claude
        .subagent(&work_path, &never_launched(), &id)
        .expect("reads")
        .expect("found");
    assert_eq!(
        detail.prompt.as_deref(),
        Some("Review the diff.\nBe harsh.")
    );
    assert!(matches!(detail.outcome, Outcome::Finished { .. }));
    assert_eq!(detail.log.len(), 2);

    std::fs::write(&transcript, "").expect("writes");
    let empty = claude
        .subagent(&work_path, &never_launched(), &id)
        .expect("reads")
        .expect("found");
    assert_eq!(empty.prompt, None);
    assert_eq!(empty.log, []);

    let hostile = AgentId::new("../x");
    assert_eq!(
        claude
            .subagent(&work_path, &never_launched(), &hostile)
            .expect("refused"),
        None
    );
}

#[test]
fn the_tail_keeps_whole_records_widens_for_a_huge_one_and_keeps_one_on_the_edge() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let tail = |body: &str, window: u64, max: u64| {
        let path = dir.path().join("t.jsonl");
        std::fs::write(&path, body).expect("writes");
        let mut file = std::fs::File::open(&path).expect("opens");
        let tail = read_tail(&mut file, body.len() as u64, window, max).expect("reads");
        tail.text().to_string()
    };
    let body = "aaaa\nbbbb\ncccc\n";
    assert_eq!(tail(body, 100, 100), body, "the whole file");
    assert_eq!(
        tail(body, 7, 7),
        "cccc\n",
        "the partial record before is dropped"
    );
    assert_eq!(
        tail(body, 5, 5),
        "cccc\n",
        "a record starting on the edge is kept"
    );
    let huge = format!("{}\n{}\n", "x".repeat(40), "y".repeat(40));
    assert_eq!(
        tail(&huge, 10, 10),
        "",
        "one record bigger than the limit is skipped"
    );
    assert_eq!(
        tail(&huge, 10, 60),
        format!("{}\n", "y".repeat(40)),
        "the window widens until it holds one"
    );
}

#[test]
fn the_newest_transcript_with_the_subagent_wins() {
    let home = tempfile::tempdir().expect("a temp dir");
    let work = tempfile::tempdir().expect("a temp dir");
    let claude = Claude::with_program(home.path(), "/usr/bin/true".into());
    let work_path = work.path().canonicalize().expect("exists");
    let project = claude.project_dir(&work_path);
    let write = |session: &str, secs: u64| {
        let dir = project.join(session).join("subagents");
        std::fs::create_dir_all(&dir).expect("creates");
        let path = dir.join("agent-a1.jsonl");
        std::fs::write(&path, PROMPT_LINE).expect("writes");
        std::fs::File::open(&path)
            .expect("opens")
            .set_modified(SystemTime::now() + std::time::Duration::from_secs(secs))
            .expect("sets mtime");
    };
    write("zzz-old", 1);
    write("aaa-new", 5);
    write("mmm-older", 0);
    let found = claude
        .subagent_file(&work_path, &never_launched(), &AgentId::new("a1"))
        .expect("reads")
        .expect("found");
    assert!(found.to_string_lossy().contains("aaa-new"));
}

#[test]
fn every_event_says_which_transcript_its_session_writes() {
    let payload = |extra: &str| {
        format!(
            r#"{{"hook_event_name":"UserPromptSubmit","prompt":"hi","transcript_path":"/p/s.jsonl"{extra}}}"#
        )
    };
    let transcript = |payload: &str| {
        claude_event(payload)
            .expect("an event")
            .conversation
            .map(|conversation| conversation.at)
    };
    let named = Some(TranscriptRef::new("/p/s.jsonl"));
    assert_eq!(transcript(&payload("")), named);
    assert_eq!(
        transcript(r#"{"hook_event_name":"SessionEnd","transcript_path":""}"#),
        None,
        "an empty path names nothing"
    );
    let tool = |extra: &str| {
        format!(
            r#"{{"hook_event_name":"PreToolUse","tool_use_id":"t","tool_name":"Bash","transcript_path":"/p/s.jsonl"{extra}}}"#
        )
    };
    assert_eq!(transcript(&tool(r#","agent_id":"a1""#)), named);
    assert_eq!(transcript(&tool("")), named);
}

#[test]
fn the_activity_is_read_from_the_agents_own_transcript_and_no_other() {
    let home = tempfile::tempdir().expect("a temp dir");
    let work = tempfile::tempdir().expect("a temp dir");
    let claude = Claude::with_program(home.path(), "/usr/bin/true".into());
    let dir = claude.project_dir(&work.path().canonicalize().expect("exists"));
    std::fs::create_dir_all(&dir).expect("creates");
    let prompt = |text: &str| {
        format!(
            r#"{{"type":"user","promptId":"p","timestamp":"2026-11-08T10:00:00.000Z","message":{{"role":"user","content":"{text}"}}}}"#
        )
    };
    let other = claude.projects.join("other-project");
    std::fs::create_dir_all(&other).expect("creates");
    let named = other.join("named.jsonl");
    std::fs::write(&named, prompt("from the hooks")).expect("writes");
    let outside = home.path().join("elsewhere.jsonl");
    std::fs::write(&outside, prompt("from outside")).expect("writes");
    let sneaky = format!("{}/../../elsewhere.jsonl", claude.projects.display());
    std::fs::write(dir.join("found.jsonl"), prompt("from the newest")).expect("writes");

    let detail = |own: &OwnConversation| {
        claude
            .activity_detail(work.path(), own)
            .expect("reads")
            .and_then(|t| t.log.prompt)
    };
    let at = TranscriptRef::new(named.to_string_lossy());
    assert_eq!(detail(&last(&at, [])).as_deref(), Some("from the hooks"));
    assert_eq!(detail(&unrecorded([])).as_deref(), Some("from the newest"));
    assert_eq!(detail(&never_launched()), None);
    for refused in [
        "relative.jsonl",
        "/etc/passwd",
        "/nowhere/else.jsonl",
        &outside.to_string_lossy(),
        sneaky.as_str(),
    ] {
        assert_eq!(
            detail(&last(&TranscriptRef::new(refused), [])),
            None,
            "{refused} isn't a transcript to read"
        );
    }
}

mod command_output {
    use super::*;
    use agent_core::transcript::Cut;

    struct Setup {
        _home: tempfile::TempDir,
        _tasks: tempfile::TempDir,
        claude: Claude,
        transcript: TranscriptRef,
        output: PathBuf,
    }

    fn task() -> TaskId {
        "b1".parse().expect("visible")
    }

    fn setup(announce: impl Fn(&Path) -> String) -> Setup {
        let home = tempfile::tempdir().expect("a temp dir");
        let tasks = tempfile::tempdir().expect("a temp dir");
        let mut claude = Claude::with_program(home.path(), "/usr/bin/true".into());
        claude.tasks = tasks.path().to_path_buf();
        let dir = tasks.path().join(format!(
            "claude-{}/-work/session/tasks",
            nix::unistd::getuid()
        ));
        std::fs::create_dir_all(&dir).expect("creates");
        let output = dir.join("b1.output");
        let project = claude.projects.join("proj");
        std::fs::create_dir_all(&project).expect("creates");
        let transcript = project.join("session.jsonl");
        std::fs::write(&transcript, announce(&output) + "\n").expect("writes");
        Setup {
            _home: home,
            _tasks: tasks,
            claude,
            transcript: TranscriptRef::new(transcript.to_string_lossy()),
            output,
        }
    }

    fn announces(output: &Path) -> String {
        let text = format!(
            "Command running in background with ID: b1. Output is being written to: {}. You will be notified",
            output.display()
        );
        format!(
            r#"{{"type":"user","toolUseResult":{{"backgroundTaskId":"b1"}},"message":{{"content":[{{"type":"tool_result","content":{}}}]}}}}"#,
            serde_json::to_string(&text).expect("json")
        )
    }

    fn read(s: &Setup) -> CommandOutput {
        s.claude
            .command_output(
                Path::new("/unused"),
                None,
                &last(&s.transcript, []),
                &task(),
            )
            .expect("reads")
    }

    #[test]
    fn the_tail_of_the_file_the_transcript_names_is_read() {
        let s = setup(announces);
        std::fs::write(&s.output, "building\ndone\n").expect("writes");
        let modified = std::fs::metadata(&s.output)
            .and_then(|m| m.modified())
            .expect("a time");
        assert_eq!(
            read(&s),
            CommandOutput::of("building\ndone\n".into(), Cut::Whole).changed_at(modified)
        );
    }

    #[test]
    fn a_file_that_has_been_removed_is_gone() {
        let s = setup(announces);
        assert_eq!(read(&s), CommandOutput::Gone);
    }

    #[test]
    fn a_transcript_that_never_names_the_command_leaves_its_output_unlocated() {
        let s = setup(|_| "{}".into());
        std::fs::write(&s.output, "x").expect("writes");
        assert_eq!(read(&s), CommandOutput::Unlocated);
    }

    #[test]
    fn a_path_outside_the_task_directory_is_an_error_and_is_never_read() {
        let elsewhere = tempfile::tempdir().expect("a temp dir");
        let secret = elsewhere.path().join("b1.output");
        std::fs::write(&secret, "secret").expect("writes");
        let s = setup(|_| announces(&secret));
        let failed = s
            .claude
            .command_output(
                Path::new("/unused"),
                None,
                &last(&s.transcript, []),
                &task(),
            )
            .expect_err("refused");
        let said = failed.to_string();
        assert!(
            said.contains("not under the task output directory"),
            "{said}"
        );
        assert!(!said.contains("secret"));
    }
}

mod command_output_layout {
    use super::*;
    use agent_core::transcript::Cut;
    use std::os::unix::fs::symlink;

    /// A conversation as Claude Code lays it out: the transcript the hooks
    /// report in session B, the subagent transcript that announced the
    /// task in session A's `subagents/`, and the output file under a
    /// session of its own.
    struct Layout {
        _home: tempfile::TempDir,
        tasks: tempfile::TempDir,
        scratch: tempfile::TempDir,
        work: tempfile::TempDir,
        claude: Claude,
        main_in_b: TranscriptRef,
        tasks_of: PathBuf,
    }

    fn task() -> TaskId {
        "ba8zzg27b".parse().expect("visible")
    }

    fn layout() -> Layout {
        let home = tempfile::tempdir().expect("a temp dir");
        let tasks = tempfile::tempdir().expect("a temp dir");
        let scratch = tempfile::tempdir().expect("a temp dir");
        let work = tempfile::tempdir().expect("a temp dir");
        let mut claude = Claude::with_program(home.path(), "/usr/bin/true".into());
        claude.tasks = tasks.path().to_path_buf();
        let project = claude.project_dir(&work.path().canonicalize().expect("exists"));
        std::fs::create_dir_all(project.join("session-a/subagents")).expect("creates");
        let main_in_b = project.join("session-b.jsonl");
        std::fs::write(&main_in_b, "{}\n").expect("writes");
        let slug = project.file_name().expect("a slug").to_owned();
        let tasks_of = tasks
            .path()
            .join(format!("claude-{}", nix::unistd::getuid()))
            .join(slug);
        Layout {
            _home: home,
            tasks,
            scratch,
            work,
            claude,
            main_in_b: TranscriptRef::new(main_in_b.to_string_lossy()),
            tasks_of,
        }
    }

    impl Layout {
        fn output_in(&self, session: &str) -> PathBuf {
            let dir = self.tasks_of.join(session).join("tasks");
            std::fs::create_dir_all(&dir).expect("creates");
            dir.join("ba8zzg27b.output")
        }

        /// Where `session` writes the task's output when Claude Code's
        /// temporary root is `root`, as it is in a scratch directory.
        fn output_under(&self, root: &Path, session: &str) -> PathBuf {
            let dir = root
                .join(format!("claude-{}", nix::unistd::getuid()))
                .join(self.tasks_of.file_name().expect("a slug"))
                .join(session)
                .join("tasks");
            std::fs::create_dir_all(&dir).expect("creates");
            dir.join("ba8zzg27b.output")
        }

        /// The subagent transcript of session A that says the task writes
        /// to `output`, after the output the command printed first.
        fn announce(&self, session: &str, output: &Path) {
            let text = format!(
                "warning: build failed\nCommand did not complete within its 120s timeout and was moved to the background (ID: ba8zzg27b). Output is being written to: {}. You will be notified",
                output.display()
            );
            let line = format!(
                r#"{{"type":"user","toolUseResult":{{"backgroundTaskId":"ba8zzg27b"}},"message":{{"content":[{{"type":"tool_result","content":{}}}]}}}}"#,
                serde_json::to_string(&text).expect("json")
            );
            let project = self
                .claude
                .project_dir(&self.work.path().canonicalize().expect("exists"));
            std::fs::create_dir_all(project.join(session).join("subagents")).expect("creates");
            std::fs::write(
                project.join(session).join("subagents/agent-1.jsonl"),
                line + "\n",
            )
            .expect("writes");
        }

        fn read(&self) -> CommandOutput {
            self.try_read().expect("reads")
        }

        fn try_read(&self) -> Result<CommandOutput, HarnessError> {
            self.claude.command_output(
                self.work.path(),
                Some(self.scratch.path()),
                &last(&self.main_in_b, []),
                &task(),
            )
        }
    }

    fn text_of(found: &CommandOutput) -> &str {
        match found {
            CommandOutput::Tail(tail) => tail.text(),
            other => panic!("not text: {other:?}"),
        }
    }

    #[test]
    fn a_task_a_subagent_of_an_earlier_session_announced_is_found_whichever_session_holds_its_file()
    {
        for holder in [
            "session-a",
            "session-b",
            "session-0-the-process-started-under",
        ] {
            let l = layout();
            let output = l.output_in(holder);
            std::fs::write(&output, "building\n").expect("writes");
            l.announce("session-a", &output);
            assert_eq!(text_of(&l.read()), "building\n", "{holder}");
        }
    }

    #[test]
    fn a_file_that_can_only_be_reached_through_the_announcement_is_found_through_it() {
        let l = layout();
        let elsewhere = l
            .tasks_of
            .parent()
            .expect("parent")
            .join("-another-slug/s/tasks");
        std::fs::create_dir_all(&elsewhere).expect("creates");
        let output = elsewhere.join("ba8zzg27b.output");
        std::fs::write(&output, "by the record\n").expect("writes");
        assert_eq!(l.read(), CommandOutput::Unlocated, "not in this project");
        l.announce("session-b", &output);
        assert_eq!(text_of(&l.read()), "by the record\n");
    }

    #[test]
    fn a_task_in_the_scratch_directory_is_found_by_its_file_and_by_its_announcement() {
        let l = layout();
        let output = l.output_under(l.scratch.path(), "session-0");
        std::fs::write(&output, "in scratch\n").expect("writes");
        assert_eq!(text_of(&l.read()), "in scratch\n", "by its file");

        let l = layout();
        let elsewhere = l.scratch.path().join(format!(
            "claude-{}/-another-slug/s/tasks",
            nix::unistd::getuid()
        ));
        std::fs::create_dir_all(&elsewhere).expect("creates");
        let output = elsewhere.join("ba8zzg27b.output");
        std::fs::write(&output, "announced\n").expect("writes");
        l.announce("session-b", &output);
        assert_eq!(text_of(&l.read()), "announced\n", "by its announcement");
    }

    #[test]
    fn a_task_of_an_agent_launched_before_its_scratch_directory_is_still_found() {
        let l = layout();
        std::fs::write(l.output_in("session-0"), "old root\n").expect("writes");
        assert_eq!(text_of(&l.read()), "old root\n");
    }

    #[test]
    fn a_task_in_another_agents_scratch_directory_is_never_read() {
        let l = layout();
        let other = tempfile::tempdir().expect("a temp dir");
        let output = l.output_under(other.path(), "session-0");
        std::fs::write(&output, "not this agent's\n").expect("writes");
        assert_eq!(l.read(), CommandOutput::Unlocated, "not looked for");
        l.announce("session-b", &output);
        let said = l.try_read().expect_err("refused").to_string();
        assert!(
            said.contains("not under the task output directory"),
            "{said}"
        );
    }

    #[test]
    fn the_announced_file_being_gone_is_gone_and_not_unlocated() {
        let l = layout();
        let output = l.output_in("session-a");
        l.announce("session-b", &output);
        assert_eq!(l.read(), CommandOutput::Gone);
    }

    #[test]
    fn a_task_no_transcript_names_is_found_by_its_file_in_the_project() {
        let l = layout();
        std::fs::write(l.output_in("session-0"), "alone\n").expect("writes");
        assert_eq!(text_of(&l.read()), "alone\n");
    }

    #[test]
    fn a_task_with_no_file_and_no_record_is_unlocated() {
        assert_eq!(layout().read(), CommandOutput::Unlocated);
    }

    #[test]
    fn a_task_file_of_another_project_is_not_looked_for() {
        let l = layout();
        let dir = l
            .tasks_of
            .parent()
            .expect("parent")
            .join("-another-project/s/tasks");
        std::fs::create_dir_all(&dir).expect("creates");
        std::fs::write(dir.join("ba8zzg27b.output"), "x").expect("writes");
        assert_eq!(l.read(), CommandOutput::Unlocated);
    }

    #[test]
    fn a_link_in_a_newer_session_does_not_hide_the_real_file_of_an_older_one() {
        let l = layout();
        std::fs::write(l.output_in("session-old"), "real\n").expect("writes");
        let secret = l.work.path().join("secret");
        std::fs::write(&secret, "key").expect("writes");
        symlink(&secret, l.output_in("session-new")).expect("symlink");
        assert_eq!(text_of(&l.read()), "real\n");
    }

    #[test]
    fn a_link_where_the_task_would_be_is_never_read_and_leaves_it_unlocated() {
        let l = layout();
        let secret = l.work.path().join("secret");
        std::fs::write(&secret, "key").expect("writes");
        symlink(&secret, l.output_in("session-0")).expect("symlink");
        assert_eq!(l.read(), CommandOutput::Unlocated);
    }

    #[test]
    fn a_task_directory_of_another_user_is_not_served() {
        let l = layout();
        let slug = l.tasks_of.file_name().expect("a slug");
        let dir = l
            .tasks
            .path()
            .join("claude-4294967295")
            .join(slug)
            .join("s/tasks");
        std::fs::create_dir_all(&dir).expect("creates");
        std::fs::write(dir.join("ba8zzg27b.output"), "not yours\n").expect("writes");
        assert_eq!(l.read(), CommandOutput::Unlocated);
    }

    #[test]
    fn a_project_task_directory_that_cannot_be_listed_falls_back_to_the_transcripts() {
        let l = layout();
        std::fs::create_dir_all(l.tasks_of.parent().expect("parent")).expect("creates");
        std::fs::write(&l.tasks_of, "not a directory").expect("writes");
        let output = l.tasks.path().join(format!(
            "claude-{}/-elsewhere/s/tasks",
            nix::unistd::getuid()
        ));
        std::fs::create_dir_all(&output).expect("creates");
        let output = output.join("ba8zzg27b.output");
        std::fs::write(&output, "via the record\n").expect("writes");
        l.announce("session-b", &output);
        assert_eq!(text_of(&l.read()), "via the record\n");
    }

    #[test]
    fn what_was_found_by_name_is_read_again_and_a_file_that_went_is_found_gone() {
        let l = layout();
        let output = l.output_in("session-0");
        std::fs::write(&output, "first\n").expect("writes");
        assert_eq!(text_of(&l.read()), "first\n");
        std::fs::write(&output, "second\n").expect("writes");
        assert_eq!(
            text_of(&l.read()),
            "second\n",
            "the remembered path is read afresh"
        );
        std::fs::remove_file(&output).expect("removes");
        assert_eq!(
            l.read(),
            CommandOutput::Unlocated,
            "nothing left to find or to be named"
        );
    }

    #[test]
    fn a_file_among_hundreds_of_sessions_is_found() {
        let l = layout();
        for n in 0..600 {
            std::fs::create_dir_all(l.tasks_of.join(format!("s{n:04}/tasks"))).expect("creates");
        }
        std::fs::write(l.output_in("s0123"), "among many\n").expect("writes");
        assert_eq!(text_of(&l.read()), "among many\n");
    }

    #[test]
    fn a_remembered_file_swapped_for_a_link_is_refused_once_and_then_forgotten() {
        let l = layout();
        let output = l.output_in("session-0");
        std::fs::write(&output, "real\n").expect("writes");
        assert_eq!(text_of(&l.read()), "real\n");
        let secret = l.work.path().join("secret");
        std::fs::write(&secret, "key").expect("writes");
        std::fs::remove_file(&output).expect("removes");
        symlink(&secret, &output).expect("symlink");
        assert!(
            l.try_read().is_err(),
            "refused once, with nothing else to go by"
        );
        assert_eq!(
            l.read(),
            CommandOutput::Unlocated,
            "then forgotten, and the link skipped"
        );
    }

    #[test]
    fn a_remembered_file_that_is_refused_falls_back_to_the_record_and_only_fails_without_one() {
        let l = layout();
        let output = l.output_in("session-0");
        std::fs::write(&output, "real\n").expect("writes");
        assert_eq!(text_of(&l.read()), "real\n");
        let good = l.tasks.path().join(format!(
            "claude-{}/-elsewhere/s/tasks",
            nix::unistd::getuid()
        ));
        std::fs::create_dir_all(&good).expect("creates");
        let good = good.join("ba8zzg27b.output");
        std::fs::write(&good, "from the record\n").expect("writes");
        l.announce("session-b", &good);
        let secret = l.work.path().join("secret");
        std::fs::write(&secret, "key").expect("writes");
        std::fs::remove_file(&output).expect("removes");
        symlink(&secret, &output).expect("symlink");
        assert_eq!(text_of(&l.read()), "from the record\n");
    }

    #[test]
    fn a_remembered_file_that_becomes_unreadable_is_an_error_when_nothing_else_names_one() {
        use std::os::unix::fs::PermissionsExt;
        let l = layout();
        let output = l.output_in("session-0");
        std::fs::write(&output, "real\n").expect("writes");
        assert_eq!(text_of(&l.read()), "real\n");
        std::fs::set_permissions(&output, std::fs::Permissions::from_mode(0o000)).expect("chmod");
        let failed = l.try_read();
        std::fs::set_permissions(&output, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        assert!(failed.is_err(), "{failed:?}");
        assert_eq!(
            text_of(&l.read()),
            "real\n",
            "and it is found again once readable"
        );
    }

    #[test]
    fn a_newer_file_of_the_same_name_replaces_a_remembered_one_within_a_few_reads() {
        let l = layout();
        std::fs::write(l.output_in("session-old"), "old\n").expect("writes");
        assert_eq!(text_of(&l.read()), "old\n");
        let new = l.output_in("session-new");
        std::fs::write(&new, "new\n").expect("writes");
        std::fs::File::open(&new)
            .expect("opens")
            .set_modified(SystemTime::now() + std::time::Duration::from_secs(60))
            .expect("sets mtime");
        let seen: Vec<String> = (0..12).map(|_| text_of(&l.read()).to_string()).collect();
        assert_eq!(
            seen.first().map(String::as_str),
            Some("old\n"),
            "from memory at first"
        );
        assert_eq!(seen.last().map(String::as_str), Some("new\n"), "{seen:?}");
    }

    #[test]
    fn the_last_64_kb_of_a_big_file_is_read() {
        let l = layout();
        let lines: String = std::iter::repeat_n("0123456789abcdef\n", 20_000).collect();
        std::fs::write(l.output_in("session-0"), &lines).expect("writes");
        let CommandOutput::Tail(tail) = l.read() else {
            panic!("has text")
        };
        assert!(matches!(tail.cut(), Cut::Last { bytes: 65536, .. }));
    }

    #[test]
    fn the_output_says_when_the_file_last_changed() {
        let l = layout();
        let output = l.output_in("session-0");
        std::fs::write(&output, "x\n").expect("writes");
        let long_ago = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        std::fs::File::options()
            .write(true)
            .open(&output)
            .expect("opens")
            .set_modified(long_ago)
            .expect("sets");
        let CommandOutput::Tail(tail) = l.read() else {
            panic!("has text")
        };
        assert_eq!(tail.changed(), Some(long_ago));
    }
}

mod titles {
    use super::*;

    const SESSION: &str = "3f0c5a52-0000-4000-8000-000000000001";
    const OTHER: &str = "3f0c5a52-0000-4000-8000-000000000002";

    fn title(text: &str, session: &str) -> String {
        format!(r#"{{"type":"ai-title","aiTitle":"{text}","sessionId":"{session}"}}"#) + "\n"
    }

    struct Written {
        _home: tempfile::TempDir,
        claude: Claude,
        file: PathBuf,
    }

    impl Written {
        fn new(text: &str) -> Self {
            let home = tempfile::tempdir().expect("a temp dir");
            let claude = Claude::with_program(home.path(), "/usr/bin/true".into());
            let dir = claude.projects.join("proj");
            std::fs::create_dir_all(&dir).expect("creates");
            let file = dir.join(format!("{SESSION}.jsonl"));
            std::fs::write(&file, text).expect("writes");
            Self {
                _home: home,
                claude,
                file,
            }
        }

        fn append(&self, text: &str) {
            let now = std::fs::read_to_string(&self.file).expect("reads");
            std::fs::write(&self.file, now + text).expect("writes");
        }

        fn read(&self, from: Option<&ReadTo>) -> (Option<String>, ReadTo) {
            let at = TranscriptRef::new(self.file.to_string_lossy());
            let read = self.claude.title(&at, from).expect("reads").expect("there");
            (read.newest.map(String::from), read.to)
        }
    }

    #[test]
    fn the_newest_title_of_the_conversation_itself_is_read() {
        let long = format!(r#"{{"type":"user","pad":"{}"}}"#, "x".repeat(200_000)) + "\n";
        let quoted = r#"{"type":"user","text":"{\"type\":\"ai-title\"}","is":"ai-title"}"#;
        let written = Written::new(
            &[
                &title("First", SESSION),
                &long,
                &title("Newest", SESSION),
                quoted,
                "\n",
                &title("Copied", OTHER),
                &title("", SESSION),
            ]
            .map(str::to_string)
            .concat(),
        );
        let (newest, to) = written.read(None);
        assert_eq!(newest.as_deref(), Some("Newest"));
        let ReadTo::Offset { bytes, .. } = &to else {
            panic!("expected Offset");
        };
        assert_eq!(*bytes, written.file.metadata().expect("there").len());
    }

    #[test]
    fn only_what_was_written_since_is_read_and_an_unfinished_line_is_left() {
        let written = Written::new(&title("First", SESSION));
        let (_, to) = written.read(None);
        assert_eq!(written.read(Some(&to)), (None, to.clone()));
        let second = title("Second", SESSION);
        let (start, rest) = second.split_at(30);
        written.append(start);
        assert_eq!(written.read(Some(&to)), (None, to.clone()));
        written.append(rest);
        assert_eq!(written.read(Some(&to)).0.as_deref(), Some("Second"));
    }

    #[test]
    fn a_long_unfinished_line_is_read_from_its_start_next_time() {
        let written = Written::new(&title("First", SESSION));
        let (_, whole) = written.read(None);
        written.append(&"x".repeat(200_000));
        let (_, to) = written.read(None);
        assert_eq!(to, whole);
        written.append(&title("Quoted", SESSION));
        assert_eq!(written.read(Some(&to)).0, None);
    }

    #[test]
    fn a_shorter_or_another_file_is_read_whole() {
        let written = Written::new(&title("First", SESSION));
        let (_, whole) = written.read(None);
        let ReadTo::Offset { file, bytes } = whole else {
            panic!("expected Offset");
        };
        let past = ReadTo::Offset {
            file,
            bytes: bytes + 1,
        };
        let other = ReadTo::Offset {
            file: "/t/other.jsonl".into(),
            bytes: 5,
        };
        for from in [past, other] {
            assert_eq!(written.read(Some(&from)).0.as_deref(), Some("First"));
        }
    }

    #[test]
    fn a_conversation_with_no_transcript_has_no_title() {
        let written = Written::new("");
        std::fs::remove_file(&written.file).expect("removes");
        let at = TranscriptRef::new(written.file.to_string_lossy());
        assert_eq!(written.claude.title(&at, None).expect("looks"), None);
    }
}

mod probing {
    use super::*;
    use crate::claude::fixtures::{call_started, result_of, said, stopped, typed, user, write};
    use agent_core::transcript::CallSeen;

    const BEFORE: &str = "2026-11-08T10:00:00.000Z";
    const MARKER: &str = "2026-11-08T10:00:05.000Z";
    const AFTER: &str = "2026-11-08T10:00:09.000Z";

    struct Setup {
        _home: tempfile::TempDir,
        claude: Claude,
        file: PathBuf,
    }

    fn setup(lines: &[String]) -> Setup {
        let home = tempfile::tempdir().expect("a temp dir");
        let claude = Claude::with_program(home.path(), "/usr/bin/true".into());
        let dir = claude.projects.join("proj");
        std::fs::create_dir_all(&dir).expect("creates");
        let file = write(&dir, lines);
        Setup {
            _home: home,
            claude,
            file,
        }
    }

    fn since(stamp: &str) -> SystemTime {
        crate::kit::time::parse_time(stamp).expect("a time")
    }

    fn probe(s: &Setup, standing: &Standing, seen: Option<&TranscriptStamp>) -> Probe {
        let at = TranscriptRef::new(s.file.to_string_lossy());
        s.claude.probe(&at, standing, seen).expect("reads")
    }

    fn asked(s: &Setup, after: &str, seen: Option<&TranscriptStamp>) -> Probe {
        probe(s, &going_since(after), seen)
    }

    fn filler(bytes: u64) -> Vec<String> {
        let line = format!(r#"{{"type":"attachment","pad":"{}"}}"#, "x".repeat(4096));
        std::iter::repeat_n(line, usize::try_from(bytes / 4096).expect("fits")).collect()
    }

    fn marker() -> Vec<String> {
        vec![
            typed("p", BEFORE, "go"),
            said("2026-11-08T10:00:01.000Z", "On it."),
            stopped("p", MARKER, "[Request interrupted by user]"),
        ]
    }

    #[test]
    fn a_marker_later_than_the_activity_began_is_an_interrupt_whatever_bookkeeping_follows() {
        let mut lines = marker();
        lines.extend(["last-prompt", "cost-state"].map(crate::claude::fixtures::bookkeeping));
        let s = setup(&lines);
        assert!(matches!(asked(&s, BEFORE, None), Probe::Interrupted(..)));
    }

    #[test]
    fn a_marker_from_before_the_activity_began_is_not() {
        let s = setup(&marker());
        assert!(matches!(asked(&s, AFTER, None), Probe::Older(_)));
    }

    #[test]
    fn work_after_the_marker_means_it_carried_on() {
        let mut lines = marker();
        lines.push(typed("q", AFTER, "try again"));
        let s = setup(&lines);
        assert!(matches!(asked(&s, MARKER, None), Probe::Going(_)));
    }

    #[test]
    fn the_marker_only_counts_by_its_message_id_or_as_a_lone_text_block() {
        let plain = user("p", MARKER, r#""[Request interrupted by user]""#, "");
        let with_more = user(
            "p",
            MARKER,
            r#"[{"type":"text","text":"[Request interrupted by user]"},{"type":"text","text":"and then"}]"#,
            "",
        );
        let named = user(
            "p",
            MARKER,
            r#"[{"type":"text","text":"stopped"}]"#,
            r#","interruptedMessageId":"msg_1""#,
        );
        for (record, interrupted) in [(plain, false), (with_more, false), (named, true)] {
            let s = setup(&[record]);
            assert_eq!(
                matches!(asked(&s, BEFORE, None), Probe::Interrupted(..)),
                interrupted
            );
        }
    }

    #[test]
    fn a_half_written_last_line_leaves_the_file_inconclusive() {
        let s = setup(&marker());
        let mut text = std::fs::read_to_string(&s.file).expect("reads");
        text.push_str(r#"{"type":"assistant","timest"#);
        std::fs::write(&s.file, &text).expect("writes");
        assert_eq!(asked(&s, BEFORE, None), Probe::Unchanged);
        std::fs::write(&s.file, text.trim_end_matches(|c| c != '\n')).expect("writes");
        assert!(matches!(asked(&s, BEFORE, None), Probe::Interrupted(..)));
    }

    #[test]
    fn more_bookkeeping_than_the_window_still_finds_the_marker_and_saves_no_stamp_without_one() {
        let mut lines = marker();
        lines.extend(filler(PROBE_BYTES * 2));
        let s = setup(&lines);
        assert!(matches!(asked(&s, BEFORE, None), Probe::Interrupted(..)));

        let none = setup(&[
            format!(
                r#"{{"type":"attachment","pad":"{}"}}"#,
                "x".repeat(usize::try_from(TAIL_BYTES).expect("fits") * 2)
            ),
            crate::claude::fixtures::bookkeeping("last-prompt"),
        ]);
        assert_eq!(asked(&none, BEFORE, None), Probe::Unchanged);
    }

    #[test]
    fn a_file_unchanged_since_its_stamp_is_not_read_again() {
        let s = setup(&[typed("p", BEFORE, "go")]);
        let Probe::Going(stamp) = asked(&s, "2026-11-08T09:00:00.000Z", None) else {
            panic!("it went on");
        };
        assert_eq!(asked(&s, BEFORE, Some(&stamp)), Probe::Unchanged);
        let mut lines = marker();
        lines.insert(0, typed("o", "2026-11-08T09:59:00.000Z", "earlier"));
        std::fs::write(&s.file, lines.join("\n") + "\n").expect("writes");
        assert!(matches!(
            asked(&s, BEFORE, Some(&stamp)),
            Probe::Interrupted(..)
        ));
    }

    const RAN: &str = "2026-11-08T10:00:07.000Z";

    fn started(s: &Setup, seen: Option<&TranscriptStamp>) -> Probe {
        let asking = [
            Common::ToolStarted {
                id: ToolId::new("toolu_1"),
                tool: "Bash".into(),
                target: None,
            },
            Common::Asked {
                question: "Bash: make".into(),
                about: About::Tool(ToolId::new("toolu_1")),
            },
        ]
        .into_iter()
        .fold(prompted_at(BEFORE), |activity, event| {
            hooked(Some(activity), event, BEFORE)
        });
        probe(s, &standing_of(&asking), seen)
    }

    fn asking_about(calls: &[&str]) -> Standing {
        let events = calls.iter().flat_map(|id| {
            [
                Common::ToolStarted {
                    id: ToolId::new(*id),
                    tool: format!("mcp__{id}"),
                    target: None,
                },
                Common::Asked {
                    question: "Bash: make".into(),
                    about: About::Tool(ToolId::new(*id)),
                },
            ]
        });
        standing_of(&events.fold(prompted_at(BEFORE), |activity, event| {
            hooked(Some(activity), event, BEFORE)
        }))
    }

    #[test]
    fn one_read_answers_for_every_call_asked_about() {
        let standing = asking_about(&["x", "y"]);
        let later = "2026-11-08T10:00:08.000Z";
        for (records, expected) in [
            (vec![("x", RAN), ("y", later)], [Some(RAN), Some(later)]),
            (vec![("x", RAN), ("z", later)], [Some(RAN), None]),
            (vec![("y", later)], [None, Some(later)]),
        ] {
            let started: Vec<String> = records
                .iter()
                .map(|(id, at)| call_started(id, at))
                .collect();
            let probe = probe(&setup(&started), &standing, None);
            let Probe::Calls(_, seen) = &probe else {
                panic!("{records:?}: {probe:?}");
            };
            assert_eq!(
                ["x", "y"].map(|id| seen.of_call(&ToolId::new(id))),
                expected.map(|at| at.map(|at| CallSeen::Started(since(at)))),
                "{records:?}"
            );
        }
        let neither = setup(&[typed("p", MARKER, "go"), call_started("z", RAN)]);
        assert!(matches!(probe(&neither, &standing, None), Probe::Going(_)));
    }

    #[test]
    fn a_start_near_the_end_does_not_stop_the_search_for_an_earlier_one() {
        let mut lines = vec![call_started("x", RAN)];
        lines.extend(filler(PROBE_BYTES * 2));
        lines.push(call_started("y", AFTER));
        let probe = probe(&setup(&lines), &asking_about(&["x", "y"]), None);
        let Probe::Calls(_, seen) = &probe else {
            panic!("{probe:?}");
        };
        for (id, at) in [("x", RAN), ("y", AFTER)] {
            let started = Some(CallSeen::Started(since(at)));
            assert_eq!(seen.of_call(&ToolId::new(id)), started);
        }
    }

    fn seen_of(probe: &Probe) -> Option<CallSeen> {
        match probe {
            Probe::Calls(_, seen) => seen.of_call(&ToolId::new("toolu_1")),
            _ => None,
        }
    }

    fn start_of(probe: &Probe) -> Option<SystemTime> {
        match seen_of(probe)? {
            CallSeen::Started(at) => Some(at),
            CallSeen::Over(_) => None,
        }
    }

    fn call(id: &str) -> String {
        crate::claude::fixtures::use_of(id, "Bash", r#"{"command":"make"}"#, MARKER)
    }

    #[test]
    fn a_started_call_is_found_wherever_its_record_lies_among_the_others() {
        let prompt = typed("p", BEFORE, "go");
        let ran = call_started("toolu_1", RAN);
        let other = call_started("toolu_2", AFTER);
        for lines in [
            vec![prompt.clone(), call("toolu_1"), ran.clone()],
            vec![prompt.clone(), ran.clone(), call("toolu_1")],
            vec![
                prompt,
                call("toolu_1"),
                ran.clone(),
                other,
                said(AFTER, "Also this."),
                crate::claude::fixtures::bookkeeping("last-prompt"),
            ],
            vec![ran],
        ] {
            let s = setup(&lines);
            assert_eq!(start_of(&started(&s, None)), Some(since(RAN)), "{lines:?}");
        }
    }

    /// What Claude Code writes when the user turns `id` down.
    fn refused(id: &str, at: &str) -> String {
        let text = "The user doesn't want to proceed with this tool use.";
        result_of(id, text, true, at, "")
    }

    #[test]
    fn a_call_with_a_result_is_over_whatever_the_result_says_and_whatever_follows() {
        for result in [
            refused("toolu_1", RAN),
            result_of("toolu_1", "ok", false, RAN, ""),
        ] {
            let s = setup(&[
                call("toolu_1"),
                call_started("toolu_1", RAN),
                result,
                said(AFTER, "Another way, then."),
            ]);
            let over = Some(CallSeen::Over(since(RAN)));
            assert_eq!(seen_of(&started(&s, None)), over);
        }
    }

    #[test]
    fn a_refusal_that_stopped_the_turn_is_an_interrupt() {
        let s = setup(&[
            call("toolu_1"),
            refused("toolu_1", RAN),
            stopped("p", AFTER, "[Request interrupted by user for tool use]"),
        ]);
        assert!(matches!(started(&s, None), Probe::Interrupted(..)));
    }

    #[test]
    fn every_result_in_a_record_is_read() {
        let part = |id| format!(r#"{{"type":"tool_result","tool_use_id":"{id}"}}"#);
        let both = user("p", RAN, &format!("[{},{}]", part("x"), part("y")), "");
        let probe = probe(&setup(&[both]), &asking_about(&["x", "y"]), None);
        let Probe::Calls(_, seen) = &probe else {
            panic!("{probe:?}");
        };
        for id in ["x", "y"] {
            let over = Some(CallSeen::Over(since(RAN)));
            assert_eq!(seen.of_call(&ToolId::new(id)), over);
        }
    }

    #[test]
    fn only_a_whole_record_naming_the_call_and_a_time_says_it_started_or_is_over() {
        let ran = call_started("toolu_1", RAN);
        let over = refused("toolu_1", RAN);
        let aside = |record: &str| record.replacen('{', r#"{"isSidechain":true,"#, 1);
        for record in [
            call("toolu_1"),
            call_started("toolu_2", RAN),
            call_started("toolu_1", "yesterday"),
            ran.replace(r#""timestamp""#, r#""when""#),
            ran.replace("call-started", "call-queued"),
            ran[..ran.len() - 1].to_string(),
            aside(&ran),
            refused("toolu_2", RAN),
            refused("toolu_1", "yesterday"),
            over.replace("tool_result", "tool_reference"),
            over[..over.len() - 1].to_string(),
            aside(&over),
        ] {
            let s = setup(&[typed("p", MARKER, "go"), record, said(AFTER, "Hm.")]);
            let probe = started(&s, None);
            assert!(matches!(probe, Probe::Going(_)), "{probe:?}");
        }
    }

    #[test]
    fn the_latest_start_of_a_call_that_started_twice_is_the_one_given() {
        let s = setup(&[
            call_started("toolu_1", MARKER),
            call_started("toolu_1", RAN),
            call("toolu_1"),
        ]);
        assert_eq!(start_of(&started(&s, None)), Some(since(RAN)));
    }

    #[test]
    fn a_half_written_start_is_found_once_it_is_whole() {
        let s = setup(&[typed("p", MARKER, "go"), call_started("toolu_1", RAN)]);
        let whole = std::fs::read_to_string(&s.file).expect("reads");
        std::fs::write(&s.file, &whole[..whole.len() - 20]).expect("writes");
        assert_eq!(started(&s, None), Probe::Unchanged);
        std::fs::write(&s.file, whole).expect("writes");
        assert_eq!(start_of(&started(&s, None)), Some(since(RAN)));
    }

    #[test]
    fn an_activity_stopped_after_its_call_started_is_interrupted() {
        let s = setup(&[
            call("toolu_1"),
            call_started("toolu_1", RAN),
            stopped("p", AFTER, "[Request interrupted by user]"),
        ]);
        assert!(matches!(started(&s, None), Probe::Interrupted(..)));
    }

    #[test]
    fn a_start_is_looked_for_further_back_than_the_last_record_but_not_past_the_bound() {
        let transcript = |bytes| {
            let mut lines = vec![call_started("toolu_1", RAN)];
            lines.extend(filler(bytes));
            lines.push(said(AFTER, "Also this."));
            setup(&lines)
        };
        let within = transcript(PROBE_BYTES * 2);
        assert_eq!(start_of(&started(&within, None)), Some(since(RAN)));

        let beyond = transcript(TAIL_BYTES + PROBE_BYTES);
        let Probe::Going(stamp) = started(&beyond, None) else {
            panic!("it is out of reach");
        };
        assert_eq!(
            started(&beyond, Some(&stamp)),
            Probe::Unchanged,
            "reading the same end again would find no more"
        );
    }

    #[test]
    fn a_file_unchanged_since_its_stamp_is_not_read_again_for_a_start() {
        let s = setup(&[typed("p", MARKER, "go")]);
        let Probe::Going(stamp) = started(&s, None) else {
            panic!("nothing started");
        };
        assert_eq!(started(&s, Some(&stamp)), Probe::Unchanged);

        let mut lines = vec![typed("p", MARKER, "go")];
        lines.push(call_started("toolu_1", RAN));
        std::fs::write(&s.file, lines.join("\n") + "\n").expect("writes");
        assert_eq!(start_of(&started(&s, Some(&stamp))), Some(since(RAN)));
    }

    #[test]
    fn a_path_outside_the_projects_directory_is_no_transcript() {
        let s = setup(&marker());
        let outside = s
            .file
            .parent()
            .expect("a dir")
            .join("../../elsewhere.jsonl");
        std::fs::write(&outside, "").expect("writes");
        let at = TranscriptRef::new(outside.to_string_lossy());
        assert_eq!(
            s.claude
                .probe(&at, &going_since(BEFORE), None)
                .expect("refused quietly"),
            Probe::NoTranscript
        );
    }
}
