use super::*;

#[test]
fn c_opens_the_checkout_form_and_names_the_agent_from_the_branch_or_link() {
    let mut m = model(&[]);
    update(&mut m, key(KeyCode::Char('c')));
    assert_eq!(form(&m).kind, FormKind::Checkout);
    assert_eq!(derived(&m).suggestion, None);
    assert!(matches!(
        derived(&m).submission,
        Submission::Blocked(Blocked::Empty(FirstField::Target))
    ));

    type_text(&mut m, "axel/chargebee-webhook-handler-classes");
    let d = derived(&m);
    assert_eq!(d.name, "axel-chargebee");
    assert_eq!(
        d.suggestion.map(|s| s.source),
        Some(crate::model::NameSource::Branch)
    );
    assert!(matches!(
        d.submission,
        Submission::Ready(Launchable::Checkout {
            target: agent_core::names::Checkout::Branch(_),
            ..
        })
    ));

    update(&mut m, key(KeyCode::Esc));
    update(&mut m, key(KeyCode::Char('c')));
    update(
        &mut m,
        Msg::Paste("https://github.com/acme/api/pull/482".into()),
    );
    let d = derived(&m);
    assert_eq!(d.name, "pr-482");
    assert_eq!(
        d.suggestion.map(|s| s.source),
        Some(crate::model::NameSource::PullRequest(PrBranch::Asking)),
        "named by the number until GitHub says which branch"
    );

    update(&mut m, key(KeyCode::Esc));
    update(&mut m, key(KeyCode::Char('c')));
    type_text(&mut m, "https://github.com/acme/api/issues/5");
    assert!(matches!(
        derived(&m).submission,
        Submission::Blocked(Blocked::Target(_))
    ));
    assert!(
        matches!(form(&m).naming.state, NamingState::Idle),
        "never asks the model"
    );
}

fn checkout_naming(m: &Model) -> Option<CheckoutNaming> {
    match derived(m).submission {
        Submission::Ready(Launchable::Checkout { naming, .. }) => Some(naming),
        _ => None,
    }
}

#[test]
fn a_pull_requests_name_gains_its_branch_once_github_answers() {
    let mut m = model(&[]);
    update(&mut m, key(KeyCode::Char('c')));
    update(
        &mut m,
        Msg::Paste("https://github.com/acme/api/pull/69181".into()),
    );
    let Some((69181, ticket)) = branch_lookup(&tick(&mut m)) else {
        panic!("GitHub is asked for the branch");
    };
    assert_eq!(branch_lookup(&tick(&mut m)), None, "asked once");
    assert_eq!(derived(&m).name, "pr-69181");
    assert_eq!(
        checkout_naming(&m),
        Some(CheckoutNaming::Branch),
        "a launch before the answer names the agent from the branch it looks up"
    );

    update(
        &mut m,
        Msg::PullRequestBranch {
            ticket,
            result: Ok(own_head("chore/enum-predicates")),
        },
    );
    let d = derived(&m);
    assert_eq!(d.name, "pr-69181-chore-enum");
    assert_eq!(
        d.suggestion.map(|s| s.source),
        Some(crate::model::NameSource::PullRequest(PrBranch::Found))
    );
    assert_eq!(checkout_naming(&m), Some(CheckoutNaming::Form));
}

#[test]
fn a_typed_name_outlasts_the_pull_requests_branch() {
    let mut m = model(&[]);
    update(&mut m, key(KeyCode::Char('c')));
    update(
        &mut m,
        Msg::Paste("https://github.com/acme/api/pull/69181".into()),
    );
    let Some((_, ticket)) = branch_lookup(&tick(&mut m)) else {
        panic!("GitHub is asked for the branch");
    };
    update(&mut m, key(KeyCode::Tab));
    type_text(&mut m, "review-enums");
    update(
        &mut m,
        Msg::PullRequestBranch {
            ticket,
            result: Ok(own_head("chore/enum-predicates")),
        },
    );
    assert_eq!(derived(&m).name, "review-enums");
    assert_eq!(checkout_naming(&m), Some(CheckoutNaming::Form));
}

