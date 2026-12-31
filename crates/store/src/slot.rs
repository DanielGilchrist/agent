use std::path::{Path, PathBuf};

use agent_core::names::SessionName;
use agent_core::ports::{OtherCase, StoreError};

/// Where something is kept under a name. On a disk that ignores case what is
/// there can be of another spelling of the name.
pub(crate) struct Slot {
    path: PathBuf,
    name: SessionName,
    suffix: &'static str,
}

impl Slot {
    pub(crate) fn new(dir: &Path, name: &SessionName, suffix: &'static str) -> Self {
        Self {
            path: dir.join(format!("{name}{suffix}")),
            name: name.clone(),
            suffix,
        }
    }

    /// [`StoreError::OtherCase`] when what is there is of another spelling.
    /// Changing anything there takes the store lock, held since before this.
    pub(crate) fn path(&self) -> Result<&Path, StoreError> {
        match self.other_case() {
            Some(other) => Err(OtherCase::Agent(other).into()),
            None => Ok(&self.path),
        }
    }

    /// None for a link, since what it leads to says nothing of the name.
    pub(crate) fn other_case(&self) -> Option<SessionName> {
        if self.path.is_symlink() {
            return None;
        }
        let real = self.path.canonicalize().ok()?;
        let spelled = real.file_name()?.to_str()?.strip_suffix(self.suffix)?;
        let there: SessionName = spelled.parse().ok()?;
        there.is_other_case_of(&self.name).then_some(there)
    }
}
