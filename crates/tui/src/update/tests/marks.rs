use super::*;
use crate::fixtures::{fleet, planned_removal};
use crate::marks::{Broadcast, Mark};
use agent_core::testing::{Doing, World};

fn on(m: &mut Model, agent: &str) {
    m.set_cursor(Cursor::Entry(name(agent)));
}

fn mark(m: &mut Model, agents: &[&str]) {
    for agent in agents {
        on(m, agent);
        update(m, key(KeyCode::Char('V')));
    }
}

/// The marked agents, sorted.
fn marked(m: &Model) -> Vec<String> {
    let mut names: Vec<String> = m
        .marks()
        .into_iter()
        .flat_map(crate::marks::Several::into_vec)
        .map(|name| name.to_string())
        .collect();
    names.sort();
    names
}

fn said(m: &Model) -> Option<String> {
    m.status.as_ref().map(|status| status.text.clone())
}

fn hint(m: &Model, keys: &str) -> Option<String> {
    crate::keymap::footer(&Situation::of(m), &crate::keymap::Spelling::default())
        .into_iter()
        .find(|h| h.keys == keys)
        .map(|h| h.label.into_owned())
}

fn sent_to(effects: &[Effect]) -> Vec<(String, Ticket)> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Job(Job::Reply { to, ticket, .. }) => Some((to.to_string(), *ticket)),
            _ => None,
        })
        .collect()
}

#[test]
fn capital_v_marks_the_agent_under_the_cursor_and_again_unmarks_it() {
    let mut m = fleet(10);
    mark(&mut m, &["payroll-fix-3", "auth-refresh-2"]);
    assert_eq!(marked(&m), ["auth-refresh-2", "payroll-fix-3"]);
    assert_eq!(m.mark(&name("payroll-fix-3")), Mark::Marked);
    mark(&mut m, &["payroll-fix-3"]);
    assert_eq!(marked(&m), ["auth-refresh-2"]);
    assert_eq!(
        m.selected_entry().map(|e| e.name().to_string()).as_deref(),
        Some("payroll-fix-3"),
        "the cursor stays"
    );
}

#[test]
fn marks_last_across_tabs_and_repos() {
    let mut m = fleet(10);
    mark(&mut m, &["payroll-fix-3", "docs-sweep-6"]);
    update(&mut m, key(KeyCode::Char(']')));
    update(&mut m, key(KeyCode::Char(']')));
    assert_eq!(marked(&m), ["docs-sweep-6", "payroll-fix-3"]);
}

#[test]
fn capital_v_marks_in_the_needs_you_tab_and_the_bulk_keys_act_there() {
    let mut m = fleet(10);
    m.show_view(crate::model::Tab::NeedsYou);
    let mut first_two: Vec<String> = m.needs_you()[..2].iter().map(ToString::to_string).collect();
    update(&mut m, key(KeyCode::Char('V')));
    update(&mut m, key(KeyCode::Char('j')));
    update(&mut m, key(KeyCode::Char('V')));
    first_two.sort();
    assert_eq!(marked(&m), first_two);
    assert_eq!(hint(&m, "d").as_deref(), Some("kill 2"));
}

#[test]
fn a_repo_row_cant_be_marked() {
    let mut m = fleet(10);
    m.show_view(crate::model::Tab::Overview);
    let repo = m
        .snapshot()
        .expect("loaded")
        .repos()
        .iter()
        .find(|r| r.name().as_deref() == Some("helpcentre0"))
        .expect("a repo")
        .key()
        .clone();
    m.set_cursor(Cursor::Repo(repo));
    assert!(m.selected_entry().is_none());
    assert!(update(&mut m, key(KeyCode::Char('V'))).is_empty());
    assert_eq!(marked(&m), Vec::<String>::new());
    assert_eq!(said(&m).as_deref(), Some("only agents can be marked"));
}

