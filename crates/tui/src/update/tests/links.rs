use super::*;
use crate::branches::BranchSpot;
use crate::document::Hover;
use crate::fixtures::{facts, modified};
use crate::log::fixtures::{activity_of, bash, delegate, done, edit, said};
use crate::model::{ActivitySpot, Opened};
use crate::touched::Baseline;
use agent_core::transcript::{CallState, LogEntry, Progress};

const WHO: &str = "obs-layout-4";
const ROOT: &str = "/w/helpcentre0/obs-layout-4";

fn ok() -> CallState {
    done(agent_core::transcript::Summary::NoOutput)
}

fn who() -> SessionName {
    name(WHO)
}

/// [0] focused on the activity of the delegating agent, whose log is `log`.
fn reading(log: Vec<LogEntry>) -> Model {
    let mut m = crate::fixtures::fleet(10);
    m.set_cursor(Cursor::Entry(who()));
    m.set_activity(&who(), Ok(Some(activity_of(log))));
    update(&mut m, key(KeyCode::Char('2')));
    update(&mut m, key(KeyCode::Char('0')));
    m
}

fn on_entry(m: &mut Model, at: EntryKey) {
    m.track(&who()).activity_view.watch.nav.cursor = Some(at);
    m.settle();
}

fn cursor(m: &Model) -> Option<EntryKey> {
    m.tracked(&who())
        .and_then(|t| t.activity_view.watch.nav.cursor.clone())
}

fn said_by_the_status_bar(m: &Model) -> String {
    m.status
        .as_ref()
        .map(|s| s.text.clone())
        .unwrap_or_default()
}

/// Entries: the prompt, then said, the Agent call, the edit and a
/// command, at log indexes 0 to 3.
fn delegating_log(agent: Option<&str>) -> Vec<LogEntry> {
    vec![
        said("go"),
        delegate("QA pass", agent),
        edit(&format!("{ROOT}/src/a.rs")),
        bash("ls", ok()),
    ]
}

const AGENT_CALL: EntryKey = EntryKey::Log(1);
const EDIT_CALL: EntryKey = EntryKey::Log(2);

fn spot_of(m: &Model) -> Option<ActivitySpot> {
    m.activity_spot()
}

#[test]
fn enter_on_an_agent_call_opens_its_subagents_log_and_escape_returns_to_the_activity_spot() {
    let mut m = reading(delegating_log(Some("s1")));
    let spot = spot_of(&m).expect("on the activity");
    on_entry(&mut m, AGENT_CALL);
    update(&mut m, key(KeyCode::Enter));
    assert_eq!(
        m.subagent_selected(),
        Some((who(), AgentId::new("s1"))),
        "[2]'s cursor is on the subagent the call started"
    );
    assert!(matches!(m.hover(), Some(Hover::Subagent(..))));
    assert_eq!(m.panel.back(), Some(&spot));

    update(&mut m, key(KeyCode::Esc));
    assert!(matches!(m.hover(), Some(Hover::Activity(_))));
    assert_eq!(spot_of(&m), Some(spot), "the same panel, offset and row");
    assert_eq!(m.panel.back(), None);
    assert_eq!(cursor(&m), Some(AGENT_CALL), "the cursor is where it was");
    update(&mut m, key(KeyCode::Esc));
    assert!(matches!(m.panel, Panel::Agent { .. }), "then to [2]");
}

#[test]
fn enter_on_an_agent_call_with_no_known_subagent_folds_it_like_any_entry() {
    let mut m = reading(delegating_log(None));
    on_entry(&mut m, AGENT_CALL);
    update(&mut m, key(KeyCode::Enter));
    assert!(
        m.tracked(&who())
            .is_some_and(|t| t.activity_view.watch.nav.is_open(&AGENT_CALL))
    );
    assert!(matches!(m.hover(), Some(Hover::Activity(_))));
}

