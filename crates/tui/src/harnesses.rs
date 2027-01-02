use agent_core::names::HarnessId;
use agent_core::ports::HarnessTag;

use crate::model::{Errand, NewAgent, Receipt, Ticket, match_rank};
use crate::typed::Choice;

/// Which registered harnesses are currently installed on this machine.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum DetectedHarnesses {
    #[default]
    Pending,
    None,
    One(HarnessId),
    Many {
        first: HarnessId,
        rest: Vec<HarnessId>,
    },
}

impl DetectedHarnesses {
    fn from_installed(ids: Vec<HarnessId>) -> Self {
        let mut iter = ids.into_iter();
        match iter.next() {
            None => Self::None,
            Some(first) => {
                let rest: Vec<HarnessId> = iter.collect();
                if rest.is_empty() {
                    Self::One(first)
                } else {
                    Self::Many { first, rest }
                }
            }
        }
    }

    fn installed(&self) -> Vec<&HarnessId> {
        match self {
            Self::Pending | Self::None => Vec::new(),
            Self::One(id) => vec![id],
            Self::Many { first, rest } => std::iter::once(first).chain(rest).collect(),
        }
    }

    fn has_picker(&self) -> bool {
        matches!(self, Self::Many { .. })
    }

    fn contains(&self, id: &HarnessId) -> bool {
        self.installed().contains(&id)
    }

    fn first(&self) -> Option<&HarnessId> {
        match self {
            Self::Pending | Self::None => None,
            Self::One(id) | Self::Many { first: id, .. } => Some(id),
        }
    }
}

/// Whether the configured default harness is currently installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefaultHarness {
    Installed,
    Missing,
}

/// Filtered harness rows and the highlighted row index, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessRows {
    pub rows: Vec<(HarnessId, String)>,
    pub at: Option<usize>,
}

impl HarnessRows {
    pub fn highlighted(&self) -> Option<&HarnessId> {
        self.at.and_then(|i| self.rows.get(i)).map(|(id, _)| id)
    }
}

/// Whether the new-agent form includes the harness field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessFields {
    Included,
    Omitted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Shown,
    Missing,
}

#[derive(Debug, Clone)]
pub struct Registered {
    pub id: HarnessId,
    pub label: String,
    pub tag: HarnessTag,
    pub icon: Icon,
}

impl Registered {
    pub fn named(id: HarnessId, label: String) -> Self {
        Self {
            tag: HarnessTag::from_id(&id),
            id,
            label,
            icon: Icon::Missing,
        }
    }
}

#[derive(Debug)]
pub struct Harnesses {
    default: HarnessId,
    registered: Vec<Registered>,
    detected: DetectedHarnesses,
    detecting: Option<Ticket>,
    saving: Option<Ticket>,
}

impl Harnesses {
    pub fn new(default: HarnessId, label: String) -> Self {
        Self {
            registered: vec![Registered::named(default.clone(), label)],
            default,
            detected: DetectedHarnesses::Pending,
            detecting: None,
            saving: None,
        }
    }

    pub fn register(&mut self, all: impl IntoIterator<Item = Registered>) {
        self.registered = all.into_iter().collect();
    }

    fn registered(&self, id: &HarnessId) -> Option<&Registered> {
        self.registered.iter().find(|harness| harness.id == *id)
    }

    pub fn detecting(&mut self, ticket: Ticket) {
        self.detecting = Some(ticket);
    }

    pub fn detected(&mut self, ticket: Ticket, installed: Vec<HarnessId>) -> Receipt {
        if self.detecting.take_if(|asked| *asked == ticket).is_none() {
            return Receipt::Stale;
        }
        self.detected = DetectedHarnesses::from_installed(installed);
        Receipt::Awaited
    }

    pub fn saving(&mut self, ticket: Ticket) {
        self.saving = Some(ticket);
    }

    /// `id` is the default the config has now, or none when saving it failed.
    pub fn saved(&mut self, ticket: Ticket, id: Option<HarnessId>) -> Receipt {
        if self.saving.take_if(|asked| *asked == ticket).is_none() {
            return Receipt::Stale;
        }
        if let Some(id) = id {
            self.default = id;
        }
        Receipt::Awaited
    }

    pub fn default_id(&self) -> &HarnessId {
        &self.default
    }

    pub fn default_label(&self) -> &str {
        self.label_of(&self.default)
    }

    pub fn label_of<'a>(&'a self, id: &'a HarnessId) -> &'a str {
        self.registered(id)
            .map_or_else(|| id.as_str(), |harness| harness.label.as_str())
    }

    pub fn tag(&self, id: &HarnessId) -> HarnessTag {
        self.registered(id)
            .map_or_else(|| HarnessTag::from_id(id), |harness| harness.tag)
    }

    pub fn has_icon(&self, id: &HarnessId) -> bool {
        self.registered(id)
            .is_some_and(|harness| harness.icon == Icon::Shown)
    }

    pub fn uses_icons(&self) -> bool {
        self.registered
            .iter()
            .any(|harness| harness.icon == Icon::Shown)
    }

