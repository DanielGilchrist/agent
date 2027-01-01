use super::*;

fn with_actions(m: &mut Model) {
    m.actions = r#"
            [[action]]
            key = "t"
            label = "tests"
            run = ["bin/test", "{name}", "{repo}"]

            [[action]]
            key = "s"
            label = "dev server"
            terminal_event = { name = "agent-spawn-dev", value = "{path}" }
        "#
    .parse::<agent_core::config::Config>()
    .expect("succeeds")
    .actions;
}

#[test]
fn actions_run_on_the_selected_agent_with_its_details_as_arguments() {
    let mut m = model(&[]);
    with_actions(&mut m);
    update(&mut m, key(KeyCode::Char('x')));
    assert!(matches!(&m.overlay, Overlay::Actions(n) if n.as_str() == "fix"));
    let effects = update(&mut m, key(KeyCode::Char('t')));
    assert!(matches!(m.overlay, Overlay::None));
    let [Effect::Job(Job::Run { label, launch })] = effects.as_slice() else {
        panic!("expected a run")
    };
    assert_eq!(
        (label.as_str(), launch.program.to_str()),
        ("tests on fix", Some("bin/test"))
    );
    assert_eq!(launch.args, ["fix", "/src/api"]);
}

fn asked_needs(effects: &[Effect]) -> Vec<Need> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::CheckElsewhere(look) => Some(look.need),
            _ => None,
        })
        .collect()
}

fn after_action(key_char: char) -> Model {
    let mut m = model(&[]);
    with_actions(&mut m);
    update(&mut m, key(KeyCode::Char('x')));
    update(&mut m, key(KeyCode::Char(key_char)));
    m.preview_at = None;
    m
}

#[test]
fn an_action_that_leaves_the_tui_running_is_followed_shortly_by_one_look_for_other_windows() {
    for action in ['s', 't'] {
        let mut m = after_action(action);
        let early = m
            .clock
            .after(ELSEWHERE_RECHECK_AFTER.saturating_sub(Duration::from_millis(1)));
        assert!(asked_needs(&tick_at(&mut m, early)).is_empty(), "not yet");
        let due = m.clock.after(ELSEWHERE_RECHECK_AFTER);
        assert_eq!(asked_needs(&tick_at(&mut m, due)), [Need::Refresh]);
        let after = m.clock.after(ELSEWHERE_RECHECK_AFTER * 2);
        assert!(
            asked_needs(&tick_at(&mut m, after)).is_empty(),
            "asked once"
        );
    }
}

#[test]
fn the_look_after_an_action_waits_for_a_pane_that_is_checking_and_asks_once_it_settles() {
    let mut m = after_action('s');
    let due = m.clock.after(ELSEWHERE_RECHECK_AFTER);
    m.pane = Pane::Checking {
        name: name("fix"),
        then: Checked::Preview,
        until: due.mono() + Duration::from_secs(60),
    };
    assert!(asked_needs(&tick_at(&mut m, due)).is_empty(), "deferred");
    m.pane = Pane::Empty;
    let next = m.clock.after(Duration::from_millis(100));
    assert_eq!(asked_needs(&tick_at(&mut m, next)), [Need::Refresh]);
}

#[test]
fn actions_needing_a_checkout_git_cannot_read_are_refused() {
    let mut m = model(&[]);
    with_actions(&mut m);
    m.track(&name("fix")).inspection = Some(crate::fixtures::inspection(m.clock.mono()));
    update(
        &mut m,
        Msg::Inspected {
            name: name("fix"),
            stacking: Stacking::default(),
            read: Err(Cause::message("not a git repository".into())),
            created: Ok(Vec::new()),
        },
    );
    update(&mut m, key(KeyCode::Char('x')));
    assert!(update(&mut m, key(KeyCode::Char('s'))).is_empty());
    assert!(
        m.status
            .as_ref()
            .is_some_and(|s| s.kind == StatusKind::Error && s.text.contains("no {path}"))
    );
}

#[test]
fn without_actions_x_says_where_to_add_them() {
    let mut m = model(&[]);
    update(&mut m, key(KeyCode::Char('x')));
    assert!(matches!(m.overlay, Overlay::None));
    assert!(
        m.status
            .as_ref()
            .is_some_and(|s| s.text.contains("config.toml"))
    );
}

#[test]
fn kill_is_only_offered_for_running_sessions() {
    let mut m = model(&[]);
    update(&mut m, key(KeyCode::Char('d')));
    assert!(matches!(&m.overlay, Overlay::Confirm(Confirm::Kill(r)) if r.name().as_str() == "fix"));
    update(&mut m, key(KeyCode::Esc));
    update(&mut m, key(KeyCode::Char('j')));
    update(&mut m, key(KeyCode::Char('j')));
    assert_eq!(selected(&m).as_deref(), Some("api"));
    update(&mut m, key(KeyCode::Char('d')));
    assert!(matches!(m.overlay, Overlay::None));
    assert!(
        m.status
            .as_ref()
            .is_some_and(|s| s.text == "api isn't running. D removes it")
    );
}
