use agent_core::model::Startable;
use agent_core::ops::{Switch, SwitchApproval, SwitchTo};
use agent_core::sessions::SessionInfo;
use crossterm::event::KeyCode;

use super::{Effect, Job, await_client, start_reached, waiting_on};
use crate::cause::Cause;
use crate::model::{Confirm, Follow, Landing, Model, Overlay, Planning, SwitchAsk, Ticket};
use crate::track::Starting;
use crate::worker::SwitchAsked;

/// Works out whether switching the agent `at`, `shown` with that session,
/// would interrupt it.
pub(super) fn request(
    m: &mut Model,
    at: Startable,
    shown: Option<SessionInfo>,
    to: SwitchTo,
) -> Vec<Effect> {
    let ticket = m.ticket();
    m.overlay = Overlay::Planning {
        ticket,
        planning: Planning::Switch(at.name()),
    };
    vec![Effect::Job(Job::PlanSwitch(SwitchAsked {
        at,
        shown,
        to,
        ticket,
    }))]
}

pub(super) fn on_planned(
    m: &mut Model,
    ticket: Ticket,
    result: Result<SwitchApproval, Cause>,
) -> Vec<Effect> {
    if !waiting_on(m, ticket, |p| matches!(p, Planning::Switch(_))) {
        return Vec::new();
    }
    m.overlay = Overlay::None;
    let approval = match result {
        Ok(approval) => approval,
        Err(e) => {
            m.failed(&e);
            return Vec::new();
        }
    };
    let windows = |go: &Switch| m.company(&go.name()).windows().cloned();
    let ask = match approval {
        SwitchApproval::Already(already) => {
            let unset = already
                .unset_model()
                .map_or_else(String::new, |model| format!(" · model {model} not set"));
            m.info(format!(
                "{} already uses {}{unset}",
                m.called(&already.name()),
                m.harnesses.label_of(already.harness())
            ));
            return Vec::new();
        }
        SwitchApproval::Free(go) => match windows(&go) {
            None => return begin(m, go),
            Some(windows) => SwitchAsk::Disconnects(go, windows),
        },
        SwitchApproval::Needs(would_switch) => {
            let windows = windows(would_switch.switch());
            SwitchAsk::Stops(would_switch, windows)
        }
    };
    m.overlay = Overlay::Confirm(Confirm::Switch(Box::new(ask)));
    Vec::new()
}

/// The picker is submitted with `⏎`, so a held one never answers what would
/// stop something.
pub(super) fn on_key(m: &mut Model, ask: Box<SwitchAsk>, key: KeyCode) -> Vec<Effect> {
    match (&*ask, key) {
        (_, KeyCode::Char('y')) | (SwitchAsk::Disconnects(..), KeyCode::Enter) => {
            begin(m, ask.go())
        }
        (SwitchAsk::Stops(..) | SwitchAsk::Disconnects(..), _) => {
            m.overlay = Overlay::Confirm(Confirm::Switch(ask));
            Vec::new()
        }
    }
}

fn begin(m: &mut Model, go: Switch) -> Vec<Effect> {
    let name = go.name();
    let label = m.harnesses.label_of(go.harness()).to_owned();
    let ticket = m.ticket();
    start_reached(m, &name, Starting::Asked(ticket));
    await_client(m, &name, ticket, Landing::Preview);
    m.follow = Some(Follow::Started {
        name: Some(name.clone()),
        ticket,
    });
    m.launching.push((ticket, name.clone()));
    m.info(format!("switching {} to {label}…", m.called(&name)));
    vec![Effect::Job(Job::Switch { go, ticket })]
}
