use super::{Error, LaunchMark, Result, Services, mark_launch};
use crate::model::Startable;
use crate::names::Prompt;
use crate::ports::{AgentRecord, HarnessId, PaneCommand, Replaced};
use crate::process::LaunchSpec;

/// An agent whose record is stored for the session [`create`](Self::create)
/// starts. It is the only source of the `agent exec` command, which reads the
/// record the moment its session is created and can't start without it.
#[must_use = "a stored record must be finished by creating its session"]
pub(super) struct Recorded<'a> {
    svc: Services<'a>,
    at: &'a Startable,
    stored: AgentRecord,
    without_this_start: AgentRecord,
}

impl<'a> Recorded<'a> {
    /// A second start that reads after this stored can still have its prompt
    /// launched by this one. Closing that needs a lock held across the create.
    pub(super) fn store(
        svc: Services<'a>,
        at: &'a Startable,
        before: Option<AgentRecord>,
        harness: &HarnessId,
        prompt: Option<Prompt>,
    ) -> Result<Self> {
        let expected = before.clone();
        let without_this_start = before.unwrap_or_else(|| AgentRecord::new(harness.clone(), None));
        let stored = without_this_start.clone().relaunched(prompt);
        match svc
            .store
            .replace_record(&at.name(), expected.as_ref(), &stored)?
        {
            Replaced::Done => Ok(Self {
                svc,
                at,
                stored,
                without_this_start,
            }),
            Replaced::Changed => Err(Error::ChangedWhileStarting(at.name())),
        }
    }

    /// `then` runs once the session exists, while the launch is still marked.
    /// The prompt stays when it fails, since the program may have read it.
    pub(super) fn create(self, then: impl FnOnce() -> Result<()>) -> Result<LaunchSpec> {
        match self.marked_session() {
            Ok((mark, spec)) => mark.settle(then().map(|()| spec)),
            Err(e) => {
                self.withdraw();
                Err(e)
            }
        }
    }

    fn marked_session(&self) -> Result<(LaunchMark<'a>, LaunchSpec)> {
        let mark = mark_launch(self.svc, &self.at.name())?;
        let pane = PaneCommand::new(
            self.svc.exe,
            vec!["exec".into(), self.at.name().to_string()],
            self.at.cwd(),
        );
        match self
            .svc
            .host
            .create(self.at.host_name(), &pane, self.svc.attachment)
        {
            Ok(spec) => Ok((mark, spec)),
            Err(e) => mark.settle(Err(e.into())),
        }
    }

    /// Takes back the prompt the user was told wasn't delivered, so a later
    /// start doesn't send it. The record stays, because a host that timed out
    /// may still come up and its `agent exec` needs one.
    fn withdraw(self) {
        let name = self.at.name();
        match self
            .svc
            .store
            .replace_record(&name, Some(&self.stored), &self.without_this_start)
        {
            Ok(Replaced::Done | Replaced::Changed) => {}
            Err(e) => self.svc.store.note(&format!(
                "{name}: the prompt of a failed start is still pending: {e}"
            )),
        }
    }
}