#[test]
fn esc_in_the_list_clears_every_mark() {
    let mut m = fleet(10);
    mark(&mut m, &["payroll-fix-3", "auth-refresh-2", "docs-sweep-6"]);
    assert!(update(&mut m, key(KeyCode::Esc)).is_empty());
    assert_eq!(marked(&m), Vec::<String>::new());
    assert!(matches!(m.panel, Panel::Agents));
}

#[test]
fn a_mark_goes_when_its_agent_leaves_the_snapshot_and_doesnt_come_back_with_it() {
    let mut m = model(&[]);
    mark(&mut m, &["fix", "web"]);
    assert_eq!(marked(&m), ["fix", "web"]);
    update(&mut m, Msg::Snapshot(Ok((snapshot_with(&[]), Vec::new()))));
    assert_eq!(marked(&m), ["web"]);
    let sessions = vec![SessionInfo {
        name: name("fix"),
        status: SessionStatus::Live {
            cwd: Some("/w/api/fix".into()),
        },
        identity: Identity::Unidentified,
    }];
    update(
        &mut m,
        Msg::Snapshot(Ok((snapshot(sessions, &[]), Vec::new()))),
    );
    assert_eq!(marked(&m), ["web"], "fix is back unmarked");
}

#[test]
fn the_footer_offers_the_bulk_keys_only_while_agents_are_marked() {
    let mut m = fleet(10);
    on(&mut m, "payroll-fix-3");
    assert_eq!(hint(&m, "s").as_deref(), Some("send"));
    assert_eq!(hint(&m, "V").as_deref(), Some("mark"));
    assert_eq!(hint(&m, "Esc"), None);
    mark(&mut m, &["payroll-fix-3", "auth-refresh-2"]);
    on(&mut m, "payroll-fix-3");
    assert_eq!(hint(&m, "s").as_deref(), Some("send to 2"));
    assert_eq!(hint(&m, "r").as_deref(), Some("restart 2"));
    assert_eq!(hint(&m, "d").as_deref(), Some("kill 2"));
    assert_eq!(hint(&m, "D").as_deref(), Some("remove 2"));
    assert_eq!(hint(&m, "V").as_deref(), Some("unmark"));
    assert_eq!(hint(&m, "Esc").as_deref(), Some("clear marks"));
    update(&mut m, key(KeyCode::Esc));
    assert_eq!(hint(&m, "s").as_deref(), Some("send"));
    assert_eq!(hint(&m, "Esc"), None);
}

#[test]
fn the_peek_keeps_its_own_send_while_agents_are_marked() {
    let mut m = fleet(10);
    mark(&mut m, &["payroll-fix-3", "auth-refresh-2"]);
    crate::fixtures::connect(&mut m, "payroll-fix-3", crate::model::Mode::Nav);
    m.peek = Some(crate::model::Peek::Pane);
    assert_eq!(hint(&m, "s").as_deref(), Some("send"));
    update(&mut m, key(KeyCode::Char('s')));
    assert!(
        matches!(&m.overlay, Overlay::Talk(Recipient::Agent(to)) if to.as_str() == "payroll-fix-3")
    );
}

/// Marks a sendable trio and one asking agent, then sends `hi` to them.
fn broadcast() -> (Model, Vec<Effect>) {
    let mut m = fleet(10);
    mark(
        &mut m,
        &[
            "helpcentre0",
            "rate-limit-1",
            "auth-refresh-2",
            "payroll-fix-3",
        ],
    );
    update(&mut m, key(KeyCode::Char('s')));
    assert!(
        matches!(&m.overlay, Overlay::Broadcast(to) if to.count().get() == 4),
        "one box for every marked agent"
    );
    type_text(&mut m, "hi");
    let effects = update(&mut m, key(KeyCode::Enter));
    (m, effects)
}

