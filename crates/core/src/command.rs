//! What the program is called, and what it calls itself.

use std::ffi::OsStr;
use std::path::Path;
use std::sync::OnceLock;

/// The program's own name, which its config, state and runtime directories
/// go by whatever the command is installed as, so every install of it shares
/// them.
pub const APP: &str = "agent";

static NAME: OnceLock<String> = OnceLock::new();

/// Takes the command's name from the path it was run by, for [`name`] to
/// give. The first call decides.
pub fn run_as(argv0: Option<&OsStr>) {
    if let Some(name) = argv0.and_then(named_by) {
        NAME.get_or_init(|| name.to_owned());
    }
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
