use std::collections::{BTreeMap, BTreeSet};
use std::time::SystemTime;

use crate::activity::{Activity, Current, InConversation, Talk, TranscriptRef};
use crate::names::{GivenTitle, SessionName};
use crate::ports::{Store, StoreError};
use crate::record::{AgentRecord, Launches};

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
        current: InConversation,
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
        let launches = match store.record(name)? {
            None => return Ok(Self::NotYet),
            Some(record) => record.launches().clone(),
        };
        match launches {
            Launches::Never => return Ok(Self::NotYet),
            Launches::Continuing { current, earlier } => {
                return Ok(Self::Last { current, earlier });
            }
            Launches::Unrecorded | Launches::Into(_) | Launches::ResumeLatest => {}
        }
        let mut activities = store.activities()?;
        let own = activities.remove(name);
        if let Some(current) = current(&launches, own.as_ref()) {
            let earlier = own.map(|own| own.earlier().clone()).unwrap_or_default();
            return Ok(Self::Last { current, earlier });
        }
        let mut others: BTreeSet<_> = activities
            .values()
            .flat_map(|other| other.transcript().into_iter().chain(other.earlier().keys()))
            .cloned()
            .collect();
        for other in store.recorded()? {
            let Ok(Some(record)) = store.record(&other) else {
                continue;
            };
            if let Launches::Into(at)
            | Launches::Continuing {
                current:
                    InConversation {
                        current: Current { at, .. },
                        ..
                    },
                ..
            } = record.launches()
            {
                others.insert(at.clone());
            }
            if let Some((_, Self::Last { current, .. })) = record.way_back() {
                others.insert(current.current.at);
            }
        }
        Ok(Self::Unrecorded { others })
    }

    /// Whether anything was said in it, or in one before it, since the agent was
    /// first launched with its harness. `has_turns` reads one. One that was
    /// spoken in before the user prompted the agent there was only found.
    pub(crate) fn was_used(&self, has_turns: impl Fn(&Self) -> bool) -> bool {
        let Self::Last { current, earlier } = self else {
            return false;
        };
        let left = |at: &TranscriptRef| Self::Last {
            current: Current {
                at: at.clone(),
                talk: Talk::Unspoken,
            }
            .into(),
            earlier: BTreeMap::new(),
        };
        current.prompt.is_some()
            || (current.current.talk == Talk::Unspoken && has_turns(self))
            || earlier.keys().any(|at| has_turns(&left(at)))
    }
}

/// The conversation an agent whose record says `launches` was last in, if
/// either says.
fn current(launches: &Launches, activity: Option<&Activity>) -> Option<InConversation> {
    let launched_into = match launches {
        Launches::Never | Launches::ResumeLatest => return None,
        Launches::Continuing { current, .. } => return Some(current.clone()),
        Launches::Unrecorded => None,
        Launches::Into(at) => Some(at.clone()),
    };
    let talk = Talk::Unspoken;
    activity
        .and_then(|activity| activity.current.clone())
        .or(launched_into.map(|at| Current { at, talk }.into()))
}

/// What its harness calls the conversation of `name`, whose own `record` is,
/// once that was read. An activity that can't be read costs the agent only that.
pub(crate) fn title(
    store: &dyn Store,
    name: &SessionName,
    record: &AgentRecord,
) -> Option<GivenTitle> {
    let activity = store.activity(name).ok().flatten();
    current(record.launches(), activity.as_ref())?.title
}

/// An agent other than `name` that was last in the conversation at `at` too.
/// One whose record can't be read is taken at its activity's word.
pub(crate) fn also_in(
    store: &dyn Store,
    name: &SessionName,
    at: &TranscriptRef,
) -> Result<Option<SessionName>, StoreError> {
    let activities = store.activities()?;
    Ok(store.recorded()?.into_iter().find(|other| {
        let launches = match store.record(other) {
            Ok(None) => Launches::Never,
            Ok(Some(record)) => record.launches().clone(),
            Err(_) => Launches::Unrecorded,
        };
        other != name
            && current(&launches, activities.get(other))
                .is_some_and(|theirs| theirs.current.at == *at)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_conversation_the_agent_left_counts_as_used_only_when_it_has_turns() {
        let earlier = TranscriptRef::new("/t/earlier");
        let own = OwnConversation::Last {
            current: Current {
                at: TranscriptRef::new("/t/cleared"),
                talk: Talk::Unspoken,
            }
            .into(),
            earlier: [(earlier.clone(), SystemTime::UNIX_EPOCH)].into(),
        };
        assert!(!own.was_used(|_| false));
        assert!(own.was_used(|read| {
            matches!(read, OwnConversation::Last { current, .. } if current.current.at == earlier)
        }));
    }
}
