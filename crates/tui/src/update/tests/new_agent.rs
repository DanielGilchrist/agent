use super::*;

#[test]
fn a_pause_in_typing_is_measured_on_the_clock_the_tick_is_given() {
    let mut m = model(&[]);
    open_form(&mut m);
    type_text(&mut m, "why is the export slow");
    let asks = |effects: Vec<Effect>| {
        effects
            .iter()
            .filter(|e| matches!(e, Effect::SuggestName { .. }))
            .count()
    };
    let almost = m
        .clock
        .after(crate::model::NAMING_DEBOUNCE.saturating_sub(Duration::from_millis(1)));
    assert_eq!(asks(tick_at(&mut m, almost)), 0, "typing hasn't paused");
    let paused = m.clock.after(Duration::from_millis(1));
    assert_eq!(asks(tick_at(&mut m, paused)), 1);
    let after = m.clock.after(crate::model::NAMING_DEBOUNCE);
    assert_eq!(asks(tick_at(&mut m, after)), 0, "asked once");
}

#[test]
fn typing_again_before_the_pause_ends_asks_for_the_newer_prompt_only() {
    let mut m = model(&[]);
    open_form(&mut m);
    type_text(&mut m, "why is the export slow");
    let half = m.clock.after(crate::model::NAMING_DEBOUNCE / 2);
    m.clock = half;
    type_text(&mut m, "?");
    let first_due = m.clock.after(crate::model::NAMING_DEBOUNCE / 2);
    let effects = tick_at(&mut m, first_due);
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::SuggestName { .. })),
        "the earlier pause was pushed back"
    );
    let due = m.clock.after(crate::model::NAMING_DEBOUNCE);
    let asked: Vec<_> = tick_at(&mut m, due)
        .into_iter()
        .filter_map(|e| match e {
            Effect::SuggestName { edit, .. } => Some(edit),
            _ => None,
        })
        .collect();
    assert_eq!(asked, [form(&m).naming.edit]);
}

#[test]
fn an_info_message_expires_on_the_clock_the_tick_is_given() {
    let mut m = model(&[]);
    m.info("took a moment");
    let almost = m.clock.after(INFO_TTL);
    tick_at(&mut m, almost);
    assert!(m.status.is_some(), "kept for exactly its time to live");
    let over = m.clock.after(Duration::from_millis(1));
    tick_at(&mut m, over);
    assert!(m.status.is_none());
    m.error("kept");
    let long = m.clock.after(INFO_TTL * 10);
    tick_at(&mut m, long);
    assert!(m.status.is_some(), "errors stay until a key");
}

#[test]
fn the_preview_waits_out_its_debounce_on_the_models_clock() {
    let mut m = model(&[]);
    m.schedule_preview();
    let almost = m
        .clock
        .after(crate::model::PREVIEW_DEBOUNCE.saturating_sub(Duration::from_millis(1)));
    tick_at(&mut m, almost);
    assert!(m.preview_at.is_some(), "still waiting");
    let due = m.clock.after(Duration::from_millis(1));
    tick_at(&mut m, due);
    assert!(m.preview_at.is_none(), "taken once it is due");
}

fn type_repo(m: &mut Model, text: &str) {
    update(m, key(KeyCode::BackTab));
    type_text(m, text);
}

#[test]
fn a_typed_repo_path_is_looked_at_by_the_worker_once_and_never_by_the_form() {
    let mut m = model(&[]);
    open_form(&mut m);
    type_text(&mut m, "add dark mode");
    type_repo(&mut m, "/no/such/place");
    let dir = std::path::PathBuf::from("/no/such/place");
    assert_eq!(derived(&m).repo_input, RepoInput::Checking(dir.clone()));
    assert!(
        matches!(
            derived(&m).submission,
            Submission::Blocked(Blocked::Checking)
        ),
        "nothing is submitted on a guess"
    );
    let checks = |effects: &[Effect]| {
        effects
            .iter()
            .filter(|e| matches!(e, Effect::Job(Job::CheckDir(_))))
            .count()
    };
    assert_eq!(checks(&tick(&mut m)), 1);
    assert_eq!(checks(&tick(&mut m)), 0, "asked once per path");

    update(
        &mut m,
        Msg::DirChecked {
            path: "/another".into(),
            found: Found::Dir,
        },
    );
    assert_eq!(
        derived(&m).repo_input,
        RepoInput::Checking(dir.clone()),
        "an answer about another path counts for nothing"
    );
    update(
        &mut m,
        Msg::DirChecked {
            path: dir.clone(),
            found: Found::Nothing,
        },
    );
    assert_eq!(derived(&m).repo_input, RepoInput::Missing(dir.clone()));
    assert_eq!(checks(&tick(&mut m)), 0, "answered");

    type_text(&mut m, "x");
    assert!(matches!(derived(&m).repo_input, RepoInput::Checking(_)));
    assert_eq!(checks(&tick(&mut m)), 1, "a new path is asked about");
}

