//! Changing the harness an agent runs, which stops it by a restart's rules.

use std::path::PathBuf;

use super::restart::{self, Down};
use super::{
    Asked, Error, Installed, Launch, OnExited, Patience, Restart, Result, Services, Stops,
    drop_seen, list_main, listable, occupant, open, settle,
};
use crate::conversation::OwnConversation;
use crate::handoff::{self, SwitchMode};
use crate::model::{Presence, Startable};
use crate::names::{ModelName, Prompt, SessionName};
use crate::paths::RepoRoot;
use crate::ports::{AgentRecord, ConversationHistory, Harness, HarnessId, Launches};
use crate::tenancy::{OwnRecord, ShownSessions};

/// What an agent is switched to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchTo {
    pub harness: HarnessId,
    pub model: Option<ModelName>,
    pub mode: SwitchMode,
}

/// What a plan came to: no switch, one nothing stands in the way of, or one
/// the user must see what it would stop to approve.
#[derive(Debug)]
pub enum SwitchApproval {
    Already(Already),
    Free(Switch),
    Needs(WouldSwitch),
}

/// An agent that runs the harness asked for, so it is only opened.
#[derive(Debug)]
pub struct Already {
    at: Startable,
    harness: HarnessId,
    model: Option<ModelName>,
}

impl Already {
    pub fn name(&self) -> SessionName {
        self.at.name()
    }

    pub fn harness(&self) -> &HarnessId {
        &self.harness
    }

    /// The model asked for, which it isn't given.
    pub fn unset_model(&self) -> Option<&ModelName> {
        self.model.as_ref()
    }

    /// Joins or starts it. Refused when it was given another harness since.
    pub fn open(self, svc: Services<'_>) -> Result<Launch> {
        let at = settle(svc, self.at)?;
        let record = OwnRecord::read(svc, at.at())?;
        if record.get().map(AgentRecord::harness) != Some(&self.harness) {
            return Err(Error::Changed(at.at().name()));
        }
        open(svc, &at, svc.harness(&self.harness)?)
    }
}

/// A switch that would stop something. Only this can be forced.
#[derive(Debug)]
pub struct WouldSwitch {
    go: Switch,
    stops: Stops,
}

impl WouldSwitch {
    pub fn switch(&self) -> &Switch {
        &self.go
    }

    pub fn stops(&self) -> &Stops {
        &self.stops
    }

    /// Go ahead despite what the user saw it would stop. Anything beyond
    /// that found when it runs still refuses it.
    pub fn force(self) -> Switch {
        self.go
    }
}

/// A switch the user has agreed to. Only a plan's [`SwitchApproval::Free`]
/// and [`WouldSwitch::force`] give one.
#[derive(Debug)]
pub struct Switch {
    to: SwitchTo,
    does: Does,
}

#[derive(Debug)]
enum Does {
    /// It has no session running, and no record or one of a harness that isn't
    /// known, so there is nothing to stop.
    Begin {
        at: Startable,
        runs: Option<HarnessId>,
        saw: ShownSessions,
    },
    /// What it runs is stopped.
    Replace(Restart),
}

impl Switch {
    pub fn name(&self) -> SessionName {
        match &self.does {
            Does::Begin { at, .. } => at.name(),
            Does::Replace(go) => go.name(),
        }
    }

    pub fn harness(&self) -> &HarnessId {
        &self.to.harness
    }
}

/// What switching the agent `at` would do. A switch is refused for the
/// caller's own session, and for a running one with no record or a harness
/// that isn't known, since what it would stop isn't either.
pub fn plan_switch(
    svc: Services<'_>,
    at: Startable,
    asked: Asked,
    to: SwitchTo,
) -> Result<SwitchApproval> {
    let target = svc.harness(&to.harness)?;
    let at = settle(svc, at)?.into_startable();
    let occupant = occupant(svc, &at.site())?;
    let live = occupant.presence() == Some(Presence::Live);
    let record = OwnRecord::read(svc, &at)?;
    let runs = record.get().map(AgentRecord::harness);
    if runs == Some(&to.harness) {
        return Ok(SwitchApproval::Already(Already {
            at,
            harness: to.harness,
            model: to.model,
        }));
    }
    Installed::find(target)?;
    let known = |record: &&AgentRecord| live || svc.harnesses.get(record.harness()).is_some();
    let Some(record) = record.get().filter(known) else {
        if live {
            return Err(Error::NoRecord(at.name()));
        }
        let saw = asked.saw(&at.name(), occupant.session())?;
        let runs = runs.cloned();
        let does = Does::Begin { at, runs, saw };
        return Ok(SwitchApproval::Free(Switch { to, does }));
    };
    let planned = restart::plan_stop(svc, at, record, asked, OnExited::Start)?;
    let approval = planned.elsewhere()?;
    let stops = approval.stops().cloned();
    let does = Does::Replace(approval.proceed());
    let go = Switch { to, does };
    Ok(match stops {
        None => SwitchApproval::Free(go),
        Some(stops) => SwitchApproval::Needs(WouldSwitch { go, stops }),
    })
}

