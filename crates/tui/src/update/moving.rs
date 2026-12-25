use agent_core::model::{Entry, EntryKind};
use agent_core::ops::MovePlan;
use agent_core::predecessor::Predecessor;
use crossterm::event::{KeyCode, KeyEvent};

use super::{Effect, Job, and_staying, edit, let_go_of, start_reached};
use crate::cause::Cause;
use crate::folders::{Folders, Pressed, choosing};
use crate::model::{Follow, Model, NewAgent, Overlay, Reach, Ticket};
use crate::moving::{MoveBox, Moving, Stage, To};
use crate::track::Starting;
use crate::worker::{Move, Moved};

/// `M`: asks which repo the selected agent is to go on in, if it has none and
/// no agents are marked.
pub(super) fn open(m: &mut Model) {
    let Some(entry) = m.selected_entry().filter(|_| m.marks().is_none()) else {
        return;
    };
    let EntryKind::NoRepo { folder, about, .. } = entry.kind() else {
        return;
    };
    let from = Predecessor {
        folder: folder.at().clone(),
        title: about.typed.clone(),
    };
    let name = entry.name().clone();
    if m.removals.as_ref().is_some_and(|r| r.removing(&name)) {
        let called = m.called(&name);
        return m.info(format!("{called} is being removed"));
    }
    match m.reach(entry) {
        Reach::Busy(underway) => return m.say_busy(&name, underway),
        Reach::Own | Reach::Other { .. } => {}
    }
    m.overlay = Overlay::Move(Box::new(MoveBox::new(m, from)));
}

pub(super) fn on_key(m: &mut Model, mut open: Box<MoveBox>, key: &KeyEvent) -> Vec<Effect> {
    if let Stage::Typing { .. } = open.stage {
        let next = open.completable(m);
        let effects = match open.folders.press(key, open.text.as_str(), next) {
            Pressed::Passed => None,
            Pressed::Taken => Some(Vec::new()),
            Pressed::Wrote(text) => {
                open.replace(&text);
                Some(Vec::new())
            }
            Pressed::Asks(read) => Some(vec![Effect::ReadFolders(read)]),
        };
        if let Some(effects) = effects {
            m.overlay = Overlay::Move(open);
            return effects;
        }
    }
    let mut effects = Vec::new();
    match std::mem::replace(&mut open.stage, Stage::Typing { refused: None }) {
        Stage::Typing { refused } => {
            open.stage = Stage::Typing { refused };
            match key.code {
                KeyCode::Esc => return effects,
                KeyCode::Enter => {
                    let rows = open.rows(m);
                    let at = open.index(&rows);
                    match rows.into_iter().nth(at) {
                        Some(To::NewRepo(to)) if open.never_new(m).is_none() => {
                            let ticket = m.ticket();
                            effects.push(Effect::Job(Job::PlanMove {
                                name: open.from.name(),
                                to: to.clone(),
                                ticket,
                            }));
                            open.folders = Folders::default();
                            open.stage = Stage::Checking { to, ticket };
                        }
                        Some(To::Repo(repo)) => {
                            let now = m.clock.mono();
                            let form = NewAgent::continuing(open.from, repo, now, m.name_limit);
                            m.overlay = Overlay::New(Box::new(form));
                            return effects;
                        }
                        Some(To::NewRepo(_)) | None => {}
                    }
                }
                KeyCode::Tab => {
                    let rows = open.rows(m);
                    let row = rows.get(open.index(&rows));
                    if let Some(path) = row.and_then(|row| row.completion(m)) {
                        open.replace(&path);
                    }
                }
                _ => match choosing(key) {
                    Some(by) => open.step(m, by),
                    None => open.write(|text| edit(text, key, None)),
                },
            }
        }
        Stage::Checking { to, ticket } => {
            if key.code != KeyCode::Esc {
                open.stage = Stage::Checking { to, ticket };
            }
        }
        Stage::Planned(plan) => match key.code {
            KeyCode::Esc => {}
            KeyCode::Enter => {
                let ticket = m.ticket();
                let name = open.from.name();
                let_go_of(m, &name);
                m.status = None;
                m.moves.add(Moving {
                    called: m.called(&name),
                    from: name,
                    to: plan.session().clone(),
                    ticket,
                });
                return vec![Effect::Move(Move { plan, ticket })];
            }
            _ => open.stage = Stage::Planned(plan),
        },
    }
    m.overlay = Overlay::Move(open);
    effects
}

pub(super) fn on_planned(
    m: &mut Model,
    ticket: Ticket,
    result: Result<MovePlan, Cause>,
) -> Vec<Effect> {
    if let Overlay::Move(open) = &mut m.overlay
        && matches!(open.stage, Stage::Checking { ticket: t, .. } if t == ticket)
    {
        open.stage = match result {
            Ok(plan) => Stage::Planned(plan),
            Err(why) => Stage::Typing { refused: Some(why) },
        };
    }
    Vec::new()
}

pub(super) fn on_moved(m: &mut Model, ticket: Ticket, result: Result<Moved, Cause>) -> Vec<Effect> {
    let Some(moving) = m.moves.answer(ticket) else {
        return Vec::new();
    };
    m.follow
        .take_if(|f| matches!(f, Follow::Moved { ticket: t, .. } if *t == ticket));
    match result {
        Ok(moved) => {
            let to = crate::view::shown_path(moved.repo.path(), m.home.as_deref());
            let staying = and_staying(m, &moved.background);
            let said = format!("{} is now in {to}{staying}", moving.called);
            match moved.launch {
                Ok(()) => {
                    let starting = Starting::Moved {
                        ticket,
                        said: said.clone(),
                    };
                    start_reached(m, &moving.to, starting);
                    let notice = moved.notice.map(|notice| format!(" · {notice}"));
                    m.info(said + &notice.unwrap_or_default());
                }
                Err(why) => m.error(format!("{said}, but didn't start: {}", why.says(m))),
            }
        }
        Err(why) => m.error(why.of_agent(m, &moving.from, &moving.called)),
    }
    let selected = m.selected_entry().map(Entry::name);
    if selected.is_some_and(|name| [&moving.from, &moving.to].contains(&name)) {
        m.schedule_preview();
    }
    Vec::new()
}
