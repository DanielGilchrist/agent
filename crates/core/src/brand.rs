//! The `[brand]` table: what the program calls itself and its agents, and
//! the symbol each state is drawn with.
//!
//! ```toml
//! [brand]
//! title = "Mission Control"
//! agent = ["minion", "minions"]
//! symbols = { asking = "?", done = "*" }
//! ```
//!
//! Only what the user reads changes. Commands, config keys, environment
//! variables and directories keep their names.

use std::borrow::Cow;
use std::sync::{LazyLock, OnceLock};

use serde::Deserialize;
use unicode_width::UnicodeWidthStr;

use crate::{command, visible};

static BRAND: OnceLock<Brand> = OnceLock::new();
static UNBRANDED: LazyLock<Brand> = LazyLock::new(Brand::default);

/// Takes the brand everything the user reads goes by. The first call
/// decides.
pub fn use_brand(brand: Brand) {
    BRAND.get_or_init(|| brand);
}

pub fn brand() -> &'static Brand {
    BRAND.get().unwrap_or(&UNBRANDED)
}

/// `text` with the user's word for an agent. For the program's own words
/// only: a name or a message that says "agent" has to stay as it is.
pub fn says(text: &str) -> Cow<'_, str> {
    brand().agent.says(text)
}

/// The symbol for `state`.
pub fn symbol(state: Symbol) -> &'static str {
    brand().symbols.of(state)
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Brand {
    title: Option<Words>,
    agent: Noun,
    symbols: Symbols,
}

impl Brand {
    /// What the terminal's title says: the name it was installed under
    /// unless the config has one.
    pub fn title(&self) -> &str {
        match &self.title {
            Some(title) => &title.0,
            None => command::name(),
        }
    }

    pub fn agent(&self) -> &Noun {
        &self.agent
    }
}

/// Text that takes up room on one line and nothing else.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Words(String);

impl Words {
    const MAX_WIDTH: usize = 32;

    fn parse(raw: &str) -> Option<Self> {
        let text = raw.trim();
        let fits = (1..=Self::MAX_WIDTH).contains(&text.width());
        (fits
            && !text
                .chars()
                .any(|c| c.is_control() || visible::is_hidden(c)))
        .then(|| Self(text.to_owned()))
    }
}

/// What one agent and several are called.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Noun {
    one: String,
    many: String,
}

impl Default for Noun {
    fn default() -> Self {
        Self {
            one: "agent".into(),
            many: "agents".into(),
        }
    }
}

impl Noun {
    const MAX_WIDTH: usize = 16;

    fn parse([one, many]: &[String; 2]) -> Option<Self> {
        let word = |raw: &str| {
            let text = raw.trim();
            let spoken = text.starts_with(char::is_alphabetic)
                && text
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '-' || c == ' ');
            (spoken && text.width() <= Self::MAX_WIDTH).then(|| text.to_owned())
        };
        Some(Self {
            one: word(one)?,
            many: word(many)?,
        })
    }

    pub fn one(&self) -> &str {
        &self.one
    }

    /// Commands in backticks are left as they are typed.
    fn says<'a>(&self, text: &'a str) -> Cow<'a, str> {
        if *self == Self::default() {
            return Cow::Borrowed(text);
        }
        let mut out = String::with_capacity(text.len());
        for (at, part) in text.split('`').enumerate() {
            if at > 0 {
                out.push('`');
            }
            if at % 2 == 0 {
                self.say_into(&mut out, part);
            } else {
                out.push_str(part);
            }
        }
        Cow::Owned(out)
    }

    fn say_into(&self, out: &mut String, text: &str) {
        let is_word = |c: char| c.is_alphanumeric() || c == '-' || c == '_';
        let mut rest = text;
        while let Some(start) = rest.find(is_word) {
            let (before, from) = rest.split_at(start);
            let (word, after) = from.split_at(from.find(|c| !is_word(c)).unwrap_or(from.len()));
            out.push_str(before);
            match self.instead_of(word) {
                Some(own) => {
                    self.agree(out);
                    out.push_str(&own);
                }
                None => out.push_str(word),
            }
            rest = after;
        }
        out.push_str(rest);
    }

    fn instead_of(&self, word: &str) -> Option<String> {
        match word {
            "agent" => Some(self.one.clone()),
            "agents" => Some(self.many.clone()),
            "Agent" => Some(capitalised(&self.one)),
            "Agents" => Some(capitalised(&self.many)),
            "AGENT" => Some(self.one.to_uppercase()),
            _ => None,
        }
    }

    /// Turns the "an" that `out` ends in to "a" when the word needs it.
    fn agree(&self, out: &mut String) {
        let sounds_like_a_vowel = self
            .one
            .to_lowercase()
            .starts_with(|c| "aeiouáàâäéèêëíìîïóòôöúùûü".contains(c));
        let article = ["an ", "An "].iter().any(|an| {
            out.strip_suffix(an)
                .is_some_and(|before| !before.ends_with(char::is_alphanumeric))
        });
        if article && !sounds_like_a_vowel {
            out.truncate(out.len() - "n ".len());
            out.push(' ');
        }
    }
}

