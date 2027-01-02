//! Continuing an agent with no repo in a repo the user has. Nothing of it is
//! changed.

use super::{Error, Result, Services, moving};
use crate::conversation::OwnConversation;
use crate::names::Title;
use crate::predecessor::{Inheritance, Predecessor};
use crate::record::AgentRecord;

/// What there is of `from` now. Refused when nothing is left, or when what was
/// typed to start it, by its record, isn't what `from` has, which a record that
/// went or was replaced changes.
pub(super) fn inheritance(svc: Services<'_>, from: &Predecessor) -> Result<Inheritance> {
    let name = from.name();
    moving::unmoved(svc, &name)?;
    let record = svc.store.record(&name)?;
    let task = record.as_ref().and_then(AgentRecord::task);
    if from.title != task.and_then(Title::of) {
        return Err(Error::Changed(name));
    }
    let folder = Some(from.folder.path()).filter(|path| path.is_dir());
    let conversation = match OwnConversation::of(svc.store, &name)? {
        OwnConversation::Last { current, .. } => Some(current.current.at.path().to_path_buf()),
        OwnConversation::NotYet | OwnConversation::Unrecorded { .. } => None,
    };
    let left: Vec<_> = [
        folder.map(|path| ("folder", path.to_path_buf())),
        svc.store
            .existing_scratch(&name)?
            .map(|path| ("scratch directory", path)),
        conversation
            .filter(|path| path.is_file())
            .map(|path| ("conversation", path)),
    ]
    .into_iter()
    .flatten()
    .collect();
    Inheritance::of(task, &left).ok_or(Error::NotFound(name))
}
