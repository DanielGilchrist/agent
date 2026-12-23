//! Which build this is, from what CI and `install.sh` set when compiling.

use std::fmt;

/// The builds that are published to download.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    Stable,
    Nightly,
}

impl fmt::Display for Channel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Stable => "stable",
            Self::Nightly => "nightly",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Build {
    Stable {
        version: &'static str,
    },
    Nightly {
        commit: &'static str,
        date: &'static str,
    },
    /// Compiled from a checkout, from a commit when `install.sh` did it.
    Dev {
        commit: Option<&'static str>,
    },
}

impl Build {
    pub const fn this() -> Self {
        match (
            option_env!("AGENT_BUILD_STABLE"),
            option_env!("AGENT_BUILD_NIGHTLY"),
            option_env!("AGENT_BUILD_COMMIT"),
        ) {
            (Some(_), None, _) => Self::Stable {
                version: env!("CARGO_PKG_VERSION"),
            },
            (None, Some(date), Some(commit)) => Self::Nightly { commit, date },
            (None, None, commit) => Self::Dev { commit },
            _ => panic!("a build is stable, or nightly with a commit, or neither"),
        }
    }

    pub fn channel(self) -> Option<Channel> {
        match self {
            Self::Stable { .. } => Some(Channel::Stable),
            Self::Nightly { .. } => Some(Channel::Nightly),
            Self::Dev { .. } => None,
        }
    }
}

/// The build compiled in, checked while compiling.
pub const THIS: Build = Build::this();

impl fmt::Display for Build {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stable { version } => f.write_str(version),
            Self::Nightly { commit, date } => write!(f, "nightly ({commit} {date})"),
            Self::Dev {
                commit: Some(commit),
            } => write!(f, "dev ({commit})"),
            Self::Dev { commit: None } => f.write_str("dev"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_build_says_what_it_is_and_follows_its_own_channel() {
        let stable = Build::Stable { version: "0.2.0" };
        let nightly = Build::Nightly {
            commit: "337f5dd",
            date: "2026-12-23",
        };
        let dev = Build::Dev {
            commit: Some("337f5dd+changes"),
        };
        assert_eq!(stable.to_string(), "0.2.0");
        assert_eq!(nightly.to_string(), "nightly (337f5dd 2026-12-23)");
        assert_eq!(dev.to_string(), "dev (337f5dd+changes)");
        assert_eq!(Build::Dev { commit: None }.to_string(), "dev");
        assert_eq!(stable.channel(), Some(Channel::Stable));
        assert_eq!(nightly.channel(), Some(Channel::Nightly));
        assert_eq!(dev.channel(), None);
    }
}
