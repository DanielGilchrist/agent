use super::{Delivery, Error, Result, Services, Settled, drop_seen, is_live, mark_launch};
use crate::conversation::OwnConversation;
use crate::model::Startable;
use crate::names::{Prompt, SessionName};
use crate::ports::{Harness, HostError, Replaced, StoreError};
use crate::record::AgentRecord;
use crate::sessions::{PaneCommand, Word};
use crate::tenancy::OwnRecord;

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
    /// Refuses a live session before anything is written, since the record and
    /// the activity are its agent's.
    ///
    /// A second start that reads after this stored can still have its prompt
    /// launched by this one. Closing that needs a lock held across the create.
    pub(super) fn store(
        svc: Services<'a>,
        at: &'a Settled,
        harness: &dyn Harness,
        prompt: Option<Prompt>,
    ) -> Result<Self> {
        let at = at.at();
        if is_live(svc, &at.name())? {
            return Err(HostError::Live(at.name()).into());
        }
        let before = OwnRecord::read(svc, at)?;
        let mut without_this_start = before
            .get()
            .cloned()
            .unwrap_or_else(|| AgentRecord::new(harness.id().clone(), None));
        let own = OwnConversation::of(svc.store, &at.name())?;
        drop_seen(svc, &mut without_this_start, at.cwd(), &own);
        let opened = without_this_start.clone().relaunched(prompt);
        let stored = replace(svc, at, &before, opened)?;
        let without_this_start = stored.clone().with_pending_of(&without_this_start);
        Ok(Self {
            svc,
            at,
            stored,
            without_this_start,
        })
    }

    pub(super) fn delivery(&self) -> Delivery {
        match self.stored.pending() {
            Some(pending) if pending.has_a_task() => Delivery::AtLaunch,
            Some(_) | None => Delivery::None,
        }
    }

    pub(super) fn create(self) -> Result<Word> {
        self.marked_session().inspect_err(|_| self.withdraw())
    }

    /// The launch is only marked while the session is created. From then on
    /// its `agent exec` says how it goes. A session that is live anyway is the
    /// one the record speaks of, so the record isn't ended.
    fn marked_session(&self) -> Result<Word> {
        let mark = mark_launch(self.svc, &self.at.name())?;
        let pane = PaneCommand::new(
            self.svc.exe,
            vec!["exec".into(), self.at.name().to_string()],
            self.at.cwd(),
        );
        match self.svc.host.create(self.at.host_name(), &pane) {
            Err(live @ HostError::Live(_)) => Err(live.into()),
            created => mark.settle(created.map_err(Error::from)),
        }
    }

    /// Takes back the prompt the user was told wasn't delivered, so a later
    /// start doesn't send it. The record stays, because a host that timed out
    /// may still come up and its `agent exec` needs one.
    fn withdraw(&self) {
        let name = self.at.name();
        if let Err(e) = self.take_prompt_back(&name) {
            self.svc.store.note(&format!(
                "{name}: the prompt of a failed start is still pending: {e}"
            ));
        }
    }

    /// Its `agent exec` may have rewritten the record since, keeping the
    /// prompt. A record with another pending prompt is left alone.
    fn take_prompt_back(&self, name: &SessionName) -> Result<(), StoreError> {
        let mut read = self.stored.clone();
        let mut record = self.without_this_start.clone();
        loop {
            match self.svc.store.replace_record(name, Some(&read), &record)? {
                Replaced::Done => return Ok(()),
                Replaced::Changed => {}
            }
            let Some(theirs) = self.svc.store.record(name)? else {
                return Ok(());
            };
            if theirs.pending() != self.stored.pending() {
                return Ok(());
            }
            record = theirs.clone().with_pending_of(&self.without_this_start);
            read = theirs;
        }
    }
}

/// Stores `record` for the agent `at`, which works there, unless another start
/// replaced the one it read `before`. Returns it as it is stored.
pub(super) fn replace(
    svc: Services<'_>,
    at: &Startable,
    before: &OwnRecord,
    record: AgentRecord,
) -> Result<AgentRecord> {
    let name = at.name();
    let record = record.at_home(at.cwd());
    match svc.store.replace_record(&name, before.stored(), &record)? {
        Replaced::Done => Ok(record),
        Replaced::Changed => Err(Error::ChangedWhileStarting(name)),
    }
}
