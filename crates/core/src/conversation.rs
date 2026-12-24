use std::collections::{BTreeMap, BTreeSet};
use std::time::SystemTime;

use crate::activity::{Current, Talk, TranscriptRef};
use crate::names::SessionName;
use crate::ports::{Launches, Store, StoreError};

/// Which conversation is an agent's own. Several agents can work in one
/// folder, so a harness follows this and not what it finds there. Only `core`
/// can build one, from what the store has under a single name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnConversation {
    /// The agent has never been launched, so whatever is in its folder is
    /// someone else's.
    #[non_exhaustive]
    NotYet,
    /// The one it was last in, and when it left each of those before.
    #[non_exhaustive]
    Last {
        current: Current,
        earlier: BTreeMap<TranscriptRef, SystemTime>,
    },
    /// An older binary launched it, and nothing says into which. `others` are
    /// the conversations known to be other agents'.
    #[non_exhaustive]
    Unrecorded { others: BTreeSet<TranscriptRef> },
}

impl OwnConversation {
    /// The activity follows the agent from one conversation to the next, and
    /// the record has the one it was launched into should the activity be lost.
    pub(crate) fn of(store: &dyn Store, name: &SessionName) -> Result<Self, StoreError> {
        let launched_into = match store.record(name)?.map(|record| record.launches().clone()) {
            None | Some(Launches::Never) => return Ok(Self::NotYet),
            Some(Launches::Unrecorded) => None,
            Some(Launches::Into(at)) => Some(at),
        };
        let mut activities = store.activities()?;
        let (current, earlier) = activities
            .remove(name)
            .map(|own| (own.current.clone(), own.earlier().clone()))
            .unwrap_or_default();
        let talk = Talk::Unspoken;
        if let Some(current) = current.or(launched_into.map(|at| Current { at, talk })) {
            return Ok(Self::Last { current, earlier });
        }
        let mut others: BTreeSet<_> = activities
            .values()
            .flat_map(|other| other.transcript().into_iter().chain(other.earlier().keys()))
            .cloned()
            .collect();
        for other in store.recorded()? {
            if let Ok(Some(record)) = store.record(&other)
                && let Launches::Into(at) = record.launches()
            {
                others.insert(at.clone());
            }
        }
        Ok(Self::Unrecorded { others })
    }
}
