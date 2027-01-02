//! Starting an agent with no repo, in a folder made for it.

use std::num::NonZeroUsize;

use super::launch::Launch;
use super::taken::Names;
use super::{Error, Installed, Result, Services, StartFailed, io_error, recorded, start};
use crate::model::{Hosting, Startable};
use crate::names::Prompt;
use crate::naming;
use crate::paths::{ClaimedFolder, OwnFolder};
use crate::ports::{Harness, HostError};
use crate::record::AgentRecord;
use crate::tenancy::OwnRecord;

/// Makes the folder of the first name for `task` that nothing has. Making it
/// is what settles whose the name is when two start at once.
fn claim(svc: Services<'_>, task: &Prompt) -> Result<ClaimedFolder> {
    let names = Names::look(svc)?;
    let mut nth = NonZeroUsize::MIN;
    loop {
        let name = naming::for_no_repo(task, nth, svc.host.name_limit())?;
        nth = nth.saturating_add(1);
        if names.take(svc, &name.session(), None)? {
            continue;
        }
        let path = svc.layout.own_folder(name.clone()).path().to_path_buf();
        let claimed = svc.layout.claim_folder(name);
        let context = format!("creating {}", path.display());
        if let Some(folder) = claimed.map_err(io_error(context))? {
            return Ok(folder);
        }
    }
}

fn record(
    svc: Services<'_>,
    folder: &OwnFolder,
    task: &Prompt,
    harness: &dyn Harness,
) -> Result<Startable> {
    let at = Hosting::admit(svc.host.name_limit(), folder.clone()).startable()?;
    let record = AgentRecord::with_no_repo(harness.id().clone(), task.clone());
    recorded::replace(svc, &at, &OwnRecord::Missing, record)?;
    Ok(at)
}

/// Makes an agent with no repo to do `task`, in a folder made for it, which is
/// sent the task when it is started. An error left no agent.
pub fn make_no_repo(svc: Services<'_>, task: &Prompt, harness: &dyn Harness) -> Result<Startable> {
    Installed::find(harness)?;
    let claimed = claim(svc, task)?;
    record(svc, claimed.folder(), task, harness).inspect_err(|_| {
        let path = claimed.folder().path().display().to_string();
        if let Err(left) = claimed.unclaim() {
            svc.store.note(&format!("deleting {path}: {left}"));
        }
    })
}

/// Makes an agent with no repo and starts it. One that fails to start stays,
/// and its task is sent when it is started again.
pub fn start_no_repo(svc: Services<'_>, task: &Prompt, harness: &dyn Harness) -> Result<Launch> {
    let at = make_no_repo(svc, task, harness)?;
    start(svc, &at, harness, None).map_err(|e| match e {
        // Another start has the agent, and sends its task.
        Error::Host(HostError::Live(_)) => e,
        e => StartFailed::keeping_its_task(at.name(), &e).into(),
    })
}
