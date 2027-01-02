//! What an agent with no repo is called, and reading its harness's title.

use super::*;
use crate::fixtures::{exited_one_off, fleet_doing, fleet_with};
use crate::track::PROBE_EVERY;
use agent_core::activity::State;
use agent_core::model::OneOff;
use agent_core::transcript::{ReadTo, TitleRead};

const STATS: &str = "stats";

fn conversation(file: &str) -> TranscriptRef {
    TranscriptRef::new(file)
}

fn is_in(m: &mut Model, agent: &str, file: &str) {
    let mut activity = reported(State::Idle, 5);
    let known = activity.current.as_mut().expect("in one");
    known.current.at = conversation(file);
    let activities = m.activities.get_or_insert_default();
    activities.insert(name(agent), activity);
}

fn read(bytes: u64) -> TitleRead {
    TitleRead {
        newest: None,
        to: ReadTo::Offset {
            file: "/t/a.jsonl".into(),
            bytes,
        },
    }
}

fn asked(effects: &[Effect]) -> Vec<(String, TranscriptRef, Option<u64>)> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::ReadTitle { name, at, from } => Some((
                name.to_string(),
                at.clone(),
                from.as_ref().and_then(|from| match from {
                    ReadTo::Offset { bytes, .. } => Some(*bytes),
                    ReadTo::Database { .. } => None,
                }),
            )),
            _ => None,
        })
        .collect()
}

fn answer(m: &mut Model, file: &str, result: Result<Option<TitleRead>, Cause>) {
    let (name, at) = (name(STATS), conversation(file));
    update(m, Msg::TitleRead { name, at, result });
}

fn later(m: &mut Model) -> Vec<Effect> {
    let due = m.clock.after(PROBE_EVERY);
    tick_at(m, due)
}

fn live() -> Model {
    let mut m = fleet_doing(5, &[(STATS, None)]);
    m.activities = None;
    is_in(&mut m, STATS, "/t/a.jsonl");
    m
}

#[test]
fn a_main_checkouts_conversation_is_read_and_a_worktrees_is_not() {
    let mut m = fleet_doing(5, &[]);
    is_in(&mut m, "helpcentre0", "/t/main.jsonl");
    is_in(&mut m, "payroll-fix-3", "/t/worktree.jsonl");
    let main = conversation("/t/main.jsonl");
    assert_eq!(asked(&tick(&mut m)), [("helpcentre0".into(), main, None)]);
}

#[test]
fn an_agent_with_no_repo_is_read_and_goes_on_from_where_the_last_read_ended() {
    let mut m = live();
    let a = || conversation("/t/a.jsonl");
    assert_eq!(asked(&tick(&mut m)), [(STATS.into(), a(), None)]);
    assert_eq!(asked(&later(&mut m)), [], "not answered yet");
    answer(&mut m, "/t/a.jsonl", Ok(Some(read(40))));
    assert_eq!(asked(&tick(&mut m)), [], "too soon");
    assert_eq!(asked(&later(&mut m)), [(STATS.into(), a(), Some(40))]);
}

#[test]
fn a_conversation_is_read_from_the_start_once_its_activity_lost_the_title_that_was_found() {
    let mut m = live();
    let title: agent_core::names::GivenTitle = "Graph".parse().expect("a title");
    let entitle = |m: &mut Model, title| {
        let activity = m.activities.as_mut().and_then(|a| a.get_mut(&name(STATS)));
        let known = activity.and_then(|a| a.current.as_mut()).expect("in one");
        known.title = title;
    };
    tick(&mut m);
    let found = TitleRead {
        newest: Some(title.clone()),
        ..read(40)
    };
    answer(&mut m, "/t/a.jsonl", Ok(Some(found)));
    entitle(&mut m, Some(title.clone()));
    let from = |effects: Vec<Effect>| asked(&effects).into_iter().map(|(_, _, from)| from);
    assert!(from(later(&mut m)).eq([Some(40)]));
    answer(&mut m, "/t/a.jsonl", Ok(Some(read(60))));
    assert!(from(later(&mut m)).eq([Some(60)]), "none newer");
    answer(&mut m, "/t/a.jsonl", Ok(Some(read(60))));
    entitle(&mut m, None);
    assert!(from(later(&mut m)).eq([None]));
    answer(&mut m, "/t/a.jsonl", Ok(Some(read(80))));
    entitle(&mut m, None);
    assert!(from(later(&mut m)).eq([Some(80)]), "there is none to find");
}

