use agent_core::activity::{About, Common, ToolId};
use agent_core::transcript::{CallKind, Choice, Question, Target};
use serde_json::{Map, Value};

use crate::kit::text::{SNIPPET, SUMMARY, TARGET, clip};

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
    fn live_target(&self, args: Option<&Map<String, Value>>) -> Option<String> {
        text_arg(args, self.target_keys, SNIPPET)
    }

    /// The start of a call, or what it asks when that is all the tool does.
    pub(crate) fn called(&self, id: ToolId, args: Option<&Map<String, Value>>) -> Common {
        if self.does == Does::Ask {
            return Common::Asked {
                question: first_question(args).unwrap_or_else(|| "has a question".into()),
                about: About::Tool(id),
            };
        }
        Common::ToolStarted {
            id,
            target: self.live_target(args),
            tool: self.name(),
        }
    }
}

pub(crate) fn text_arg(
    args: Option<&Map<String, Value>>,
    keys: &[&str],
    max: usize,
) -> Option<String> {
    let args = args?;
    keys.iter()
        .filter_map(|key| args.get(*key).and_then(Value::as_str))
        .find(|text| !text.trim().is_empty())
        .map(|text| clip(text, max))
}

fn questions_of(args: Option<&Map<String, Value>>) -> &[Value] {
    args.and_then(|args| args.get("questions"))
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn first_question(args: Option<&Map<String, Value>>) -> Option<String> {
    text_arg(
        questions_of(args).first()?.as_object(),
        &["question", "prompt"],
        SUMMARY,
    )
}

/// `multi` is the argument that says several options can be picked.
pub(crate) fn parse_questions(args: Option<&Map<String, Value>>, multi: &str) -> Vec<Question> {
    let text = |value: &Value, key: &str| {
        let text = value.get(key).and_then(Value::as_str);
        text.unwrap_or_default().to_owned()
    };
    questions_of(args)
        .iter()
        .take(4)
        .filter_map(|item| {
            Some(Question {
                header: text(item, "header"),
                text: item.get("question")?.as_str()?.to_owned(),
                options: item
                    .get("options")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .take(8)
                    .filter_map(|option| {
                        let label = option.as_str().or_else(|| option.get("label")?.as_str())?;
                        Some(Choice {
                            label: label.to_owned(),
                            description: text(option, "description"),
                        })
                    })
                    .collect(),
                multi: item.get(multi).and_then(Value::as_bool) == Some(true),
            })
        })
        .collect()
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