#[test]
fn an_answer_about_a_pull_request_since_edited_away_is_dropped() {
    let mut m = model(&[]);
    update(&mut m, key(KeyCode::Char('c')));
    type_text(&mut m, "https://github.com/acme/api/pull/48");
    let Some((48, stale)) = branch_lookup(&tick(&mut m)) else {
        panic!("GitHub is asked for the branch");
    };
    type_text(&mut m, "2");
    let Some((482, ticket)) = branch_lookup(&tick(&mut m)) else {
        panic!("the new link is asked about");
    };
    update(
        &mut m,
        Msg::PullRequestBranch {
            ticket: stale,
            result: Ok(own_head("feature/old")),
        },
    );
    assert_eq!(derived(&m).name, "pr-482", "an answer for #48");
    update(
        &mut m,
        Msg::PullRequestBranch {
            ticket,
            result: Ok(own_head("feature/x")),
        },
    );
    assert_eq!(derived(&m).name, "pr-482-feature-x");

    update(&mut m, key(KeyCode::Backspace));
    tick(&mut m);
    update(
        &mut m,
        Msg::PullRequestBranch {
            ticket,
            result: Ok(own_head("feature/x")),
        },
    );
    assert_eq!(
        derived(&m).name,
        "pr-48",
        "#482's answer doesn't name #48 once it's linked again"
    );
}

#[test]
fn a_failed_branch_lookup_keeps_the_number_and_says_why() {
    let mut m = model(&[]);
    update(&mut m, key(KeyCode::Char('c')));
    update(
        &mut m,
        Msg::Paste("https://github.com/acme/api/pull/482".into()),
    );
    let Some((_, ticket)) = branch_lookup(&tick(&mut m)) else {
        panic!("GitHub is asked for the branch");
    };
    let why = Cause::message("gh: not logged in".into());
    update(
        &mut m,
        Msg::PullRequestBranch {
            ticket,
            result: Err(why.clone()),
        },
    );
    let d = derived(&m);
    assert_eq!(d.name, "pr-482");
    assert_eq!(
        d.suggestion.map(|s| s.source),
        Some(crate::model::NameSource::PullRequest(PrBranch::Failed(why)))
    );
    assert_eq!(checkout_naming(&m), Some(CheckoutNaming::Branch));
}

#[test]
fn a_pull_request_in_a_prompt_is_named_by_its_branch_once_known() {
    let mut m = model(&[]);
    open_form(&mut m);
    type_text(
        &mut m,
        "review https://github.com/acme/api/pull/482 for races",
    );
    let Some((482, ticket)) = branch_lookup(&tick(&mut m)) else {
        panic!("GitHub is asked for the branch");
    };
    assert_eq!(derived(&m).name, "pr-482");
    update(
        &mut m,
        Msg::PullRequestBranch {
            ticket,
            result: Ok(own_head("feature/x")),
        },
    );
    assert_eq!(derived(&m).name, "pr-482-feature-x");

    update(&mut m, key(KeyCode::Esc));
    open_form(&mut m);
    type_text(
        &mut m,
        "https://linear.app/t/issue/ENG-9/races https://github.com/acme/api/pull/482",
    );
    assert_eq!(
        branch_lookup(&tick(&mut m)),
        None,
        "a Linear link names it first"
    );
}

