use agent_core::contents::plural;
use agent_core::model::EntryKind;
use agent_core::names::SessionName;
use agent_core::ops::{DeletedBranches, RemovalPlan};
use agent_core::paths::RepoRoot;
use crossterm::event::KeyCode;

use super::{Effect, Job, answered, waiting_on};
use crate::cause::Cause;
use crate::folders::stepped;
use crate::model::{Answer, BranchesAsk, Confirm, KILL_ONLY, Model, Overlay, Planning, Ticket};
use crate::worker::{BranchesListed, ListBranches};

pub(super) fn repo_of_main(m: &Model, name: &SessionName) -> Option<RepoRoot> {
    let (repo, entry) = m.snapshot()?.entry(name)?;
    let root = repo.key().root()?;
    matches!(entry.kind(), EntryKind::Main { .. }).then(|| root.clone())
}

pub(super) fn request(m: &mut Model) -> Option<Vec<Effect>> {
    if m.deleting.is_some() {
        m.overlay = Overlay::Deleting;
        return Some(Vec::new());
    }
    let repo = m.selected()?.0.key().root()?.clone();
    let ticket = m.ticket();
    m.overlay = Overlay::Planning {
        ticket,
        planning: Planning::Branches,
    };
    Some(list(repo, None, ticket))
}

pub(super) fn list(
    repo: RepoRoot,
    removal: Option<Box<RemovalPlan>>,
    ticket: Ticket,
) -> Vec<Effect> {
    vec![Effect::Job(Job::ListBranches(ListBranches {
        repo,
        removal,
        ticket,
    }))]
}

pub(super) fn on_listed(m: &mut Model, listed: BranchesListed) -> Vec<Effect> {
    let BranchesListed {
        ticket,
        removal,
        result,
    } = listed;
    let awaited = |p: &Planning| matches!(p, Planning::Removal(_) | Planning::Branches);
    if !waiting_on(m, ticket, awaited) {
        return Vec::new();
    }
    m.overlay = Overlay::None;
    let (choices, warning) = match result {
        Ok(listed) => (listed.choices, listed.warning.map(Cause::message)),
        Err(e) if removal.is_none() => {
            m.failed(&e);
            return Vec::new();
        }
        Err(e) => (None, Some(e)),
    };
    if let Some(e) = &warning {
        m.failed(e);
    }
    let removal = removal.map(|plan| (*plan).into());
    let confirm = match (removal, choices) {
        (removal, Some(branches)) => Confirm::Branches(Box::new(BranchesAsk {
            removal,
            branches,
            at: 0,
        })),
        (Some(removal), None) => Confirm::Remove(removal),
        (None, None) => Confirm::NoBranches,
    };
    m.overlay = Overlay::Confirm(confirm);
    Vec::new()
}

pub(super) fn on_key(m: &mut Model, mut ask: Box<BranchesAsk>, code: KeyCode) -> Vec<Effect> {
    let mut step = |by| {
        let to = stepped(Some(ask.at), by, ask.branches.rows().len());
        ask.at = to.unwrap_or(0);
    };
    match code {
        KeyCode::Down | KeyCode::Char('j') => step(1),
        KeyCode::Up | KeyCode::Char('k') => step(-1),
        KeyCode::Char(' ') => ask.branches.toggle(ask.at),
        KeyCode::Char('a') => ask.branches.toggle_all(),
        KeyCode::Char(key) if key == ask.go_key() => match ask.removal.take() {
            Some(removal) => {
                let go = Answer::Remove(removal.go());
                return answered(m, go, Some(ask.branches));
            }
            None => {
                if let Some(count) = ask.branches.selected() {
                    m.deleting = Some(count);
                    m.overlay = Overlay::Deleting;
                    return vec![Effect::Job(Job::DeleteBranches(ask.branches))];
                }
            }
        },
        KeyCode::Char(KILL_ONLY) => match ask.removal.take().map(|r| r.answer(KILL_ONLY)) {
            Some(Ok(answer)) => return answered(m, answer, None),
            Some(Err(removal)) => ask.removal = Some(removal),
            None => {}
        },
        _ => {}
    }
    m.overlay = Overlay::Confirm(Confirm::Branches(ask));
    Vec::new()
}

pub(super) fn report(m: &mut Model, deleted: &DeletedBranches) {
    m.deleting = None;
    if matches!(m.overlay, Overlay::Deleting) {
        m.overlay = Overlay::None;
    }
    let but = deleted.warnings.join(", ");
    match deleted.count.map(|n| plural(n, "branch", "branches")) {
        Some(gone) if but.is_empty() => m.info(format!("deleted {gone}")),
        Some(gone) => m.error(format!("deleted {gone}, but {but}")),
        None => m.error(but),
    }
}
