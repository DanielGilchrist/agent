//! Starting an agent with no repo, in a folder made for it.

use std::collections::BTreeSet;
use std::num::NonZeroUsize;

use super::launch::Launch;
use super::{Error, Installed, Result, Services, StartFailed, io_error, recorded, start_found};
use crate::discover::Warning;
use crate::model::{Hosting, Startable};
use crate::names::Prompt;
use crate::naming;
use crate::paths::{ClaimedFolder, OwnFolder};
use crate::ports::{AgentRecord, Harness, HostError};
use crate::tenancy::{SessionListing, Site, Sites};

/// Every name something goes by, in lower case, since the store's files and
/// the folders can be on a disk that ignores it.
fn taken(svc: Services<'_>) -> Result<BTreeSet<String>> {
    let sessions = svc.host.sessions()?;
    let sites = Sites::look(svc, &SessionListing::seen(&sessions, svc.layout))?;
    for warning in sites.warnings {
        if let Warning::Scan { root, error } = warning {
            return Err(io_error(format!("scanning {}", root.display()))(error));
        }
    }
    let kept = [svc.store.recorded()?, svc.store.pinned()?].concat();
    Ok(sessions
        .into_iter()
        .map(|session| session.name)
        .chain(kept)
        .chain(svc.store.activities()?.into_keys())
        .chain(sites.found.iter().map(Site::name))
        .map(String::from)
        .chain(sites.listed.iter().map(|repo| repo.name().into_owned()))
        .map(|name| name.to_ascii_lowercase())
        .collect())
}

/// Makes the folder of the first name for `task` that nothing has. Making it
/// is what settles whose the name is when two start at once.
fn claim(svc: Services<'_>, task: &Prompt) -> Result<ClaimedFolder> {
    let taken = taken(svc)?;
    let mut nth = NonZeroUsize::MIN;
    loop {
        let name = naming::for_no_repo(task, nth, svc.host.name_limit())?;
        nth = nth.saturating_add(1);
        let kept = svc.store.existing_scratch(&name.session())?;
        if kept.is_some() || taken.contains(&name.as_str().to_ascii_lowercase()) {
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
    recorded::replace(svc, &at.name(), None, &record)?;
    Ok(at)
}

/// Starts an agent with no repo to do `task`, in a folder made for it. One
/// that fails once its record is stored stays, and its task is sent when it is
/// started again.
pub fn start_no_repo(svc: Services<'_>, task: &Prompt, harness: &dyn Harness) -> Result<Launch> {
    let installed = Installed::find(harness)?;
    let claimed = claim(svc, task)?;
    let at = match record(svc, claimed.folder(), task, harness) {
        Ok(at) => at,
        Err(e) => {
            let path = claimed.folder().path().display().to_string();
            if let Err(left) = claimed.unclaim() {
                svc.store.note(&format!("deleting {path}: {left}"));
            }
            return Err(e);
        }
    };
    start_found(svc, &at, installed, None).map_err(|e| match e {
        // Another start has the agent, and sends its task.
        Error::Host(HostError::Live(_)) => e,
        e => StartFailed::keeping_its_task(at.name(), &e).into(),
    })
}
