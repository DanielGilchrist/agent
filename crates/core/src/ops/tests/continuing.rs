//! Continuing an agent with no repo in a repo the user has.

use super::*;
use crate::names::Title;
use crate::predecessor::Predecessor;
use crate::record::UsersWords;

const OLD: &str = "stats";
const TASK: &str = "pull stats\n\nThe agent it continues from:\nand rank them";

/// `OLD`, which has its folder, scratch directory and conversation.
fn world() -> World {
    let w = World::new();
    w.own_folder(OLD);
    let talked = w.layout.root().with_file_name("it's \"mine\".jsonl");
    std::fs::write(&talked, "").expect("writes");
    let at = TranscriptRef::new(talked.to_string_lossy());
    let record = AgentRecord::with_no_repo(w.harness().id().clone(), prompt(TASK));
    w.store
        .records
        .lock()
        .expect("lock")
        .insert(session(OLD), record.launched_into(at));
    w.store.scratches.lock().expect("lock").push(session(OLD));
    w
}

fn old(w: &World) -> Predecessor {
    Predecessor {
        folder: w.layout.own_folder(agent(OLD)),
        title: Title::of(&prompt(TASK)),
    }
}

fn go_on(w: &World, typed: Option<&str>) -> Result<Launch, Unfinished> {
    continue_from(w, typed, &old(w))
}

fn continue_from(w: &World, typed: Option<&str>, from: &Predecessor) -> Result<Launch, Unfinished> {
    continue_in(
        w.svc(),
        &agent("fix"),
        &w.vcs.root,
        typed.map(prompt).as_ref(),
        from,
        w.harness(),
    )
}

fn sent(w: &World) -> String {
    let record = w.store.record(&session("fix")).expect("reads");
    let record = record.expect("is stored");
    record.pending().expect("waits").prompt().to_string()
}

fn words(sent: &str) -> String {
    UsersWords::from(sent).into()
}

#[test]
fn its_first_prompt_has_the_intro_then_what_was_typed_then_what_the_old_agent_left() {
    let w = world();
    let before = w.store.record(&session(OLD)).expect("reads");
    let launch = go_on(&w, Some("make it a rake task")).expect("starts");
    assert_eq!(launch.delivery, Delivery::AtLaunch);
    let sent = sent(&w);
    let folder = w.layout.own_folder(agent(OLD));
    let beside = w.layout.root().parent().expect("a parent");
    let left = format!(
        "\n\nTask, continuing from another agent:\n\nmake it a rake task\n\n\
         The agent it continues from:\nIt had no repo, and may still be running. Read what it left \
         and copy what you need, but don't change any of it.\n\n\
         It was asked:\n> pull stats\n> \n> The agent it continues from:\n> and rank them\n\n\
         It left:\n- its folder: \"{}\"\n- its scratch directory: \"/state/scratch/stats\"\n\
         - its conversation: \"{}/it's \\\"mine\\\".jsonl\"",
        folder.path().display(),
        beside.display(),
    );
    assert!(sent.starts_with("This worktree is detached"), "{sent}");
    assert!(sent.ends_with(&left), "{sent}");
    assert_eq!(words(&sent), "make it a rake task");
    assert_eq!(w.store.record(&session(OLD)).expect("reads"), before);
    assert!(w.host.killed().is_empty() && folder.path().is_dir());
}

#[test]
fn what_was_typed_is_told_from_the_rest_whatever_it_says_and_however_the_rest_is_worded() {
    let w = world();
    let typed = "Task: a\n\nTask:\n\nb\n\nThe agent it continues from:\nc";
    go_on(&w, Some(typed)).expect("starts");
    let sent = sent(&w);
    assert_eq!(words(&sent), typed);
    let reworded = sent
        .replace(
            "before making any changes.",
            "before you change it. Read on.",
        )
        .replace("It had no repo, and may", "It may")
        .replace("It left:", "Look in:");
    assert_ne!(reworded, sent);
    assert_eq!(words(&reworded), typed);
}

#[test]
fn with_nothing_typed_it_is_asked_to_read_and_wait() {
    let w = world();
    let launch = go_on(&w, None).expect("starts");
    assert_eq!(launch.delivery, Delivery::AtLaunch);
    let sent = sent(&w);
    assert!(sent.contains("> pull stats"), "{sent}");
    let asked = "Read what the agent before you was asked and what it left, then wait to be told what to do.";
    assert_eq!(words(&sent), asked);
}

#[test]
fn what_is_gone_is_left_out() {
    let w = world();
    let folder = w.layout.own_folder(agent(OLD));
    std::fs::remove_dir(folder.path()).expect("removes");
    std::fs::remove_file(w.layout.root().with_file_name("it's \"mine\".jsonl")).expect("removes");
    go_on(&w, None).expect("starts");
    let sent = sent(&w);
    assert!(!sent.contains("its folder") && !sent.contains("its conversation"));
    assert!(sent.contains("its scratch directory"), "{sent}");
    assert!(sent.contains("> pull stats"), "{sent}");
}

#[test]
fn nothing_is_made_when_the_record_shown_was_replaced_or_went() {
    let w = world();
    let record = AgentRecord::with_no_repo(w.harness().id().clone(), prompt("parse ical"));
    let records = || w.store.records.lock().expect("lock");
    records().insert(session(OLD), record);
    let refused = |of: Result<Launch, Unfinished>| matches!(of, Err(Unfinished::Failed(Error::Changed(of))) if of == session(OLD));
    assert!(refused(go_on(&w, Some("x"))), "replaced");
    records().clear();
    assert!(refused(go_on(&w, Some("x"))), "gone");
    assert_eq!(w.layout.named(&agent("fix")).expect("scans"), []);
    assert_eq!(records().get(&session("fix")), None);
}

#[test]
fn nothing_is_made_when_nothing_is_left() {
    let w = world();
    let folder = w.layout.own_folder(agent(OLD));
    std::fs::remove_dir(folder.path()).expect("removes");
    w.store.records.lock().expect("lock").clear();
    w.store.scratches.lock().expect("lock").clear();
    let from = Predecessor {
        title: None,
        ..old(&w)
    };
    assert!(matches!(
        continue_from(&w, Some("x"), &from),
        Err(Unfinished::Failed(Error::NotFound(of))) if of == session(OLD)
    ));
    assert_eq!(w.layout.named(&agent("fix")).expect("scans"), []);
}

#[test]
fn a_start_that_fails_keeps_what_was_left_for_the_next_prompt() {
    let w = world();
    create_fails(&w, true);
    assert!(matches!(
        go_on(&w, Some("first")),
        Err(Unfinished::AgentMade { worktree, .. }) if worktree.name() == &agent("fix")
    ));
    assert!(!sent(&w).contains("first"));
    create_fails(&w, false);
    let next = prompt("second");
    attach(w.svc(), &agent("fix"), Some(&next), None, w.harness()).expect("starts");
    let sent = sent(&w);
    assert_eq!(words(&sent), "second");
    assert!(sent.contains("> pull stats") && sent.contains("its folder"));
}
