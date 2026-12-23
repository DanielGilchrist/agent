use agent_session::testing::{WAIT, obtained};
use portable_pty::{Child, ExitStatus};

/// How `child` ended, or a panic when it doesn't.
pub fn exit_of(child: &mut dyn Child) -> ExitStatus {
    obtained(WAIT, || child.try_wait().expect("polls")).expect("the program didn't end")
}