#[test]
fn a_directory_the_worker_found_is_a_path_to_launch_in() {
    let mut m = model(&[]);
    open_form(&mut m);
    type_text(&mut m, "add dark mode");
    type_repo(&mut m, "/src/new");
    tick(&mut m);
    update(
        &mut m,
        Msg::DirChecked {
            path: "/src/new".into(),
            found: Found::Dir,
        },
    );
    assert!(matches!(
        derived(&m).submission,
        Submission::Ready(Launchable::Create {
            repo: crate::model::RepoChoice::Path(_),
            ..
        })
    ));
}

#[test]
fn the_model_is_asked_once_typing_pauses_and_only_its_latest_answer_counts() {
    let mut m = model(&[]);
    open_form(&mut m);
    type_text(&mut m, "why is the export slow");
    let Overlay::New(f) = &mut m.overlay else {
        panic!()
    };
    f.naming.state = NamingState::Due(m.clock.mono());
    let effects = tick(&mut m);
    let Some(edit) = effects.iter().find_map(|e| match e {
        Effect::SuggestName { edit, .. } => Some(*edit),
        _ => None,
    }) else {
        panic!("no ask")
    };
    update(
        &mut m,
        Msg::NameSuggested {
            edit: PromptEdit::default(),
            name: "stale".parse().ok(),
        },
    );
    assert_eq!(
        derived(&m).suggestion.map(|s| s.source),
        Some(crate::model::NameSource::Words)
    );
    update(
        &mut m,
        Msg::NameSuggested {
            edit,
            name: "slow-export".parse().ok(),
        },
    );
    assert_eq!(derived(&m).name, "slow-export");
    type_text(&mut m, "!");
    assert_ne!(
        derived(&m).name,
        "slow-export",
        "a new prompt drops the old answer"
    );
}

#[test]
fn linked_prompts_are_named_from_the_link_without_asking() {
    let mut m = model(&[]);
    open_form(&mut m);
    type_text(
        &mut m,
        "look at https://linear.app/t/issue/ENG-7/broken-export please",
    );
    assert_eq!(derived(&m).name, "eng-7-broken-export");
    assert!(matches!(form(&m).naming.state, NamingState::Idle));
}

#[test]
fn submitting_creates_in_the_chosen_repo_and_connects() {
    let mut m = model(&[]);
    open_form(&mut m);
    type_text(&mut m, "add dark mode");
    let effects = update(&mut m, key(KeyCode::Enter));
    let [
        Effect::Job(Job::Launch {
            launch:
                Launchable::Create {
                    name,
                    repo: crate::model::RepoChoice::Known(root),
                    task: Some(task),
                },
            ticket,
            ..
        }),
    ] = effects.as_slice()
    else {
        panic!("expected a create job");
    };
    assert_eq!(name.as_str(), "add-dark-mode");
    assert_eq!(root.name(), "api");
    assert_eq!(task.as_str(), "add dark mode");
    assert!(matches!(&m.pane, Pane::Connecting { name, .. } if name.as_str() == "add-dark-mode"));
    let ticket = *ticket;
    update(
        &mut m,
        Msg::Launched {
            ticket,
            result: Err(Cause::message("boom".into())),
        },
    );
    assert_eq!(
        form(&m).error.as_ref().map(|e| e.says(&m)).as_deref(),
        Some("boom")
    );
    assert_eq!(
        form(&m).task,
        "add dark mode",
        "the text survives a failure"
    );
    assert!(matches!(form(&m).phase, Phase::Editing) && m.follow.is_none());
}

#[test]
fn typed_names_attach_to_live_agents_with_the_task() {
    let mut m = model(&[]);
    open_form(&mut m);
    type_text(&mut m, "rerun ci");
    update(&mut m, key(KeyCode::Tab));
    type_text(&mut m, "fix");
    assert!(matches!(&derived(&m).check, NameCheck::Live { .. }));
    let effects = update(&mut m, key(KeyCode::Enter));
    assert!(matches!(
        effects.as_slice(),
        [Effect::Job(Job::Launch {
            launch: Launchable::Attach { task: Some(_), .. },
            ..
        })]
    ));
}

#[test]
fn idle_worktrees_start_with_the_task_and_main_checkouts_are_refused() {
    let mut m = model(&[]);
    open_form(&mut m);
    type_text(&mut m, "go");
    update(&mut m, key(KeyCode::Tab));
    type_text(&mut m, "idle");
    assert!(matches!(&derived(&m).check, NameCheck::Idle { .. }));
    update(&mut m, key_with(KeyCode::Char('u'), KeyModifiers::CONTROL));
    type_text(&mut m, "web");
    assert!(matches!(&derived(&m).check, NameCheck::MainCheckout(_)));
    assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
}