#[test]
fn a_name_already_an_agent_attaches_on_its_branch_and_is_refused_on_another() {
    let on_branch = |path: &str, branch: &str| agent_core::model::Worktree {
        path: path.into(),
        head: agent_core::model::Head::Branch(branch.parse().expect("parses")),
    };
    let obs = Observation {
        sessions: agent_core::testing::standing(vec![SessionInfo {
            name: name("fix"),
            status: SessionStatus::Live {
                cwd: Some("/w/api/fix".into()),
            },
            identity: Identity::Unidentified,
        }]),
        repos: vec![(
            root("/src/api"),
            RepoWorktrees {
                main: wt("/src/api"),
                linked: vec![on_branch("/w/api/fix", "feature/x"), wt("/w/api/idle")],
            },
        )],
        ..Observation::default()
    };
    let snapshot = assemble(
        &obs,
        &Layout::new("/w".into()).expect("absolute"),
        &[],
        agent_core::testing::NAME_LIMIT,
    )
    .0;
    let mut m = crate::fixtures::model("/w/api/fix/src");
    m.view = crate::model::View::Focus;
    m.visibility = Visibility::All;
    update(&mut m, Msg::Snapshot(Ok((snapshot, Vec::new()))));
    update(&mut m, key(KeyCode::Char('c')));
    type_text(&mut m, "feature/x");
    update(&mut m, key(KeyCode::Tab));
    type_text(&mut m, "fix");
    assert!(matches!(
        derived(&m).submission,
        Submission::Ready(Launchable::Checkout { .. })
    ));
    update(&mut m, key(KeyCode::BackTab));
    type_text(&mut m, "-old");
    assert!(matches!(
        derived(&m).submission,
        Submission::Blocked(Blocked::OnAnotherBranch(Some(on))) if on.as_str() == "feature/x"
    ));
    update(&mut m, key(KeyCode::Enter));
    assert!(
        matches!(form(&m).phase, Phase::Editing),
        "refused before the worker"
    );

    update(&mut m, key(KeyCode::Esc));
    update(&mut m, key(KeyCode::Char('c')));
    update(
        &mut m,
        Msg::Paste("https://github.com/acme/api/pull/9".into()),
    );
    update(&mut m, key(KeyCode::Tab));
    type_text(&mut m, "fix");
    assert!(
        matches!(
            derived(&m).submission,
            Submission::Ready(Launchable::Checkout { .. })
        ),
        "a pull request's branch isn't known until the worker asks"
    );
}

#[test]
fn a_name_that_is_an_agent_in_another_repo_is_refused() {
    let mut m = model(&[]);
    update(&mut m, key(KeyCode::Char('c')));
    type_text(&mut m, "fix-ci");
    update(&mut m, key(KeyCode::Tab));
    type_text(&mut m, "fix");
    update(&mut m, key(KeyCode::Tab));
    type_text(&mut m, "web");
    assert!(matches!(
        derived(&m).submission,
        Submission::Blocked(Blocked::InAnotherRepo(repo)) if repo.name().as_deref() == Some("api")
    ));
}

#[test]
fn a_pull_request_link_picks_the_repo_it_names_while_nothing_is_typed() {
    let mut m = model(&[]);
    update(&mut m, key(KeyCode::Char('c')));
    update(
        &mut m,
        Msg::Paste("https://github.com/acme/web/pull/9".into()),
    );
    assert_eq!(
        derived(&m).repo_input,
        crate::model::RepoInput::Default(Some(root("/src/web")))
    );
    update(&mut m, key(KeyCode::Tab));
    update(&mut m, key(KeyCode::Tab));
    type_text(&mut m, "api");
    assert!(matches!(
        derived(&m).repo_input,
        crate::model::RepoInput::Search(Some(found)) if found == root("/src/api")
    ));

    update(&mut m, key(KeyCode::Esc));
    update(&mut m, key(KeyCode::Char('c')));
    update(
        &mut m,
        Msg::Paste("https://github.com/acme/other/pull/9".into()),
    );
    assert_eq!(
        derived(&m).repo_input,
        crate::model::RepoInput::Default(Some(root("/src/api"))),
        "an unknown repo keeps the selected one"
    );
}

#[test]
fn enter_in_the_checkout_form_submits_a_checkout_in_the_chosen_repo() {
    let mut m = model(&[]);
    update(&mut m, key(KeyCode::Char('c')));
    type_text(&mut m, "fix-ci");
    let effects = update(&mut m, key(KeyCode::Enter));
    let Some(Effect::Job(Job::Launch { launch, ticket, .. })) = effects.first() else {
        panic!("launches");
    };
    assert_eq!(
        *launch,
        Launchable::Checkout {
            name: name("fix-ci").to_string().parse().expect("parses"),
            naming: CheckoutNaming::Form,
            repo: crate::model::RepoChoice::Known(root("/src/api")),
            target: "fix-ci".parse().expect("parses"),
        }
    );
    assert!(matches!(form(&m).phase, Phase::Submitting { .. }));
    assert_eq!(m.launching, vec![(*ticket, name("fix-ci"))]);
    update(
        &mut m,
        Msg::Launched {
            ticket: *ticket,
            result: Err(Cause::message(
                "branch fix-ci not found locally or on origin".into(),
            )),
        },
    );
    assert!(matches!(form(&m).phase, Phase::Editing));
    assert_eq!(
        form(&m).error.as_ref().map(|e| e.says(&m)).as_deref(),
        Some("branch fix-ci not found locally or on origin")
    );
}

