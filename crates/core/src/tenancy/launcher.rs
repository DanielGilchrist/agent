//! Who launched a session, which can only be asked as whose it is.

use std::collections::HashSet;

use crate::model::{Hosting, Whose};
use crate::names::{NameLimit, SessionName};
use crate::paths::AgentWorktree;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Launcher(By);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum By {
    /// This app, which keeps a record of each it launches.
    ThisApp,
    Another,
}

impl Launcher {
    pub(super) fn of(name: &SessionName, recorded: &HashSet<SessionName>) -> Self {
        Self(if recorded.contains(name) {
            By::ThisApp
        } else {
            By::Another
        })
    }

    /// Whose a session is whose name no checkout has. One launched in the
    /// place of the agent worktree of its name is that worktree's, whoever
    /// launched it.
    pub(super) fn whose(
        self,
        name: &SessionName,
        own: Option<AgentWorktree>,
        limit: NameLimit,
    ) -> Whose {
        match (own, self.0) {
            (Some(own), _) => Whose::Worktree(Hosting::admit(limit, own)),
            (None, By::ThisApp) => Whose::Quick(limit.admit(name.clone())),
            (None, By::Another) => Whose::Foreign,
        }
    }
}