#[test]
fn a_bulk_send_types_into_every_agent_nothing_holds_and_keeps_the_refused_marked() {
    let (mut m, effects) = broadcast();
    assert_eq!(replies(&effects), ["hi", "hi", "hi"]);
    let mut sent = sent_to(&effects);
    sent.sort();
    assert_eq!(
        sent.iter().map(|(to, _)| to.as_str()).collect::<Vec<_>>(),
        ["auth-refresh-2", "payroll-fix-3", "rate-limit-1"],
        "helpcentre0 is asking, so nothing is typed into it"
    );
    assert!(matches!(m.overlay, Overlay::None));
    for (to, ticket) in [&sent[0], &sent[2]] {
        update(
            &mut m,
            Msg::Sent {
                to: name(to),
                ticket: *ticket,
                result: Ok(()),
            },
        );
    }
    assert_eq!(
        marked(&m),
        [
            "auth-refresh-2",
            "helpcentre0",
            "payroll-fix-3",
            "rate-limit-1"
        ],
        "nothing changes until every agent has answered"
    );
    let (last, ticket) = &sent[1];
    update(
        &mut m,
        Msg::Sent {
            to: name(last),
            ticket: *ticket,
            result: Err(SendError::Held(Hold::Booting)),
        },
    );
    assert_eq!(marked(&m), ["helpcentre0", "payroll-fix-3"]);
    assert_eq!(
        m.shown_status(),
        Some((
            "sent 2 · helpcentre0 is asking (not sent) · payroll-fix-3 is still booting (not sent)"
                .to_string(),
            StatusKind::Warning
        ))
    );
    update(&mut m, key(KeyCode::Char('s')));
    assert!(
        matches!(&m.overlay, Overlay::Broadcast(to) if to.count().get() == 2),
        "a second s goes to the refused ones only"
    );
    assert!(matches!(&m.broadcast, Broadcast::Editing(text) if text.as_str() == "hi"));
}

#[test]
fn a_bulk_send_reaches_an_agent_running_a_command_the_user_already_approved() {
    let mut m = fleet(10);
    crate::fixtures::ask_to_run(&mut m, "auth-refresh-2", "make");
    let effects = tick(&mut m);
    crate::fixtures::found_call(
        &mut m,
        &effects,
        "auth-refresh-2",
        agent_core::transcript::CallSeen::Started,
        30,
    );
    mark(&mut m, &["rate-limit-1", "auth-refresh-2", "payroll-fix-3"]);
    update(&mut m, key(KeyCode::Char('s')));
    type_text(&mut m, "hi");
    let mut sent = sent_to(&update(&mut m, key(KeyCode::Enter)));
    sent.sort();
    assert_eq!(
        sent.iter().map(|(to, _)| to.as_str()).collect::<Vec<_>>(),
        ["auth-refresh-2", "payroll-fix-3", "rate-limit-1"]
    );
    for (to, ticket) in sent {
        update(
            &mut m,
            Msg::Sent {
                to: name(&to),
                ticket,
                result: Ok(()),
            },
        );
    }
    assert_eq!(marked(&m), Vec::<String>::new());
}

#[test]
fn a_bulk_send_leaves_each_agents_own_box_alone() {
    let (m, _) = broadcast();
    for agent in ["rate-limit-1", "auth-refresh-2", "payroll-fix-3"] {
        assert!(
            m.tracked(&name(agent))
                .and_then(|t| t.compose.as_ref())
                .is_none()
        );
    }
}

#[test]
fn a_bulk_send_that_reaches_everyone_unmarks_them_and_clears_the_text() {
    let mut m = fleet(10);
    mark(&mut m, &["rate-limit-1", "auth-refresh-2"]);
    update(&mut m, key(KeyCode::Char('s')));
    type_text(&mut m, "go");
    let effects = update(&mut m, key(KeyCode::Enter));
    for (to, ticket) in sent_to(&effects) {
        update(
            &mut m,
            Msg::Sent {
                to: name(&to),
                ticket,
                result: Ok(()),
            },
        );
    }
    assert_eq!(marked(&m), Vec::<String>::new());
    assert_eq!(said(&m).as_deref(), Some("sent 2"));
    assert!(matches!(m.broadcast, Broadcast::Idle));
}