#[test]
fn enter_on_a_call_whose_subagent_is_no_longer_listed_says_so_and_stays() {
    let mut m = reading(delegating_log(Some("gone")));
    on_entry(&mut m, AGENT_CALL);
    update(&mut m, key(KeyCode::Enter));
    assert!(said_by_the_status_bar(&m).contains("isn't listed any more"));
    assert!(matches!(m.hover(), Some(Hover::Activity(_))));
    assert_eq!(m.panel.back(), None);
}

#[test]
fn enter_on_an_edit_call_shows_the_file_in_the_tab_that_lists_it_and_escape_restores_the_tab() {
    let mut m = reading(delegating_log(None));
    m.set_test_facts(&who(), Ok(facts(Vec::new(), vec![modified("src/a.rs")])));
    let spot = spot_of(&m).expect("on the activity");
    assert!(spot.place.is(ChangesTab::Files));
    on_entry(&mut m, EDIT_CALL);
    update(&mut m, key(KeyCode::Enter));
    assert_eq!(m.place().tab(), ChangesTab::Branches);
    assert!(m.place().drill().is_some());
    assert_eq!(
        m.file_under_cursor().map(|(_, file)| file),
        Some(PathBuf::from("src/a.rs")),
        "the absolute path the call named is the file in the checkout"
    );
    assert!(matches!(m.hover(), Some(Hover::Diff(_))));

    update(&mut m, key(KeyCode::Esc));
    assert!(matches!(m.hover(), Some(Hover::Activity(_))));
    assert_eq!(spot_of(&m), Some(spot));
    assert_eq!(m.place().tab(), ChangesTab::Files, "the tab [3] had");
    assert!(m.place().drill().is_none());
    assert_eq!(cursor(&m), Some(EDIT_CALL));
}

#[test]
fn escape_from_a_committed_file_leaves_the_cursor_on_the_branch_it_was_on() {
    let mut m = reading(delegating_log(None));
    m.set_test_facts(&who(), Ok(facts(Vec::new(), vec![modified("src/a.rs")])));
    let child = BranchSpot::Branch("feature-child".parse().expect("valid"));
    m.track(&who()).branch_spot = Some(child.clone());
    on_entry(&mut m, EDIT_CALL);
    update(&mut m, key(KeyCode::Enter));
    assert_eq!(m.place().tab(), ChangesTab::Branches);
    assert_eq!(m.track(&who()).branch_spot, None);
    update(&mut m, key(KeyCode::Esc));
    assert_eq!(m.track(&who()).branch_spot, Some(child));
}

#[test]
fn escape_from_a_committed_file_goes_back_to_the_whole_stack_3_was_on() {
    let mut m = stacked_branch_fixture();
    let mut on_other = facts(Vec::new(), vec![modified("src/a.rs")]);
    on_other.compared = agent_core::changes::Compared::Branch {
        branch: "other".parse().expect("valid"),
        base: crate::fixtures::origin_main(),
    };
    m.set_test_facts(&who(), Ok(on_other));
    m.track(&who()).created_branches = ["feature", "feature-child"]
        .map(|b| b.parse().expect("valid"))
        .to_vec();
    m.set_activity(&who(), Ok(Some(activity_of(delegating_log(None)))));
    for pressed in ['3', ']'] {
        update(&mut m, key(KeyCode::Char(pressed)));
    }
    crate::fixtures::point_at_branch(&mut m, "feature-child");
    update(&mut m, key(KeyCode::Char('S')));
    assert!(matches!(m.hover(), Some(Hover::WholeStack(_))));
    for pressed in ['2', '0'] {
        update(&mut m, key(KeyCode::Char(pressed)));
    }
    on_entry(&mut m, EDIT_CALL);
    update(&mut m, key(KeyCode::Enter));
    assert!(m.place().drill().is_some());
    for pressed in [KeyCode::Esc, KeyCode::Char('3')] {
        update(&mut m, key(pressed));
    }
    assert!(matches!(m.hover(), Some(Hover::WholeStack(_))));
}

