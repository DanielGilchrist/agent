use agent_core::discover::Searched;

/// What is under each entry of `[repos] dirs`, for the pickers to offer beyond
/// the snapshot.
#[derive(Debug, Default)]
pub struct Catalogue {
    read: Option<Vec<Searched>>,
    warnings: Vec<String>,
}

impl Catalogue {
    /// Gives the warnings when they aren't those of the last read.
    pub fn replace(&mut self, read: Vec<Searched>, warnings: Vec<String>) -> Option<&[String]> {
        self.read = Some(read);
        let told = warnings == self.warnings;
        self.warnings = warnings;
        (!told && !self.warnings.is_empty()).then_some(&self.warnings)
    }

    /// None before the first read.
    pub fn read(&self) -> Option<&[Searched]> {
        self.read.as_deref()
    }

    pub fn searched(&self) -> &[Searched] {
        self.read().unwrap_or_default()
    }
}