#[test]
fn d_with_marks_confirms_once_and_kills_every_running_one() {
    let mut m = fleet(10);
    mark(
        &mut m,
        &["payroll-fix-3", "auth-refresh-2", "leave-request-7"],
    );
    assert!(update(&mut m, key(KeyCode::Char('d'))).is_empty());
    let Overlay::Confirm(Confirm::MarkedKills(bulk)) = &m.overlay else {
        panic!("one confirmation");
    };
    assert_eq!(bulk.go.count().get(), 2);
    assert_eq!(bulk.skipped.len(), 1, "leave-request-7 has exited");
    let effects = update(&mut m, key(KeyCode::Char('y')));
    let killed: Vec<String> = effects
        .iter()
        .filter_map(|e| match e {
            Effect::Job(Job::Kill(running)) => Some(running.name().to_string()),
            _ => None,
        })
        .collect();
    assert_eq!(killed, ["auth-refresh-2", "payroll-fix-3"]);
    assert_eq!(
        marked(&m),
        ["leave-request-7"],
        "the skipped one stays marked"
    );
}

#[test]
fn r_with_marks_plans_each_then_confirms_once_and_restarts_them_all() {
    let mut m = fleet(10);
    mark(&mut m, &["payroll-fix-3", "auth-refresh-2"]);
    let effects = update(&mut m, key(KeyCode::Char('r')));
    let asked: Vec<Ticket> = effects
        .iter()
        .filter_map(|e| match e {
            Effect::Job(Job::PlanRestart { ticket, .. }) => Some(*ticket),
            _ => None,
        })
        .collect();
    assert_eq!(asked.len(), 2);
    assert!(matches!(m.overlay, Overlay::Gathering(_)));
    let world = World::new();
    for (ticket, (agent, doing)) in asked.into_iter().zip([
        ("auth-refresh-2", Doing::Idle),
        ("payroll-fix-3", Doing::Working),
    ]) {
        update(
            &mut m,
            Msg::RestartPlanned {
                ticket,
                result: Ok(crate::fixtures::restart_approval(&world, agent, doing)),
            },
        );
    }
    let Overlay::Confirm(Confirm::MarkedRestarts(bulk)) = &m.overlay else {
        panic!("one confirmation, though one is idle");
    };
    assert_eq!(bulk.go.count().get(), 2);
    let effects = update(&mut m, key(KeyCode::Enter));
    let restarted: Vec<String> = effects
        .iter()
        .filter_map(|e| match e {
            Effect::Restart(restarts) => Some(restarts.iter().map(|r| r.name().to_string())),
            _ => None,
        })
        .flatten()
        .collect();
    assert_eq!(restarted, ["auth-refresh-2", "payroll-fix-3"]);
    assert!(
        m.underway(&name("payroll-fix-3")).is_some(),
        "the restart machinery R uses carries them"
    );
    assert_eq!(marked(&m), Vec::<String>::new());
}

#[test]
fn a_plan_answering_after_esc_opens_nothing() {
    let mut m = fleet(10);
    mark(&mut m, &["payroll-fix-3"]);
    let effects = update(&mut m, key(KeyCode::Char('D')));
    let Some(ticket) = effects.iter().find_map(|e| match e {
        Effect::Job(Job::PlanRemoval { ticket, .. }) => Some(*ticket),
        _ => None,
    }) else {
        panic!("a removal is planned");
    };
    update(&mut m, key(KeyCode::Esc));
    assert!(matches!(m.overlay, Overlay::None));
    update(
        &mut m,
        Msg::RemovalPlanned {
            ticket,
            result: Err(crate::cause::Cause::message("late".into())),
        },
    );
    assert!(matches!(m.overlay, Overlay::None));
    assert_eq!(marked(&m), ["payroll-fix-3"]);
}