#[test]
fn a_file_in_a_closed_folder_is_shown_with_its_folders_opened() {
    let mut m = reading(delegating_log(None));
    m.changes_view = ChangesView::Tree;
    m.set_test_facts(&who(), Ok(facts(vec![modified("src/a.rs")], Vec::new())));
    let closed = HashSet::from([PathBuf::from("src")]);
    let tracked = m.track(&who());
    tracked.collapsed.insert(TreeSource::Uncommitted, closed);
    on_entry(&mut m, EDIT_CALL);
    update(&mut m, key(KeyCode::Enter));
    assert_eq!(
        m.file_under_cursor().map(|(_, file)| file),
        Some(PathBuf::from("src/a.rs"))
    );
    assert!(
        m.tracked(&who())
            .is_some_and(|t| t.collapsed(&TreeSource::Uncommitted).is_empty())
    );
}

#[test]
fn a_touched_file_git_does_not_list_says_so_and_leaves_the_activity_where_it_was() {
    let mut m = reading(delegating_log(None));
    m.set_test_facts(&who(), Ok(facts(Vec::new(), Vec::new())));
    on_entry(&mut m, EDIT_CALL);
    update(&mut m, key(KeyCode::Enter));
    assert!(said_by_the_status_bar(&m).contains("src/a.rs has no diff in [3]"));
    assert!(matches!(m.hover(), Some(Hover::Activity(_))));
    assert_eq!(m.panel.back(), None);
}

#[test]
fn a_file_when_there_is_no_room_for_changes_says_so() {
    let mut m = reading(delegating_log(None));
    m.set_test_facts(&who(), Ok(facts(vec![modified("src/a.rs")], Vec::new())));
    m.work_room = crate::model::WorkRoom::TooShort;
    on_entry(&mut m, EDIT_CALL);
    update(&mut m, key(KeyCode::Enter));
    assert_eq!(said_by_the_status_bar(&m), "no room for [3] at this height");
    assert!(matches!(m.hover(), Some(Hover::Activity(_))));
}

#[test]
fn an_activity_still_delegating_counts_its_touched_files_but_lists_none() {
    let m = reading(delegating_log(None));
    assert_eq!(m.touched(&who()).map(<[_]>::len), Some(1));
    assert_eq!(m.listed(&who()), Some(&[][..]));
}

fn settled() -> (Model, SessionName) {
    let mut m = crate::fixtures::fleet(10);
    let agent = name("auth-refresh-2");
    m.set_cursor(Cursor::Entry(agent.clone()));
    let mut detail = activity_of(vec![
        said("go"),
        edit("/w/helpcentre0/auth-refresh-2/src/b.rs"),
        bash("ls", ok()),
    ]);
    detail.progress = Progress::Finished { took: None };
    m.set_activity(&agent, Ok(Some(detail)));
    m.set_test_facts(&agent, Ok(facts(vec![modified("src/b.rs")], Vec::new())));
    update(&mut m, key(KeyCode::Char('2')));
    update(&mut m, key(KeyCode::Char('0')));
    (m, agent)
}

#[test]
fn a_settled_activity_lists_its_touched_files_and_enter_on_one_opens_its_diff() {
    let (mut m, agent) = settled();
    assert_eq!(m.listed(&agent).map(<[_]>::len), Some(1));
    m.track(&agent).activity_view.watch.nav.cursor = Some(EntryKey::Touched("src/b.rs".into()));
    m.settle();
    update(&mut m, key(KeyCode::Enter));
    assert!(
        matches!(m.hover(), Some(Hover::Diff(key)) if key.change.path == Path::new("src/b.rs"))
    );
}