    pub fn default_status(&self) -> DefaultHarness {
        match &self.detected {
            DetectedHarnesses::Pending => DefaultHarness::Installed,
            DetectedHarnesses::None => DefaultHarness::Missing,
            DetectedHarnesses::One(_) | DetectedHarnesses::Many { .. } => {
                if self.detected.contains(&self.default) {
                    DefaultHarness::Installed
                } else {
                    DefaultHarness::Missing
                }
            }
        }
    }

    /// Harnesses shown in pickers: detected installed ones once known, else
    /// all registered harnesses while detection is pending.
    pub fn selectable(&self) -> Vec<(HarnessId, String)> {
        match &self.detected {
            DetectedHarnesses::Pending => self
                .registered
                .iter()
                .map(|harness| (harness.id.clone(), harness.label.clone()))
                .collect(),
            DetectedHarnesses::None => Vec::new(),
            DetectedHarnesses::One(_) | DetectedHarnesses::Many { .. } => self
                .detected
                .installed()
                .into_iter()
                .map(|id| (id.clone(), self.label_of(id).to_owned()))
                .collect(),
        }
    }

    pub fn has_picker(&self) -> bool {
        match &self.detected {
            DetectedHarnesses::Pending => self.registered.len() > 1,
            other => other.has_picker(),
        }
    }

    pub fn fields(&self) -> HarnessFields {
        if self.has_picker() {
            HarnessFields::Included
        } else {
            HarnessFields::Omitted
        }
    }

    pub fn active_default(&self) -> Option<&HarnessId> {
        match &self.detected {
            DetectedHarnesses::Pending => Some(&self.default),
            DetectedHarnesses::None => None,
            DetectedHarnesses::One(_) | DetectedHarnesses::Many { .. } => {
                if self.detected.contains(&self.default) {
                    Some(&self.default)
                } else {
                    self.detected.first()
                }
            }
        }
    }

    /// The harness `form` will use for launch and name suggestions.
    pub fn of_form<'a>(&'a self, form: &'a NewAgent) -> &'a HarnessId {
        form.harness
            .chosen()
            .or_else(|| self.active_default())
            .unwrap_or(&self.default)
    }

    /// The harness the one-off composer will launch with, or `None` when no
    /// harness is installed.
    pub fn of_errand<'a>(&'a self, errand: &'a Errand) -> Option<&'a HarnessId> {
        if matches!(self.detected, DetectedHarnesses::None) {
            return None;
        }
        errand.harness().or_else(|| self.active_default())
    }

    pub fn rows(&self, field: &Choice<HarnessId>) -> HarnessRows {
        let query = field.text().trim().to_ascii_lowercase();
        let mut ranked: Vec<(u8, (HarnessId, String))> = self
            .selectable()
            .into_iter()
            .filter_map(|(id, label)| {
                if query.is_empty() {
                    return Some((0, (id, label)));
                }
                let matches = label.to_ascii_lowercase().contains(&query)
                    || id.as_str().to_ascii_lowercase().contains(&query);
                if !matches {
                    return None;
                }
                let rank = match_rank(&label, &query).min(match_rank(id.as_str(), &query));
                Some((rank, (id, label)))
            })
            .collect();
        ranked.sort_by_key(|(rank, _)| *rank);
        let rows: Vec<(HarnessId, String)> = ranked.into_iter().map(|(_, item)| item).collect();
        let at = if let Some(chosen) = field.chosen() {
            rows.iter().position(|(id, _)| id == chosen)
        } else if !query.is_empty() && !rows.is_empty() {
            Some(0)
        } else {
            self.active_default()
                .and_then(|def| rows.iter().position(|(id, _)| id == def))
                .or_else(|| (!rows.is_empty()).then_some(0))
        };
        HarnessRows { rows, at }
    }

    pub fn highlighted(&self, field: &Choice<HarnessId>) -> Option<HarnessId> {
        self.rows(field).highlighted().cloned()
    }

    #[cfg(test)]
    pub fn set_default(&mut self, id: HarnessId) {
        self.default = id;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_harness_is_picked_only_among_several_installed_ones() {
        let claude: HarnessId = "claude".parse().expect("id");
        let agy: HarnessId = "agy".parse().expect("id");
        let mut harnesses = Harnesses::new(claude.clone(), "claude".into());
        harnesses.register(vec![
            Registered::named(claude.clone(), "claude".into()),
            Registered::named(agy.clone(), "agy".into()),
        ]);
        let ticket = crate::fixtures::fleet(0).ticket();
        harnesses.detecting(ticket);
        assert_eq!(
            harnesses.detected(ticket, vec![claude.clone()]),
            Receipt::Awaited
        );
        assert!(!harnesses.has_picker());
        harnesses.detecting(ticket);
        let both = vec![claude.clone(), agy.clone()];
        assert_eq!(harnesses.detected(ticket, both), Receipt::Awaited);
        assert!(harnesses.has_picker());

        let mut field = Choice::default();
        assert_eq!(harnesses.rows(&field).rows.len(), 2);
        field.paste("a");
        assert_eq!(harnesses.highlighted(&field), Some(agy.clone()));
        field.paste("g");
        assert_eq!(harnesses.rows(&field).rows.len(), 1);
        field.paste("z");
        assert_eq!(harnesses.rows(&field).rows, []);
        assert_eq!(harnesses.highlighted(&field), None);
        field = Choice::of(agy.clone());
        assert_eq!(harnesses.highlighted(&field), Some(agy.clone()));
    }
}
