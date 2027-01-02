//! `agent repo --harness`: the repo's own session runs another harness.

use agent_core::handoff::SwitchMode;
use agent_core::names::HarnessId;
use agent_core::ops::{self, Launch, Services, SwitchApproval, SwitchTo};
use agent_core::paths::RepoRoot;
use anyhow::Result;

use crate::restart::{Interrupting, OnStops, Terminal, confirm_stops};

/// Opens the session of `repo` with `harness`, stopping one that runs another.
pub fn repo(
    svc: Services<'_>,
    repo: &RepoRoot,
    harness: HarnessId,
    on_stops: OnStops,
    terminal: Terminal,
    ask: &mut dyn FnMut(&str) -> bool,
) -> Result<Launch> {
    let to = SwitchTo {
        harness,
        model: None,
        mode: SwitchMode::Transfer,
    };
    let go = match ops::plan_repo_switch(svc, repo, to)? {
        SwitchApproval::Already(already) => return Ok(already.open(svc)?),
        SwitchApproval::Free(go) => go,
        SwitchApproval::Needs(would_switch) => {
            confirm_stops(
                Interrupting::Switch,
                &would_switch.switch().name(),
                would_switch.stops(),
                on_stops,
                terminal,
                ask,
            )?;
            would_switch.force()
        }
    };
    Ok(ops::switch(svc, go)?)
}

#[cfg(test)]
mod tests {
    use agent_core::activity::{Input, MainEvent, Reported};
    use agent_core::names::SessionName;
    use agent_core::ports::Store;
    use agent_core::record::AgentRecord;
    use agent_core::sessions::SessionStatus;
    use agent_core::testing::World;

    use super::*;

    fn api() -> SessionName {
        "api".parse().expect("parses")
    }

    /// The main checkout's agent is working.
    fn working() -> (World, HarnessId) {
        let mut w = World::new();
        let other = w.add_harness("other");
        let cwd = w.vcs.root.path().to_path_buf();
        let record = AgentRecord::new(w.harness().id().clone(), None);
        w.store.records.lock().expect("lock").insert(api(), record);
        w.add_session("api", SessionStatus::Live { cwd: Some(cwd) });
        let prompted = Reported::main(MainEvent::Prompted(Input::User("go".into())));
        w.store.report(&api(), prompted).expect("reports");
        (w, other)
    }

    fn switch(
        w: &World,
        harness: &HarnessId,
        on_stops: OnStops,
        terminal: Terminal,
        answer: bool,
    ) -> (Result<Launch>, Vec<String>) {
        let mut asked = Vec::new();
        let mut ask = |question: &str| {
            asked.push(question.to_string());
            answer
        };
        let harness = harness.clone();
        let done = repo(w.svc(), &w.vcs.root, harness, on_stops, terminal, &mut ask);
        (done, asked)
    }

    #[test]
    fn a_busy_repo_session_without_a_terminal_is_switched_only_when_forced() {
        let (w, other) = working();
        let (refused, asked) = switch(&w, &other, OnStops::Ask, Terminal::Absent, true);
        assert_eq!(
            refused.expect_err("refused").to_string(),
            "not switching api: it is working (re-run with --force to interrupt it)"
        );
        assert_eq!(asked.len(), 0);
        assert_eq!(w.host.killed().len(), 0);

        let (forced, _) = switch(&w, &other, OnStops::Force, Terminal::Absent, false);
        forced.expect("switches");
        assert_eq!(w.host.killed(), [api()]);
        assert!(w.store.repos().expect("reads").contains(&w.vcs.root));
    }

    #[test]
    fn a_busy_repo_session_at_a_terminal_is_switched_only_on_a_yes() {
        let (w, other) = working();
        let (no, asked) = switch(&w, &other, OnStops::Ask, Terminal::Attached, false);
        assert_eq!(asked, ["api is working. Switch it? [y/N] "]);
        assert_eq!(no.expect_err("declined").to_string(), "not switching api");
        assert_eq!(w.host.killed().len(), 0);

        let (yes, _) = switch(&w, &other, OnStops::Ask, Terminal::Attached, true);
        yes.expect("switches");
        assert_eq!(w.host.killed(), [api()]);
    }

    #[test]
    fn a_busy_repo_session_that_runs_the_harness_already_is_joined() {
        let (w, _) = working();
        let same = w.harness().id().clone();
        let (joined, asked) = switch(&w, &same, OnStops::Ask, Terminal::Absent, false);
        joined.expect("joins");
        assert_eq!((asked.len(), w.host.killed().len()), (0, 0));
    }
}