#[test]
fn a_main_checkout_is_started_from_the_list_not_the_form() {
    let mut m = model(&[]);
    open_form(&mut m);
    type_text(&mut m, "go");
    update(&mut m, key(KeyCode::Tab));
    type_text(&mut m, "api");
    assert!(matches!(derived(&m).check, NameCheck::MainCheckout(_)));
    assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
}

#[test]
fn a_prompt_that_gives_no_name_sends_enter_to_the_name_and_says_one_is_needed() {
    let mut m = model(&[]);
    open_form(&mut m);
    let nothing = Submission::Blocked(Blocked::Empty(FirstField::Prompt));
    let on_repo = |m: &mut Model| {
        edit_form(m, |form| {
            form.repo.choose(root("/src/api"));
            form.focus = Field::Repo;
        });
    };
    on_repo(&mut m);
    assert_eq!(derived(&m).submission, nothing);
    assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
    assert_eq!((form(&m).focus, &form(&m).error), (Field::Task, &None));
    type_text(&mut m, "???");
    on_repo(&mut m);
    assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
    assert_eq!(form(&m).focus, Field::Name);
    let why = form(&m).error.as_ref().map(|why| why.says(&m));
    assert_eq!(why.as_deref(), Some("type a name"));
    type_text(&mut m, "x");
    assert_eq!(form(&m).error, None);
    assert_eq!(update(&mut m, key(KeyCode::Enter)).len(), 1);
}

/// The rows under the form's repo field, and the one highlighted.
fn repo_rows(m: &Model) -> (Vec<String>, Option<usize>) {
    let RepoRows { rows, at } = derived(m).repos;
    let path = |repo: &RepoRoot| repo.path().display().to_string();
    (rows.iter().map(path).collect(), at)
}

fn launched_in(effects: &[Effect]) -> RepoRoot {
    let [
        Effect::Job(Job::Launch {
            launch:
                Launchable::Create {
                    repo: crate::model::RepoChoice::Known(repo),
                    ..
                },
            ..
        }),
    ] = effects
    else {
        panic!("an agent is created");
    };
    repo.clone()
}

#[test]
fn the_repo_field_lists_every_repo_with_the_default_chosen_and_enter_takes_the_one_moved_to() {
    let mut m = model(&[]);
    crate::fixtures::catalogued(&mut m, vec![root("/srv/tools")]);
    open_form(&mut m);
    type_text(&mut m, "add dark mode");
    update(&mut m, key(KeyCode::BackTab));
    let every = ["/src/api", "/src/web", "/srv/tools"].map(String::from);
    assert_eq!(repo_rows(&m), (every.to_vec(), Some(0)));
    update(&mut m, key(KeyCode::Down));
    update(&mut m, key(KeyCode::Down));
    assert_eq!(repo_rows(&m), (every.to_vec(), Some(2)));
    let effects = update(&mut m, key(KeyCode::Enter));
    assert_eq!(launched_in(&effects), root("/srv/tools"));
}

#[test]
fn with_no_default_no_repo_is_chosen_until_one_is_moved_to_and_enter_shows_them() {
    let mut m = crate::fixtures::fleet(0);
    crate::fixtures::catalogued(&mut m, vec![root("/srv/api"), root("/srv/web")]);
    open_form(&mut m);
    type_text(&mut m, "add dark mode");
    assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
    assert_eq!(form(&m).focus, Field::Repo);
    assert_eq!(repo_rows(&m).1, None);
    assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
    update(&mut m, key(KeyCode::Down));
    let effects = update(&mut m, key(KeyCode::Enter));
    assert_eq!(launched_in(&effects), root("/srv/api"));
}

#[test]
fn enter_on_a_repo_goes_to_the_prompt_while_there_is_nothing_to_name_the_agent_after() {
    let mut m = model(&[]);
    open_form(&mut m);
    update(&mut m, key(KeyCode::BackTab));
    update(&mut m, key(KeyCode::Down));
    assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
    assert_eq!(form(&m).focus, Field::Task);
    type_text(&mut m, "add dark mode");
    let effects = update(&mut m, key(KeyCode::Enter));
    assert_eq!(launched_in(&effects), root("/src/web"));
}

#[test]
fn a_better_match_found_after_leaving_the_repo_field_does_not_take_its_place() {
    let mut m = model(&[]);
    crate::fixtures::catalogued(&mut m, vec![root("/srv/tools")]);
    open_form(&mut m);
    type_text(&mut m, "add dark mode");
    update(&mut m, key(KeyCode::BackTab));
    type_text(&mut m, "to");
    update(&mut m, key(KeyCode::Tab));
    assert_eq!(form(&m).focus, Field::Task);
    crate::fixtures::catalogued(&mut m, vec![root("/srv/to"), root("/srv/tools")]);
    let effects = update(&mut m, key(KeyCode::Enter));
    assert_eq!(launched_in(&effects), root("/srv/tools"));
}