#[test]
fn a_checkout_that_reaches_another_worktree_is_followed_by_its_real_name() {
    let mut m = model(&[]);
    update(&mut m, key(KeyCode::Char('c')));
    type_text(&mut m, "feature/x");
    let effects = update(&mut m, key(KeyCode::Enter));
    let Some(Effect::Job(Job::Launch { ticket, .. })) = effects.first() else {
        panic!("launches");
    };
    let ticket = *ticket;
    update(&mut m, key(KeyCode::Esc));
    assert!(matches!(m.follow, Some(Follow::Started { .. })));
    update(
        &mut m,
        Msg::Launched {
            ticket,
            result: Ok(Arrived {
                session: name("idle"),
                spec: agent_core::process::LaunchSpec::new("agent"),
            }),
        },
    );
    assert!(matches!(&m.follow, Some(Follow::Started { name: Some(n), .. }) if *n == name("idle")));
}

#[test]
fn new_opens_on_the_selected_repo_and_derives_the_name() {
    let mut m = model(&[]);
    open_form(&mut m);
    assert_eq!(
        form(&m)
            .default_repo
            .as_ref()
            .map(|r| r.name().into_owned())
            .as_deref(),
        Some("api")
    );
    type_text(&mut m, "Fix the flaky login test");
    assert_eq!(
        form(&m).name.as_str(),
        "",
        "the name is a suggestion, not typed text"
    );
    assert_eq!(derived(&m).name, "fix-flaky-login-test");
    assert!(matches!(&derived(&m).check, NameCheck::Free(_)));
}

#[test]
fn derived_names_never_point_at_an_existing_agent() {
    let mut m = model(&[]);
    open_form(&mut m);
    type_text(&mut m, "fix");
    assert_eq!(derived(&m).name, "fix-2");
    assert!(matches!(&derived(&m).check, NameCheck::Free(_)));
}

#[test]
fn a_name_an_agent_has_in_another_case_is_never_offered_or_submitted() {
    let mut m = model(&[]);
    open_form(&mut m);
    type_text(&mut m, "FIX");
    assert!(derived(&m).name.eq_ignore_ascii_case("fix-2"));
    update(&mut m, key(KeyCode::Tab));
    type_text(&mut m, "Fix");
    let taken = NameCheck::OtherCase(name("fix"));
    assert_eq!(derived(&m).check, taken);
    assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
}

#[test]
fn overlong_names_cant_be_submitted() {
    let mut m = model(&[]);
    open_form(&mut m);
    update(&mut m, key(KeyCode::Tab));
    type_text(&mut m, "a-name-that-is-far-too-long");
    assert!(matches!(
        &derived(&m).check,
        NameCheck::TooLong { over, limit: 20 } if over.get() == 7
    ));
    assert!(update(&mut m, key(KeyCode::Enter)).is_empty());
    assert!(matches!(m.overlay, Overlay::New(_)));
}

#[test]
fn typing_a_name_replaces_the_suggestion() {
    let mut m = model(&[]);
    open_form(&mut m);
    type_text(&mut m, "add dark mode");
    update(&mut m, key(KeyCode::Tab));
    type_text(&mut m, "dm");
    assert_eq!(derived(&m).name, "dm");
    update(&mut m, key_with(KeyCode::Char('r'), KeyModifiers::CONTROL));
    assert_eq!(
        derived(&m).name,
        "add-dark-mode",
        "⌃R goes back to the suggestion"
    );
}
