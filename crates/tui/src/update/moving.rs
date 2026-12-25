use agent_core::model::{Entry, EntryKind};
use agent_core::ops::{Error, MovePlan};
use crossterm::event::{KeyCode, KeyEvent};

use super::{Effect, Job, and_staying, edit, let_go_of, start_reached};
use crate::cause::Cause;
use crate::model::{Follow, Model, Overlay, Reach, Ticket};
use crate::moving::{MoveBox, Moving, Stage};
use crate::track::Starting;
use crate::worker::{Move, Moved};

/// `M`: asks where to move the selected agent, if it has no repo and none are
/// marked.
pub(super) fn open(m: &mut Model) {
    let Some(entry) = m.selected_entry().filter(|_| m.marks().is_none()) else {
        return;
    };
    let EntryKind::NoRepo { .. } = entry.kind() else {
        return;
    };
    let name = entry.name().clone();
    if m.removals.as_ref().is_some_and(|r| r.removing(&name)) {
        let called = m.called(&name);
        return m.info(format!("{called} is being removed"));
    }
    let refused = match m.reach(entry) {
        Reach::Own => Some(Cause::of(&Error::OwnSession(name.clone()))),
        Reach::Busy(underway) => return m.say_busy(&name, underway),
        Reach::Other { .. } => None,
    };
    m.overlay = Overlay::Move(Box::new(MoveBox::new(m, name, refused)));
}

pub(super) fn on_key(m: &mut Model, mut open: Box<MoveBox>, key: &KeyEvent) -> Vec<Effect> {
    let mut effects = Vec::new();
    match std::mem::replace(&mut open.stage, Stage::Typing { refused: None }) {
        Stage::Typing { refused } => {
            open.stage = Stage::Typing { refused };
            match key.code {
                KeyCode::Esc => return effects,
                KeyCode::Enter => {
                    if let Ok(to) = open.destination(m) {
                        let ticket = m.ticket();
                        effects.push(Effect::Job(Job::PlanMove {
                            name: open.name.clone(),
                            to: to.clone(),
                            ticket,
                        }));
                        open.stage = Stage::Checking { to, ticket };
                    }
                }
                _ => open.write(|text| edit(text, key, None)),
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
                let_go_of(m, &open.name);
                m.status = None;
                m.moves.add(Moving {
                    called: m.called(&open.name),
                    from: open.name,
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