#[test]
fn a_repo_found_later_is_chosen_only_while_none_is() {
    let mut m = crate::fixtures::fleet(0);
    open_form(&mut m);
    type_text(&mut m, "add dark mode");
    update(&mut m, key(KeyCode::BackTab));
    type_text(&mut m, "to");
    assert_eq!(repo_rows(&m).1, None);
    for found in [&["/srv/tools"][..], &["/srv/to", "/srv/tools"]] {
        let found = found.iter().map(|path| root(path));
        let searched = vec![crate::fixtures::searched("/srv", found)];
        let warnings = Vec::new();
        update(&mut m, Msg::Catalogue { searched, warnings });
    }
    let effects = update(&mut m, key(KeyCode::Enter));
    assert_eq!(launched_in(&effects), root("/srv/tools"));
}

#[test]
fn moving_among_repos_does_nothing_while_the_name_is_an_agents() {
    let mut m = model(&["fix"]);
    open_form(&mut m);
    update(&mut m, key(KeyCode::BackTab));
    let before = derived(&m).repo_input;
    update(&mut m, key(KeyCode::BackTab));
    type_text(&mut m, "fix");
    update(&mut m, key(KeyCode::Tab));
    assert!(derived(&m).submission.goes_to_existing());
    update(&mut m, key(KeyCode::Down));
    assert_eq!(derived(&m).repo_input, before);
    assert_eq!(derived(&m).repos, RepoRows::default());
}

#[test]
fn enter_on_a_repo_goes_to_the_branch_while_that_is_empty() {
    for name in ["", "mine"] {
        let mut m = model(&[]);
        super::super::open_form(&mut m, FormKind::Checkout);
        update(&mut m, key(KeyCode::Tab));
        type_text(&mut m, name);
        update(&mut m, key(KeyCode::Tab));
        update(&mut m, key(KeyCode::Down));
        assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
        assert_eq!(form(&m).focus, Field::Task);
        assert!(form(&m).error.is_none());
        assert_eq!(
            derived(&m).repo_input,
            RepoInput::Search(Some(root("/src/web")))
        );
    }
}

#[test]
fn typing_or_clearing_the_repo_field_drops_the_repo_that_was_chosen() {
    let mut m = model(&[]);
    open_form(&mut m);
    update(&mut m, key(KeyCode::BackTab));
    update(&mut m, key(KeyCode::Down));
    assert_eq!(repo_rows(&m).1, Some(1));
    type_text(&mut m, "a");
    assert_eq!(repo_rows(&m), (vec!["/src/api".into()], Some(0)));
    update(&mut m, key(KeyCode::Backspace));
    assert_eq!(repo_rows(&m).1, Some(0), "not the one from before");
    update(&mut m, key(KeyCode::Down));
    update(&mut m, key_with(KeyCode::Char('u'), KeyModifiers::CONTROL));
    assert_eq!(repo_rows(&m).1, Some(0), "the default");
}

#[test]
fn backgrounding_a_create_lets_the_pane_go_and_previews_it_once_it_shows() {
    let mut m = model(&[]);
    open_form(&mut m);
    type_text(&mut m, "add dark mode");
    let effects = update(&mut m, key(KeyCode::Enter));
    let [Effect::Job(Job::Launch { ticket, .. })] = effects.as_slice() else {
        panic!()
    };
    let ticket = *ticket;
    update(&mut m, key(KeyCode::Esc));
    assert!(matches!(m.overlay, Overlay::None));
    assert_eq!(
        m.pane.awaiting(ticket),
        None,
        "navigating can't be undone by the late result"
    );
    assert!(
        matches!(&m.follow, Some(Follow::Started { name: Some(name), .. }) if name.as_str() == "add-dark-mode")
    );
}

#[test]
fn a_failed_create_keeps_other_follows() {
    let mut m = model(&[]);
    m.follow = Some(Follow::Restored(name("web")));
    let ticket = m.ticket();
    update(
        &mut m,
        Msg::Launched {
            ticket,
            result: Err(Cause::message("boom".into())),
        },
    );
    assert_eq!(m.follow, Some(Follow::Restored(name("web"))));
}

#[test]
fn a_start_is_found_when_case_folding_changes_byte_lengths() {
    use crate::model::starting;
    assert_eq!(starting("kelvin", "\u{212A}E"), Some("lvin"));
    assert_eq!(starting("api", "AP"), Some("i"));
    assert_eq!(starting("api", "x"), None);
}