#[test]
fn e_on_the_activity_writes_it_as_markdown_at_the_entry_under_the_cursor() {
    let mut m = reading(delegating_log(None));
    on_entry(&mut m, EDIT_CALL);
    let effects = update(&mut m, key(KeyCode::Char('e')));
    let [
        Effect::Edit(Open::Transcript {
            text, line, name, ..
        }),
    ] = effects.as_slice()
    else {
        panic!("one transcript to open")
    };
    assert_eq!(name, "obs-layout-4-activity");
    assert_eq!(
        text.lines().nth(line.get() - 1),
        Some(format!("### Edit {ROOT}/src/a.rs").as_str())
    );
    assert!(text.contains("### Prompt"), "{text}");
}

#[test]
fn the_markdown_of_an_activity_has_the_closing_message_and_touched_files_before_the_calls() {
    let (mut m, agent) = settled();
    m.track(&agent).activity_view.watch.nav.cursor = Some(EntryKey::Touched("src/b.rs".into()));
    let effects = update(&mut m, key(KeyCode::Char('e')));
    let [Effect::Edit(Open::Transcript { text, line, .. })] = effects.as_slice() else {
        panic!("one transcript to open")
    };
    assert_eq!(
        text.lines().nth(line.get() - 1),
        Some("- `src/b.rs` (+2 \u{2212}1)"),
        "{text}"
    );
    let at = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("{needle}\n{text}"))
    };
    assert!(at("### Prompt") < at("### Closing message"));
    assert!(at("### Closing message") < at("### Touched files"));
    assert!(at("### Touched files") < at("## Calls"));
}

/// The agent's next report, with `prompts` prompts taken in all.
fn prompted(m: &mut Model, agent: &SessionName, state: State, prompts: u64) {
    let mut next = m.activities.clone().expect("reports");
    let activity = next.get_mut(agent).expect("reports");
    activity.state = state;
    if prompts > activity.prompts {
        activity.prompt_event = activity.events + 1;
    }
    activity.prompts = prompts;
    activity.events += 1;
    update(m, Msg::Activities(next));
}

fn working() -> State {
    State::Working { tools: Vec::new() }
}

fn finished() -> State {
    State::Done { summary: None }
}

/// Facts as read when the agent had reported `events`.
fn asked_at(
    m: &mut Model,
    agent: &SessionName,
    events: u64,
    pending: Vec<agent_core::changes::Change>,
) {
    let read = Inspected {
        asked_events: Some(events),
        ..Inspected::of(facts(pending, Vec::new()))
    };
    m.set_facts(agent, Ok(read));
}

/// The agent reading its activity, which has begun with `old.rs` dirty.
fn begun() -> (Model, SessionName) {
    let mut m = crate::fixtures::fleet(10);
    let agent = name("auth-refresh-2");
    let events = m.activity(&agent).expect("reports").events;
    asked_at(&mut m, &agent, events, vec![modified("old.rs")]);
    prompted(&mut m, &agent, working(), 2);
    m.set_cursor(Cursor::Entry(agent.clone()));
    m.set_activity(&agent, Ok(Some(activity_of(Vec::new()))));
    update(&mut m, key(KeyCode::Char('2')));
    (m, agent)
}

fn paths(files: Option<&[crate::touched::TouchedFile]>) -> Vec<&str> {
    files
        .unwrap_or_default()
        .iter()
        .filter_map(|f| f.path.to_str())
        .collect()
}

#[test]
fn a_prompt_snapshots_the_changed_files_and_only_later_changes_count() {
    let (mut m, agent) = begun();
    let now = facts(vec![modified("old.rs"), modified("sed.rs")], Vec::new());
    m.set_test_facts(&agent, Ok(now));
    m.settle();
    assert_eq!(
        paths(m.touched(&agent)),
        ["sed.rs"],
        "old.rs was already dirty"
    );
    assert_eq!(
        m.listed(&agent),
        Some(&[][..]),
        "a working activity only counts"
    );
    prompted(&mut m, &agent, finished(), 2);
    m.settle();
    assert_eq!(paths(m.listed(&agent)), ["sed.rs"]);
}