#[test]
fn d_with_only_unkillable_marks_says_why_and_opens_nothing() {
    let mut m = fleet(10);
    mark(&mut m, &["leave-request-7", "triage-flow-8"]);
    update(&mut m, key(KeyCode::Char('d')));
    assert!(matches!(m.overlay, Overlay::None));
    assert_eq!(
        said(&m).as_deref(),
        Some("can't kill leave-request-7: not running · triage-flow-8: not running")
    );
}

fn removal_plan(world: &World, agent: &str) -> agent_core::ops::RemovalPlan {
    world.agent(agent, Doing::Idle);
    planned_removal(world, agent)
}

#[test]
fn a_removal_lets_go_of_the_agents_terminal_only_when_its_session_goes() {
    for stays in [false, true] {
        let world = World::new();
        let mut plan = removal_plan(&world, "auth-refresh-2");
        if stays {
            world.launched_in("auth-refresh-2", None);
            plan = planned_removal(&world, "auth-refresh-2");
        }
        let mut m = fleet(10);
        crate::fixtures::connect(&mut m, "auth-refresh-2", crate::model::Mode::Nav);
        m.overlay = Overlay::Confirm(Confirm::Remove(crate::model::Proposal::from(plan)));
        let effects = update(&mut m, key(KeyCode::Char('y')));
        assert!(matches!(effects.as_slice(), [Effect::Job(Job::Remove(..))]));
        assert_eq!(m.pane.session().is_some(), stays);
    }
}

#[test]
fn capital_d_with_marks_confirms_once_and_removes_every_planned_one() {
    let mut m = fleet(10);
    mark(&mut m, &["payroll-fix-3", "auth-refresh-2", "obs-layout-4"]);
    let effects = update(&mut m, key(KeyCode::Char('D')));
    let asked: Vec<Ticket> = effects
        .iter()
        .filter_map(|e| match e {
            Effect::Job(Job::PlanRemoval { ticket, .. }) => Some(*ticket),
            _ => None,
        })
        .collect();
    assert_eq!(asked.len(), 3);
    let world = World::new();
    let results = [
        Ok(removal_plan(&world, "auth-refresh-2")),
        Ok(removal_plan(&world, "payroll-fix-3")),
        Err(crate::cause::Cause::message("git broke".into())),
    ];
    for (ticket, result) in asked.into_iter().zip(results) {
        assert!(
            matches!(m.overlay, Overlay::Gathering(_)),
            "still gathering"
        );
        update(&mut m, Msg::RemovalPlanned { ticket, result });
    }
    let Overlay::Confirm(Confirm::MarkedRemovals(bulk)) = &m.overlay else {
        panic!("one confirmation");
    };
    assert_eq!(bulk.go.count().get(), 2);
    assert_eq!(bulk.skipped.len(), 1, "the plan that failed");
    let key_to_go = bulk.go_key();
    let effects = update(&mut m, key(KeyCode::Char(key_to_go)));
    let removed: Vec<String> = effects
        .iter()
        .filter_map(|e| match e {
            Effect::Job(Job::Remove(approved, _)) => Some(approved.name().to_string()),
            _ => None,
        })
        .collect();
    assert_eq!(removed, ["auth-refresh-2", "payroll-fix-3"]);
    for agent in &removed {
        let gone = crate::worker::Gone {
            background: agent_core::ops::BackgroundFate::NoneFound,
            branches: None,
            warnings: Vec::new(),
        };
        let result = Ok(gone);
        let name = name(agent);
        update(&mut m, Msg::Removed { name, result });
    }
    assert_eq!(
        said(&m).as_deref(),
        Some("removed auth-refresh-2, payroll-fix-3")
    );
    assert_eq!(
        marked(&m),
        ["obs-layout-4"],
        "the one that failed stays marked"
    );
}