pub fn capitalised(word: &str) -> String {
    let mut chars = word.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// A state of an agent that has a symbol of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Symbol {
    Asking,
    Failed,
    Done,
    Interrupted,
    Idle,
    Exited,
}

/// One cell wide, which the lists are laid out around.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Cell(Cow<'static, str>);

impl Cell {
    fn parse(raw: &str) -> Option<Self> {
        let one_cell = raw.width() == 1 && raw.chars().count() == 1 && raw != " ";
        one_cell.then(|| Self(Cow::Owned(raw.to_owned())))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Symbols {
    asking: Cell,
    failed: Cell,
    done: Cell,
    interrupted: Cell,
    idle: Cell,
    exited: Cell,
}

impl Default for Symbols {
    fn default() -> Self {
        let cell = |symbol| Cell(Cow::Borrowed(symbol));
        Self {
            asking: cell("◆"),
            failed: cell("!"),
            done: cell("✓"),
            interrupted: cell("■"),
            idle: cell("●"),
            exited: cell("○"),
        }
    }
}

impl Symbols {
    fn of(&self, state: Symbol) -> &str {
        let cell = match state {
            Symbol::Asking => &self.asking,
            Symbol::Failed => &self.failed,
            Symbol::Done => &self.done,
            Symbol::Interrupted => &self.interrupted,
            Symbol::Idle => &self.idle,
            Symbol::Exited => &self.exited,
        };
        &cell.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BrandError {
    #[error("brand.title: {0:?} has to be 1 to {max} columns of text", max = Words::MAX_WIDTH)]
    Title(String),
    #[error(
        "brand.agent: {0:?} has to be the word for one and for several, like [\"minion\", \"minions\"], in letters, digits, spaces and -, at most {max} columns each",
        max = Noun::MAX_WIDTH
    )]
    Agent([String; 2]),
    #[error("brand.symbols.{state}: {symbol:?} has to be one character, one column wide")]
    Symbol { state: &'static str, symbol: String },
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawBrand {
    title: Option<String>,
    agent: Option<[String; 2]>,
    #[serde(default)]
    symbols: RawSymbols,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawSymbols {
    asking: Option<String>,
    failed: Option<String>,
    done: Option<String>,
    interrupted: Option<String>,
    idle: Option<String>,
    exited: Option<String>,
}

impl RawBrand {
    pub(crate) fn parse(self) -> Result<Brand, BrandError> {
        let title = match self.title {
            Some(raw) => Some(Words::parse(&raw).ok_or(BrandError::Title(raw))?),
            None => None,
        };
        let agent = match self.agent {
            Some(raw) => Noun::parse(&raw).ok_or(BrandError::Agent(raw))?,
            None => Noun::default(),
        };
        Ok(Brand {
            title,
            agent,
            symbols: self.symbols.parse()?,
        })
    }
}

impl RawSymbols {
    fn parse(self) -> Result<Symbols, BrandError> {
        let chosen = |state, raw: Option<String>, default| match raw {
            Some(symbol) => Cell::parse(&symbol).ok_or(BrandError::Symbol { state, symbol }),
            None => Ok(default),
        };
        let defaults = Symbols::default();
        Ok(Symbols {
            asking: chosen("asking", self.asking, defaults.asking)?,
            failed: chosen("failed", self.failed, defaults.failed)?,
            done: chosen("done", self.done, defaults.done)?,
            interrupted: chosen("interrupted", self.interrupted, defaults.interrupted)?,
            idle: chosen("idle", self.idle, defaults.idle)?,
            exited: chosen("exited", self.exited, defaults.exited)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(table: &str) -> Result<Brand, BrandError> {
        toml::from_str::<RawBrand>(table).expect("toml").parse()
    }

    fn said(one: &str, many: &str, text: &str) -> String {
        let brand = parsed(&format!("agent = ['{one}', '{many}']")).expect("parses");
        brand.agent.says(text).into_owned()
    }

    #[test]
    fn without_a_table_nothing_is_reworded() {
        let brand = parsed("").expect("parses");
        assert!(matches!(
            brand.agent.says("New agent"),
            Cow::Borrowed("New agent")
        ));
        assert_eq!(brand.title(), command::name());
        assert_eq!(brand.symbols.of(Symbol::Asking), "◆");
    }

    #[test]
    fn the_word_for_an_agent_keeps_its_number_case_and_article() {
        let minion = |text| said("minion", "minions", text);
        assert_eq!(minion("New agent"), "New minion");
        assert_eq!(minion("Agents keep running."), "Minions keep running.");
        assert_eq!(minion(" AGENT "), " MINION ");
        assert_eq!(minion("select an agent to mark"), "select a minion to mark");
        assert_eq!(minion("An agent's checkout"), "A minion's checkout");
        assert_eq!(minion("than agents, an hour"), "than minions, an hour");
        assert_eq!(said("imp", "imps", "an agent"), "an imp");
        assert_eq!(said("Élan", "Élans", "an agent"), "an Élan");
    }

    #[test]
    fn commands_and_other_words_are_left_alone() {
        let minion = |text| said("minion", "minions", text);
        for same in [
            "`agent keys` to change them",
            "2 subagents",
            "agent-edit",
            "user_agent",
        ] {
            assert_eq!(minion(same), same);
        }
        assert_eq!(
            minion("an agent · `agent keys` · agents"),
            "a minion · `agent keys` · minions"
        );
    }

    #[test]
    fn a_title_and_symbols_are_taken_as_given() {
        let brand = parsed("title = 'Mission Control'\nsymbols = { asking = '?', idle = '-' }")
            .expect("parses");
        assert_eq!(brand.title(), "Mission Control");
        assert_eq!(brand.symbols.of(Symbol::Asking), "?");
        assert_eq!(brand.symbols.of(Symbol::Idle), "-");
        assert_eq!(brand.symbols.of(Symbol::Done), "✓");
    }

    #[test]
    fn what_would_break_a_line_or_a_column_is_refused() {
        for bad in [
            "title = ''",
            "title = \"a\\nb\"",
            "title = 'a title much too long to fit in any tab'",
            "agent = ['', 'x']",
            "agent = ['a`b', 'x']",
            "agent = ['x', 'much-too-long-a-word']",
            "symbols = { done = '' }",
            "symbols = { done = 'ok' }",
            "symbols = { done = '✅' }",
            "symbols = { done = ' ' }",
            "symbols = { done = \"\\u202Ex\" }",
            "symbols = { done = \"x\\u0301\" }",
            "title = \"\\u202Eabc\"",
        ] {
            assert!(parsed(bad).is_err(), "{bad}");
        }
    }
}