#[test]
fn a_new_base_keeps_the_files_that_were_touched_and_adds_none_of_its_own() {
    let (mut m, agent) = begun();
    let mut read = |parent: &str, pending: &[&str], changed: &[&str]| {
        let listed = |paths: &[&str]| paths.iter().copied().map(modified).collect();
        let facts = agent_core::changes::WorktreeFacts {
            compared: agent_core::changes::Compared::Branch {
                branch: "top".parse().expect("parses"),
                base: (&local_branch(parent, "a1")).into(),
            },
            ..facts(listed(pending), listed(changed))
        };
        m.set_test_facts(&agent, Ok(facts));
        m.settle();
        let touched = paths(m.touched(&agent));
        touched.into_iter().map(String::from).collect::<Vec<_>>()
    };
    read("main", &["old.rs"], &["old.rs"]);
    read("main", &["old.rs", "new.rs"], &["old.rs", "new.rs"]);
    let committed = read("main", &["old.rs"], &["old.rs", "new.rs"]);
    assert_eq!(committed, ["new.rs"]);
    let on_mid = ["old.rs", "new.rs", "mid.rs"];
    assert_eq!(read("mid", &["old.rs"], &on_mid), ["new.rs"]);
    let more = ["old.rs", "new.rs", "mid.rs", "more.rs"];
    assert_eq!(read("mid", &["old.rs"], &more), ["more.rs", "new.rs"]);
}

fn on_top_of(
    compared: agent_core::changes::Compared,
    changed: &[&str],
) -> agent_core::changes::WorktreeFacts {
    agent_core::changes::WorktreeFacts {
        compared,
        ..facts(
            vec![modified("old.rs")],
            changed.iter().copied().map(modified).collect(),
        )
    }
}

fn stacked_on(parent: &str) -> agent_core::changes::Compared {
    agent_core::changes::Compared::Branch {
        branch: "top".parse().expect("parses"),
        base: (&local_branch(parent, "a1")).into(),
    }
}

#[test]
fn a_paused_rebase_touches_nothing_while_it_lasts_or_once_it_is_done() {
    let (mut m, agent) = begun();
    let detached = agent_core::changes::Compared::Detached {
        sha: "a1".into(),
        base: crate::fixtures::origin_main(),
    };
    let paused = on_top_of(detached, &["mid.rs", "top.rs"]);
    let on_trunk = agent_core::changes::Compared::Branch {
        branch: "top".parse().expect("parses"),
        base: crate::fixtures::origin_main(),
    };
    for compared in [on_trunk, stacked_on("mid")] {
        let done = on_top_of(compared, &["top.rs"]);
        for began in [&done, &paused] {
            m.track(&agent).baseline = Baseline::of(Some(began));
            for read in [&paused, &done] {
                m.set_test_facts(&agent, Ok(read.clone()));
                m.settle();
                assert_eq!(paths(m.touched(&agent)), [""; 0]);
            }
        }
    }
}

#[test]
fn a_new_base_after_a_failed_read_or_a_paused_rebase_keeps_what_was_touched() {
    let detached = agent_core::changes::Compared::Detached {
        sha: "a1".into(),
        base: crate::fixtures::origin_main(),
    };
    for between in [
        Err(Cause::message("git timed out".into())),
        Ok(on_top_of(detached, &["mid.rs", "new.rs"])),
    ] {
        let (mut m, agent) = begun();
        let began = on_top_of(stacked_on("main"), &[]);
        m.track(&agent).baseline = Baseline::of(Some(&began));
        for read in [
            Ok(on_top_of(stacked_on("main"), &["new.rs"])),
            between,
            Ok(on_top_of(stacked_on("mid"), &["mid.rs", "new.rs"])),
        ] {
            m.set_test_facts(&agent, read);
            m.settle();
        }
        assert_eq!(paths(m.touched(&agent)), ["new.rs"]);
    }
}

