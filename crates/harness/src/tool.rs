use agent_core::transcript::{CallKind, Target};
use serde_json::{Map, Value};

use crate::SNIPPET;
use crate::shared::{TARGET, text_arg};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Does {
    Run,
    Read,
    Edit,
    Search,
    Fetch,
    Delegate,
    Ask,
    Other,
}

/// A tool parsed from the name its harness gives it, with the arguments that
/// harness names its target by, the most telling first.
#[derive(Debug)]
pub(crate) struct Tool<'n> {
    name: &'n str,
    does: Does,
    target_keys: &'static [&'static str],
}

impl<'n> Tool<'n> {
    pub(crate) fn new(name: &'n str, does: Does, target_keys: &'static [&'static str]) -> Self {
        Self {
            name,
            does,
            target_keys,
        }
    }

    pub(crate) fn name(&self) -> String {
        self.name.to_owned()
    }

    pub(crate) fn does(&self) -> Does {
        self.does
    }

    pub(crate) fn kind(&self) -> CallKind {
        match self.does {
            Does::Read | Does::Search | Does::Fetch => CallKind::Explore,
            Does::Edit => CallKind::Edit,
            Does::Delegate => CallKind::Delegate { spawned: None },
            Does::Ask => CallKind::Ask,
            Does::Run | Does::Other => CallKind::Other,
        }
    }

    pub(crate) fn target(&self, args: Option<&Map<String, Value>>) -> Target {
        let Some(text) = text_arg(args, self.target_keys, TARGET) else {
            return Target::None;
        };
        match self.does {
            Does::Run => Target::Command(text),
            Does::Read | Does::Edit => Target::Path {
                path: text,
                range: None,
            },
            Does::Search => Target::Query(text),
            Does::Fetch => Target::Url(text),
            Does::Delegate => Target::Task(text),
            Does::Ask | Does::Other => Target::Other(text),
        }
    }

    /// Cut to what a card shows, which is shorter than what a log does.
    pub(crate) fn live_target(&self, args: Option<&Map<String, Value>>) -> Option<String> {
        text_arg(args, self.target_keys, SNIPPET)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_blank_argument_gives_way_to_the_next_one_that_says_something() {
        let tool = Tool::new("browse", Does::Other, &["command", "path"]);
        let args = json!({"command": " ", "path": "src"});
        assert_eq!(tool.live_target(args.as_object()), Some("src".into()));
        assert_eq!(tool.target(args.as_object()), Target::Other("src".into()));
        let blank = json!({"command": "", "path": ""});
        assert_eq!(tool.target(blank.as_object()), Target::None);
    }
}
