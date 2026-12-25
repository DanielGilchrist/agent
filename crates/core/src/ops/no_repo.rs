//! Starting an agent with no repo, in a folder made for it.

use std::collections::BTreeSet;
use std::num::NonZeroUsize;

use super::launch::Launch;
use super::{Error, Installed, Result, Services, StartFailed, io_error, recorded, start};
use crate::discover::Warning;
use crate::model::{Hosting, Startable};
use crate::names::{Prompt, SessionName};
use crate::naming;
use crate::paths::{ClaimedFolder, OwnFolder, RepoRoot};
use crate::ports::{AgentRecord, Harness, HostError};
use crate::tenancy::{SessionListing, Site, Sites};

/// Every name something goes by, in lower case, since the store's files and
/// the folders can be on a disk that ignores it. A repo that was listed at
/// `free` and is gone from there has none.
fn taken(svc: Services<'_>, free: Option<&RepoRoot>) -> Result<BTreeSet<String>> {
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
        .chain(
            sites
                .listed
                .iter()
                .filter(|repo| Some(*repo) != free)
                .map(|repo| repo.name().into_owned()),
        )
        .map(|name| name.to_ascii_lowercase())
        .collect())
}

/// Whether anything goes by `name`, or has kept something under it. `free` is
/// as for [`taken`].
pub(super) fn is_taken(
    svc: Services<'_>,
    name: &SessionName,
    free: Option<&RepoRoot>,
) -> Result<bool> {
    Ok(svc.store.existing_scratch(name)?.is_some()
        || taken(svc, free)?.contains(&name.as_str().to_ascii_lowercase()))
}

/// Makes the folder of the first name for `task` that nothing has. Making it
/// is what settles whose the name is when two start at once.
fn claim(svc: Services<'_>, task: &Prompt) -> Result<ClaimedFolder> {
    let taken = taken(svc, None)?;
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