#[test]
fn what_is_committed_to_a_branch_made_since_a_detached_start_was_touched() {
    let (mut m, agent) = begun();
    let base = crate::fixtures::origin_main();
    let sha = "a1".into();
    let began = on_top_of(agent_core::changes::Compared::Detached { sha, base }, &[]);
    m.track(&agent).baseline = Baseline::of(Some(&began));
    let compared = agent_core::changes::Compared::Branch {
        branch: "top".parse().expect("parses"),
        base: crate::fixtures::origin_main(),
    };
    m.set_test_facts(&agent, Ok(on_top_of(compared, &["gen.rs"])));
    m.settle();
    assert_eq!(paths(m.touched(&agent)), ["gen.rs"]);
}

#[test]
fn the_same_words_typed_again_begin_a_new_activity_and_a_fresh_snapshot() {
    let (mut m, agent) = begun();
    prompted(&mut m, &agent, finished(), 2);
    let events = m.activity(&agent).expect("reports").events;
    let both = vec![modified("old.rs"), modified("sed.rs")];
    asked_at(&mut m, &agent, events, both.clone());
    prompted(&mut m, &agent, working(), 3);
    asked_at(&mut m, &agent, events + 1, both);
    m.settle();
    assert!(
        paths(m.touched(&agent)).is_empty(),
        "sed.rs belongs to the activity before"
    );
}

#[test]
fn waking_after_rest_or_a_handback_keeps_the_snapshot_of_the_activity() {
    let (mut m, agent) = begun();
    let snapshot = m.track(&agent).baseline.clone();
    m.set_test_facts(&agent, Ok(facts(Vec::new(), Vec::new())));
    prompted(&mut m, &agent, State::Delegating, 2);
    prompted(&mut m, &agent, working(), 2);
    prompted(&mut m, &agent, finished(), 2);
    prompted(&mut m, &agent, working(), 2);
    assert_eq!(m.track(&agent).baseline, snapshot);
    assert_ne!(snapshot, Baseline::Unknown);
}

#[test]
fn facts_asked_before_the_agents_last_report_or_after_the_prompt_are_not_a_snapshot() {
    let agent = name("auth-refresh-2");
    for (asked, why) in [(0, "before its last report"), (9, "after the prompt")] {
        let mut m = crate::fixtures::fleet(10);
        asked_at(&mut m, &agent, asked, vec![modified("old.rs")]);
        prompted(&mut m, &agent, working(), 2);
        assert_eq!(m.track(&agent).baseline, Baseline::Unknown, "{why}");
    }
    let mut m = crate::fixtures::fleet(10);
    m.set_test_facts(&agent, Ok(facts(vec![modified("old.rs")], Vec::new())));
    prompted(&mut m, &agent, working(), 2);
    assert_eq!(
        m.track(&agent).baseline,
        Baseline::Unknown,
        "facts that don't say when they were asked"
    );
}

#[test]
fn edits_reported_in_the_same_poll_as_the_prompt_are_not_in_the_snapshot() {
    let agent = name("auth-refresh-2");
    let reported = m_events();
    for (asked_at_event, taken) in [(reported + 3, false), (reported, true)] {
        let mut m = crate::fixtures::fleet(10);
        let mut next = m.activities.clone().expect("reports");
        let activity = next.get_mut(&agent).expect("reports");
        activity.state = working();
        activity.prompts += 1;
        activity.prompt_event = reported + 1;
        activity.events = reported + 4;
        asked_at(&mut m, &agent, asked_at_event, vec![modified("old.rs")]);
        update(&mut m, Msg::Activities(next));
        assert_eq!(
            m.track(&agent).baseline != Baseline::Unknown,
            taken,
            "a read asked at event {asked_at_event} of a prompt at {} and edits to {}",
            reported + 1,
            reported + 4
        );
    }
}

/// The events the fleet's agent had reported before the test's prompt.
fn m_events() -> u64 {
    let m = crate::fixtures::fleet(10);
    m.activity(&name("auth-refresh-2")).expect("reports").events
}