/// [`plan_switch`] for the main checkout of `repo`, whichever session it has.
pub fn plan_repo_switch(
    svc: Services<'_>,
    repo: &RepoRoot,
    to: SwitchTo,
) -> Result<SwitchApproval> {
    let at = Startable::main(listable(svc, repo)?);
    plan_switch(svc, at, Asked::ByName, to)
}

/// Stops what the agent runs, gives its record the new harness and starts it.
pub fn switch(svc: Services<'_>, go: Switch) -> Result<Launch> {
    switch_within(svc, go, Patience::SETTLE)
}

/// [`switch`], waiting `patience` for each thing that settles on its own.
pub(super) fn switch_within(svc: Services<'_>, go: Switch, patience: Patience) -> Result<Launch> {
    let Switch { to, does } = go;
    let installed = Installed::find(svc.harness(&to.harness)?)?;
    let down = match does {
        Does::Begin { at, runs, saw } => Down::look(svc, at, runs.as_ref(), saw)?,
        Does::Replace(go) => go.stop(svc, patience)?,
    };
    let record = switched(svc, &down, to)?;
    down.replace(svc, record)?;
    let launch = down.start(svc, installed)?;
    list_main(svc, down.at())?;
    Ok(launch)
}

/// The record of the agent with another harness, and what that is told first.
fn switched(svc: Services<'_>, down: &Down, to: SwitchTo) -> Result<AgentRecord> {
    let SwitchTo {
        harness,
        model,
        mode,
    } = to;
    let Some(record) = down.record() else {
        let new = AgentRecord::new(harness, None);
        return Ok(new.resume_latest().with_model(model));
    };
    let mut record = record.clone();
    let at = down.at();
    let own = OwnConversation::of(svc.store, &at.name())?;
    drop_seen(svc, &mut record, at.cwd(), &own);
    if let Some(back) = record.switched_back(&harness) {
        return Ok(back.with_model(model));
    }
    let handed = match mode {
        SwitchMode::Transfer => record.handover().cloned().or_else(|| {
            let (old, own) = to_hand_over(svc, &record, own.clone())?;
            handed_off(svc, at, old, &own)
        }),
        SwitchMode::ResumeLatest => None,
    };
    Ok(record.switched(harness, handed, &own).with_model(model))
}

/// The conversation a transfer hands over for an agent that is in its `own`, and
/// the harness it had that with. `record` is without what its agent has seen. One
/// that did nothing since a switch hands over what it left, and one that was
/// never launched has none, whatever its harness would find.
pub(super) fn to_hand_over<'a>(
    svc: Services<'a>,
    record: &AgentRecord,
    own: OwnConversation,
) -> Option<(&'a dyn Harness, OwnConversation)> {
    let (harness, own) = match (record.way_back(), record.launches()) {
        (Some(left), _) => left,
        (None, Launches::Never | Launches::ResumeLatest) => return None,
        (None, Launches::Unrecorded | Launches::Into(_) | Launches::Continuing { .. }) => {
            (record.harness(), own)
        }
    };
    Some((svc.harnesses.get(harness)?, own))
}

/// The prompt that gives another harness the conversation the agent had with
/// `old`. One that can't be read is noted, and the switch goes on without it.
fn handed_off(
    svc: Services<'_>,
    at: &Startable,
    old: &dyn Harness,
    own: &OwnConversation,
) -> Option<Prompt> {
    let name = at.name();
    let history = old
        .conversation(at.cwd(), own)
        .inspect_err(|e| {
            svc.store.note(&format!(
                "{name}: couldn't read {} conversation for handoff: {e}",
                old.label()
            ));
        })
        .ok()
        .flatten()?;
    let saved_to = save_handoff(svc, &name, old.label(), &history);
    handoff::prompt(old.label(), &history, saved_to.as_deref(), at.has_repo())
}

fn save_handoff(
    svc: Services<'_>,
    name: &SessionName,
    from_label: &str,
    history: &ConversationHistory,
) -> Option<PathBuf> {
    let scratch = svc
        .store
        .scratch(name)
        .inspect_err(|e| {
            svc.store
                .note(&format!("{name}: no scratch directory for handoff: {e}"));
        })
        .ok()?;
    let path = scratch.join("handoff.md");
    let content = handoff::markdown(from_label, history);
    if let Err(e) = std::fs::write(&path, content) {
        svc.store
            .note(&format!("{name}: couldn't write handoff transcript: {e}"));
        return None;
    }
    Some(path)
}
