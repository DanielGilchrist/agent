use agent_core::model::Startable;
use agent_core::names::Prompt;

use super::{Effect, Refusal, admit, reach_of, start_at, unsendable};
use crate::cause::Cause;
use crate::model::{Enter, Errand, Follow, Model, Overlay, Recipient, Ticket};
use crate::worker::Making;

/// `⏎` in the box `N` opens, which stays until the agent is made.
pub(super) fn start(m: &mut Model) -> Vec<Effect> {
    m.overlay = Overlay::Talk(Recipient::NoRepo);
    let Errand::Editing { text, .. } = &mut m.errand else {
        return Vec::new();
    };
    let task = match text.as_str().parse::<Prompt>() {
        Ok(task) => task,
        Err(why) => {
            m.info(unsendable(why));
            return Vec::new();
        }
    };
    let text = std::mem::take(text);
    let ticket = m.ticket();
    m.errand = Errand::Starting { text, ticket };
    vec![Effect::Make(Making {
        task,
        harness: m.harness.clone(),
        ticket,
    })]
}

pub(super) fn on_made(
    m: &mut Model,
    ticket: Ticket,
    result: Result<Startable, Cause>,
) -> Vec<Effect> {
    let text = match &mut m.errand {
        Errand::Starting { text, ticket: t } if *t == ticket => std::mem::take(text),
        Errand::Starting { .. } | Errand::Editing { .. } => return Vec::new(),
    };
    let backgrounded = m
        .follow
        .take_if(|f| matches!(f, Follow::Started { ticket: t, .. } if *t == ticket))
        .is_some();
    let open = matches!(&m.overlay, Overlay::Talk(Recipient::NoRepo));
    match result {
        Ok(at) => {
            m.errand = Errand::default();
            if open {
                m.overlay = Overlay::None;
            }
            let name = at.name();
            if open || backgrounded {
                m.follow_started(Some(name.clone()), ticket);
            }
            let enter = reach_of(m, &name).and_then(|reach| admit(m, &name, reach));
            if !matches!(enter, Ok(Enter::Start(_)) | Err(Refusal::Gone)) {
                return Vec::new();
            }
            let ticket = m.ticket();
            start_at(m, &name, at, ticket, "starting")
        }
        Err(why) => {
            if !open {
                m.error(format!("not started, N to edit: {}", why.says(m)));
            }
            m.errand = Errand::Editing {
                text,
                failed: Some(why),
            };
            Vec::new()
        }
    }
}
