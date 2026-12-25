use agent_core::names::SessionName;
use agent_core::ops::{self, StartFailed};
use agent_core::ports::HostError;
use agent_core::sentence::Sentence;

use crate::model::{Mention, Model};

/// Why a request failed: the error and its sources, outermost first. The
/// model says it, since only it knows what an agent is called.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cause(Sentence);

impl Cause {
    pub fn of(e: &(dyn std::error::Error + 'static)) -> Self {
        let mut told = told(e);
        let mut source = e.source();
        while let Some(s) = source {
            let text = s.to_string();
            if !told.to_string().contains(&text) {
                told = told.then(&format!(": {text}"));
            }
            source = s.source();
        }
        Self(told)
    }

    pub fn message(text: String) -> Self {
        Self(text.into())
    }

    pub fn says(&self, m: &Model) -> String {
        m.sentence(&self.0)
    }

    pub fn first_line(&self, m: &Model) -> String {
        crate::log::first_printable_line(&self.says(m)).unwrap_or_default()
    }

    /// Its first line, after what `name` is `called` when it doesn't say
    /// whom it is about.
    pub fn of_agent(&self, m: &Model, name: &SessionName, called: &Mention) -> String {
        if self.0.agent() == Some(name) {
            let line = self.0.says(|_| called.to_string());
            crate::log::first_printable_line(&line).unwrap_or_default()
        } else {
            let line = self.first_line(m);
            format!("{called}: {line}")
        }
    }
}

fn told(e: &(dyn std::error::Error + 'static)) -> Sentence {
    if let Some(e) = e.downcast_ref::<ops::Error>() {
        e.told()
    } else if let Some(e) = e.downcast_ref::<HostError>() {
        e.told()
    } else if let Some(e) = e.downcast_ref::<StartFailed>() {
        e.told()
    } else {
        e.to_string().into()
    }
}
