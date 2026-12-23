//! What the program is called, and what it calls itself.

use std::ffi::OsStr;
use std::path::Path;
use std::sync::OnceLock;

/// The program's own name, which it goes by unless it was installed under
/// another.
pub const APP: &str = "agent";

static NAME: OnceLock<String> = OnceLock::new();
static INSTALLED: OnceLock<String> = OnceLock::new();

/// Takes the command's name from the path it was run by, for [`name`] to
/// give, and from `file`, the program's own file with links followed, for
/// [`installed`]. The first call decides.
pub fn run_as(argv0: Option<&OsStr>, file: Option<&Path>) {
    if let Some(name) = argv0.and_then(named_by) {
        NAME.get_or_init(|| name.to_owned());
    }
    if let Some(name) = file.and_then(|file| named_by(file.as_os_str())) {
        INSTALLED.get_or_init(|| name.to_owned());
    }
}

/// What this install's directories and environment variables go by, so two
/// installs under different names share nothing. It is the file's name and
/// not a link's, because the processes a command leaves running are started
/// from the file and have to find the same state.
pub fn installed() -> &'static str {
    INSTALLED.get().map_or(APP, String::as_str)
}

/// The environment variable this install reads for `setting`, such as
/// `AGENT_WORKTREES` for `WORKTREES`.
pub fn variable(setting: &str) -> String {
    variable_of(installed(), setting)
}

fn variable_of(installed: &str, setting: &str) -> String {
    format!(
        "{}_{setting}",
        installed.to_ascii_uppercase().replace('-', "_")
    )
}

/// What the user types to run this, for anything they read: [`APP`] unless
/// it was installed under another name.
pub fn name() -> &'static str {
    NAME.get().map_or(APP, String::as_str)
}

/// The command a path names. One that a completion script couldn't define a
/// function for names none.
fn named_by(argv0: &OsStr) -> Option<&str> {
    let name = Path::new(argv0).file_name()?.to_str()?;
    let speakable = name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    speakable.then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_variable_goes_by_the_installed_name_in_a_form_a_shell_can_set() {
        assert_eq!(variable_of("agent", "WORKTREES"), "AGENT_WORKTREES");
        assert_eq!(variable_of("my-Agents", "SESSION"), "MY_AGENTS_SESSION");
    }

    #[test]
    fn a_command_is_called_what_its_file_is() {
        let named = |argv0: &str| named_by(OsStr::new(argv0)).map(str::to_owned);
        assert_eq!(named("/usr/local/bin/agent").as_deref(), Some("agent"));
        assert_eq!(named("my-agents").as_deref(), Some("my-agents"));
        for odd in [
            "",
            "/",
            "a b",
            "x;rm",
            "9lives",
            "-agent",
            "agent.old",
            "$(x)",
        ] {
            assert_eq!(named(odd), None, "{odd}");
        }
    }
}