#[test]
fn another_conversation_is_read_whole_and_an_answer_about_the_last_is_dropped() {
    let mut m = live();
    tick(&mut m);
    is_in(&mut m, STATS, "/t/b.jsonl");
    let b = || conversation("/t/b.jsonl");
    assert_eq!(asked(&tick(&mut m)), [(STATS.into(), b(), None)]);
    answer(&mut m, "/t/a.jsonl", Ok(Some(read(40))));
    assert_eq!(asked(&later(&mut m)), [], "b isn't answered yet");
    answer(&mut m, "/t/b.jsonl", Ok(None));
    assert_eq!(asked(&later(&mut m)), [(STATS.into(), b(), None)]);
}

#[test]
fn an_agent_that_exited_is_read_once_more_and_then_left() {
    let mut m = live();
    tick(&mut m);
    answer(&mut m, "/t/a.jsonl", Ok(Some(read(40))));
    let exited = fleet_with(5, &[], &[(STATS, None)]);
    let snapshot = exited.snapshot().expect("loaded").clone();
    update(&mut m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
    assert_eq!(asked(&later(&mut m)).len(), 1);
    answer(&mut m, "/t/a.jsonl", Ok(Some(read(60))));
    assert_eq!(asked(&later(&mut m)), []);
}

#[test]
fn a_title_that_cant_be_read_is_said_once() {
    let mut m = live();
    tick(&mut m);
    let denied = std::io::Error::other("denied");
    answer(&mut m, "/t/a.jsonl", Err(Cause::of(&denied)));
    let said = m.status.as_ref().expect("said").text.clone();
    assert_eq!(said, "couldn't read stats's title: denied");
    assert_eq!(asked(&later(&mut m)), []);
}

#[test]
fn moving_a_titled_agent_still_names_it_by_what_was_typed() {
    let typed = "pull the weekly stats".parse().expect("parses");
    let mut m = exited_one_off(
        STATS,
        OneOff {
            typed: agent_core::names::Title::of(&typed),
            given: "Merged PRs graph".parse().ok(),
            made: None,
        },
    );
    assert_eq!(m.called(&name(STATS)).to_string(), "Merged PRs graph");
    update(&mut m, key(KeyCode::Char('M')));
    let Overlay::Move(open) = &m.overlay else {
        panic!("the box is open");
    };
    let kept = open.from.title.as_ref().expect("kept");
    assert_eq!(kept.as_str(), typed.as_str());
}

#[test]
fn dot_never_leaves_out_or_counts_an_agent_with_no_repo() {
    let mut m = fleet_with(1, &[], &[("a", None), ("b", None)]);
    m.show_view(crate::model::Tab::Overview);
    m.set_cursor(Cursor::Entry(name("helpcentre0")));
    m.visibility = Visibility::Active;
    m.areas.sidebar = ratatui::layout::Rect::new(0, 0, 40, 30);
    m.revalidate();
    let listed = |m: &Model| {
        let rows = m.rows();
        rows.iter()
            .filter(
                |row| matches!(row, Row::Entry { name, .. } if ["a", "b"].contains(&name.as_str())),
            )
            .count()
    };
    assert_eq!((listed(&m), m.hidden()), (2, 0));
    m.set_cursor(Cursor::Repo(RepoKey::NoRepo));
    m.show_view(crate::model::Tab::Focus);
    assert_eq!((listed(&m), m.hidden()), (2, 0));
}