/// Marks `agents`, asks to remove them and answers with their plans in
/// `world`, which opens the confirmation.
fn confirm_removals(m: &mut Model, world: &World, agents: &[&str]) {
    mark(m, agents);
    for effect in update(m, key(KeyCode::Char('D'))) {
        let Effect::Job(Job::PlanRemoval { target, ticket }) = effect else {
            panic!("only plans");
        };
        let agent = match &target {
            agent_core::model::Removable::Worktree(worktree) => worktree.name(),
            agent_core::model::Removable::Folder(folder) => folder.name(),
            agent_core::model::Removable::Session(session) => panic!("{}", session.name),
        };
        let result = Ok(planned_removal(world, agent.as_str()));
        update(m, Msg::RemovalPlanned { ticket, result });
    }
}

/// Presses `Y` and removes what that approves from `world`, one after the
/// other as the worker does.
fn discard(m: &mut Model, world: &World) {
    for effect in update(m, key(KeyCode::Char('Y'))) {
        let Effect::Job(Job::Remove(approved, _)) = effect else {
            panic!("only removals");
        };
        let name = approved.name();
        let result = agent_core::ops::remove(world.svc(), approved)
            .map(|_| crate::worker::Gone {
                background: agent_core::ops::BackgroundFate::NoneFound,
                branches: None,
                warnings: Vec::new(),
            })
            .map_err(|e| crate::cause::Cause::of(&e));
        update(m, Msg::Removed { name, result });
    }
}

#[test]
fn capital_d_removes_marked_agents_with_and_without_a_repo_and_files_need_a_capital_y() {
    let world = World::new();
    let worktree = world.agent("payroll-fix-3", Doing::Idle);
    let folder = world.own_folder("stats");
    std::fs::write(folder.path().join("a.csv"), "x").expect("writes");
    let mut m = crate::fixtures::fleet_beside(10, &["stats"]);
    confirm_removals(&mut m, &world, &["payroll-fix-3", "stats"]);
    assert!(update(&mut m, key(KeyCode::Char('y'))).is_empty());
    discard(&mut m, &world);
    assert!(!worktree.cwd().exists() && !folder.path().exists());
    assert_eq!(marked(&m), Vec::<String>::new());
}

#[test]
fn a_marked_folder_that_changed_since_it_was_shown_stays_and_is_said_after_the_rest_go() {
    let world = World::new();
    let agents = ["alpha", "beta", "gamma", "delta"];
    let folders = agents.map(|agent| world.own_folder(agent));
    for folder in &folders {
        std::fs::write(folder.path().join("a.csv"), "x").expect("writes");
    }
    let mut m = crate::fixtures::fleet_beside(1, &agents);
    confirm_removals(&mut m, &world, &agents);
    for changed in [&folders[0], &folders[1]] {
        std::fs::write(changed.path().join("since.csv"), "x").expect("writes");
    }
    discard(&mut m, &world);
    assert_eq!(
        folders.map(|folder| folder.path().exists()),
        [true, true, false, false]
    );
    let said = said(&m).expect("says so");
    let wanted = "2 not removed: alpha, beta · alpha changed since it was shown. Check it again · \
                  beta changed since it was shown. Check it again · removed delta, gamma";
    assert_eq!(said, wanted);
    assert_eq!(marked(&m), ["alpha", "beta"]);
}

#[test]
fn a_poll_that_fails_again_while_marked_agents_are_removed_is_said_once() {
    let world = World::new();
    let agents = ["alpha", "beta"];
    for agent in agents {
        world.own_folder(agent);
    }
    let mut m = crate::fixtures::fleet_beside(1, &agents);
    confirm_removals(&mut m, &world, &agents);
    update(&mut m, key(KeyCode::Char('y')));
    let failing = || Err(crate::cause::Cause::message("no store".into()));
    for _ in 0..3 {
        update(&mut m, Msg::Done(failing()));
        assert_eq!(said(&m).as_deref(), Some("no store"));
    }
    let answer = |name| Msg::Removed {
        name,
        result: Err(crate::cause::Cause::message("git broke".into())),
    };
    update(&mut m, answer(name("alpha")));
    assert_eq!(said(&m).as_deref(), Some("no store"), "one hasn't answered");
    update(&mut m, answer(name("beta")));
    assert_eq!(
        said(&m).as_deref(),
        Some("2 not removed: alpha, beta · alpha: git broke · beta: git broke")
    );
    update(&mut m, Msg::Done(failing()));
    assert_eq!(said(&m).as_deref(), Some("no store"));
}