#[test]
fn an_agent_first_seen_mid_activity_has_no_snapshot_and_one_that_appears_later_does() {
    let mut m = crate::fixtures::fleet(10);
    let all = m.activities.take().expect("reports");
    update(&mut m, Msg::Activities(all.clone()));
    assert_eq!(m.track(&who()).baseline, Baseline::Unknown);

    let newcomer = name("auth-refresh-2");
    let mut without = all.clone();
    without.remove(&newcomer);
    update(&mut m, Msg::Activities(without));
    let events = all[&newcomer].events;
    asked_at(&mut m, &newcomer, events, vec![modified("old.rs")]);
    update(&mut m, Msg::Activities(all));
    assert_ne!(m.track(&newcomer).baseline, Baseline::Unknown);
}

#[test]
fn escape_after_moving_on_to_another_agents_document_does_not_jump_to_the_old_activity() {
    let mut m = reading(delegating_log(None));
    m.set_test_facts(&who(), Ok(facts(vec![modified("src/a.rs")], Vec::new())));
    on_entry(&mut m, EDIT_CALL);
    update(&mut m, key(KeyCode::Enter));
    assert!(m.panel.back().is_some());

    update(&mut m, key(KeyCode::Char('l')));
    let other = name("auth-refresh-2");
    m.set_cursor(Cursor::Entry(other.clone()));
    update(&mut m, key(KeyCode::Char('2')));
    update(&mut m, key(KeyCode::Char('0')));
    assert!(m.panel.in_main());
    update(&mut m, key(KeyCode::Esc));
    assert!(
        matches!(m.panel, Panel::Agent { .. }),
        "back to [2], not to the first agent's activity: {:?}",
        m.panel
    );
}

#[test]
fn selecting_another_agent_forgets_the_way_back_before_any_key() {
    let mut m = reading(delegating_log(None));
    m.set_test_facts(&who(), Ok(facts(vec![modified("src/a.rs")], Vec::new())));
    on_entry(&mut m, EDIT_CALL);
    update(&mut m, key(KeyCode::Enter));
    assert!(m.panel.back().is_some());
    m.set_cursor(Cursor::Entry(name("auth-refresh-2")));
    m.settle();
    assert_eq!(m.panel.back(), None);
}

#[test]
fn escape_closes_an_open_commit_before_it_returns_to_the_activity() {
    let mut m = reading(delegating_log(None));
    m.set_test_facts(&who(), Ok(facts(vec![modified("src/a.rs")], Vec::new())));
    on_entry(&mut m, EDIT_CALL);
    update(&mut m, key(KeyCode::Enter));
    m.opened = Some(Opened::Commit(agent_core::testing::commit("abc", "s")));
    update(&mut m, key(KeyCode::Esc));
    assert!(m.opened.is_none());
    assert!(m.panel.back().is_some(), "still where the jump put it");
    update(&mut m, key(KeyCode::Esc));
    assert!(matches!(m.hover(), Some(Hover::Activity(_))));
}

#[test]
fn a_checkout_reached_through_a_symlink_is_one_file_in_the_activity() {
    let mut m = reading(vec![
        said("go"),
        edit("/real/obs-layout-4/src/a.rs"),
        edit(&format!("{ROOT}/src/a.rs")),
    ]);
    let read = Inspected {
        real_root: Some("/real/obs-layout-4".into()),
        ..Inspected::of(facts(vec![modified("src/a.rs")], Vec::new()))
    };
    m.set_facts(&who(), Ok(read));
    m.settle();
    assert_eq!(paths(m.touched(&who())), ["src/a.rs"]);
}

#[test]
fn the_files_of_another_agents_activity_are_not_this_ones() {
    let m = reading(delegating_log(None));
    assert_eq!(m.touched(&name("auth-refresh-2")), None);
    assert_eq!(m.listed(&name("auth-refresh-2")), None);
}
