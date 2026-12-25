//! Stopping an agent whose directory is about to go from where it is.

use super::background::{BackgroundFate, Halted, halt};
use super::{Error, Home, Patience, Result, Services};
use crate::model::{Presence, Running, ToStop};
use crate::tenancy::{Doomed, Holder, ShownHolder};

/// Whose the agent's name is now, refused when that or a session isn't
/// what was `shown`.
pub(super) fn holder_as_shown(
    svc: Services<'_>,
    home: &Home,
    shown: &ShownHolder,
) -> Result<Holder> {
    let holder = Holder::look(svc, home)?;
    if shown.covers(&holder.shown()) {
        Ok(holder)
    } else {
        Err(Error::Changed(home.name().session()))
    }
}

/// An agent about to be stopped, as it is now.
pub(super) struct Stopping<'a> {
    home: &'a Home,
    holder: Holder,
    running: Option<Running>,
}

impl<'a> Stopping<'a> {
    /// Refused when its sessions or who has its name aren't as was `shown`.
    pub(super) fn look(svc: Services<'_>, home: &'a Home, shown: &ShownHolder) -> Result<Self> {
        let holder = holder_as_shown(svc, home, shown)?;
        let running = match holder.to_stop(home, svc.own) {
            ToStop::Caller => return Err(Error::OwnSession(home.name().session())),
            ToStop::Kill(running) => Some(running),
            ToStop::Nothing => None,
        };
        Ok(Self {
            home,
            holder,
            running,
        })
    }

    pub(super) fn presence(&self) -> Presence {
        self.holder.presence()
    }

    /// Stops the agent, which can be started again, and its background
    /// session, which works in the same directory. Refused before either when
    /// the background one is more than was `shown`.
    pub(super) fn stop(
        self,
        svc: Services<'_>,
        shown: &BackgroundFate,
        patience: Patience,
    ) -> Result<StoppedAgent<'a>> {
        let name = self.home.name().session();
        let agent = self.holder.conversant(self.home);
        let halted = halt(svc, &name, agent, self.running.as_ref(), shown, patience)?;
        Ok(StoppedAgent {
            home: self.home,
            halted,
            left: self.holder.shown().killed(),
        })
    }
}

/// An agent that was stopped, so what is in its directory stays as it is.
pub(super) struct StoppedAgent<'a> {
    home: &'a Home,
    halted: Halted,
    left: ShownHolder,
}

impl StoppedAgent<'_> {
    pub(super) fn halted(&self) -> &Halted {
        &self.halted
    }

    pub(super) fn into_background(self) -> BackgroundFate {
        self.halted.into_background()
    }

    /// The name can have changed hands since the stop, or the session be
    /// running again and have written files. An exited session can't be
    /// started from here on. With none, one can be, and then keeps what is
    /// under its name but not its directory.
    pub(super) fn reserve<'s>(&self, svc: Services<'s>) -> Result<Doomed<'s>> {
        reserve(svc, self.home, holder_as_shown(svc, self.home, &self.left)?)
    }
}

/// Refused while the agent's own session is running.
pub(super) fn reserve<'s>(svc: Services<'s>, home: &Home, holder: Holder) -> Result<Doomed<'s>> {
    let stopped = holder.stopped(home);
    let stopped = stopped.ok_or_else(|| Error::Changed(home.name().session()))?;
    Ok(stopped.reserve(svc.host)?)
}