#[test]
fn capital_d_on_another_agent_while_marked_ones_are_removed_acts_on_it_alone() {
    let world = World::new();
    let agents = ["alpha", "beta"];
    for agent in agents {
        world.own_folder(agent);
    }
    let mut m = crate::fixtures::fleet_beside(1, &["alpha", "beta", "gamma"]);
    confirm_removals(&mut m, &world, &agents);
    assert_eq!(update(&mut m, key(KeyCode::Char('y'))).len(), 2);
    assert_eq!(marked(&m), Vec::<String>::new());
    on(&mut m, "gamma");
    let effects = update(&mut m, key(KeyCode::Char('D')));
    let planned: Vec<_> = effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Job(Job::PlanRemoval {
                target: agent_core::model::Removable::Folder(folder),
                ..
            }) => Some(folder.name().as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(planned, ["gamma"]);
    let failed = |agent: &str| Msg::Removed {
        name: name(agent),
        result: Err(crate::cause::Cause::message("git broke".into())),
    };
    update(&mut m, failed("alpha"));
    assert_eq!(marked(&m), ["alpha"]);
}

#[test]
fn an_agent_that_wasnt_marked_or_is_no_longer_listed_isnt_marked_when_its_removal_fails() {
    let world = World::new();
    world.own_folder("alpha");
    let failed = || Msg::Removed {
        name: name("alpha"),
        result: Err(crate::cause::Cause::message("git broke".into())),
    };

    let mut m = crate::fixtures::fleet_beside(1, &["alpha"]);
    let plan = planned_removal(&world, "alpha");
    m.overlay = Overlay::Confirm(Confirm::Remove(plan.into()));
    assert_eq!(update(&mut m, key(KeyCode::Char('y'))).len(), 1);
    update(&mut m, failed());
    assert_eq!(marked(&m), Vec::<String>::new());

    let mut m = crate::fixtures::fleet_beside(1, &["alpha"]);
    confirm_removals(&mut m, &world, &["alpha"]);
    assert_eq!(update(&mut m, key(KeyCode::Char('y'))).len(), 1);
    let without = crate::fixtures::fleet(1)
        .snapshot()
        .expect("loaded")
        .clone();
    update(&mut m, Msg::Snapshot(Ok((without, Vec::new()))));
    update(&mut m, failed());
    assert_eq!(m.mark(&name("alpha")), Mark::Unmarked);
}

#[test]
fn what_a_removal_leaves_says_which_agent_it_is_about_when_several_were_removed() {
    use agent_core::ops::BackgroundFate;
    let said_after = |agents: &[&str]| {
        let mut m = crate::fixtures::fleet_beside(1, agents);
        for agent in agents {
            let (name, called) = (name(agent), m.called(&name(agent)));
            m.in_flight
                .remove(name, called, Mark::Marked)
                .expect("idle");
        }
        for agent in agents {
            let why = crate::cause::Cause::message("pruning worktrees: git broke".into());
            let (background, warnings) = match *agent {
                "alpha" => (BackgroundFate::NoneFound, Vec::new()),
                _ => (BackgroundFate::Unknown, vec![why]),
            };
            let result = Ok(crate::worker::Gone {
                background,
                branches: None,
                warnings,
            });
            let name = name(agent);
            update(&mut m, Msg::Removed { name, result });
        }
        said(&m).expect("says so")
    };
    assert_eq!(
        said_after(&["beta"]),
        "removed beta · any background session stays, since its conversation isn't known, but \
         pruning worktrees: git broke"
    );
    assert_eq!(
        said_after(&["alpha", "beta"]),
        "removed alpha, beta · beta: any background session stays, since its conversation isn't \
         known, but beta: pruning worktrees: git broke"
    );
}
