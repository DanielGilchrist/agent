use std::fmt;
use std::num::NonZeroUsize;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::contents::plural;
use crate::visible::{has_visible, is_hidden};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NameError {
    #[error("name is empty")]
    Empty,
    #[error("'{name}' is {} over the session host's limit of {limit}", plural(*.over, "byte", "bytes"))]
    TooLong {
        name: String,
        over: NonZeroUsize,
        limit: usize,
    },
    #[error(
        "'{0}' must start with a letter or digit and contain only letters, digits, '.', '-' or '_'"
    )]
    InvalidAgent(String),
    #[error("'{0}' must not start with '-' or contain whitespace, control characters or '/'")]
    InvalidSession(String),
    #[error("'{0}' is not a valid git branch name")]
    InvalidBranch(String),
    #[error("not a pull request link: github.com/<owner>/<repo>/pull/<number>")]
    InvalidPullRequest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InvalidPrompt {
    #[error("prompt is empty")]
    Empty,
    /// Escape sequences could end a bracketed paste and inject keystrokes.
    #[error("prompt contains a control character ({0:?})")]
    Control(char),
}

macro_rules! string_newtype {
    ($name:ident) => {
        string_newtype!($name, NameError);
    };
    ($name:ident, $error:ty) => {
        impl $name {
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl AsRef<std::ffi::OsStr> for $name {
            fn as_ref(&self) -> &std::ffi::OsStr {
                self.0.as_ref()
            }
        }

        impl TryFrom<String> for $name {
            type Error = $error;

            fn try_from(s: String) -> Result<Self, $error> {
                s.parse()
            }
        }

        impl From<$name> for String {
            fn from(n: $name) -> String {
                n.0
            }
        }
    };
}

fn check_session_rules(s: &str) -> Result<(), NameError> {
    if s.is_empty() {
        return Err(NameError::Empty);
    }
    Ok(())
}

/// The longest session name a session host accepts, in bytes. Each
/// `SessionHost` adapter declares its own, so names parse without one and
/// are admitted against it where a session is made for the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NameLimit(NonZeroUsize);

/// A session name within the host's limit, which `SessionHost::create` needs.
/// Only [`NameLimit::admit`] makes one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostName(SessionName);

impl HostName {
    pub fn session(&self) -> &SessionName {
        &self.0
    }
}

impl NameLimit {
    pub const fn new(bytes: NonZeroUsize) -> Self {
        Self(bytes)
    }

    pub fn bytes(self) -> usize {
        self.0.get()
    }

    pub fn admit(self, name: SessionName) -> Result<HostName, NameError> {
        match NonZeroUsize::new(name.as_str().len().saturating_sub(self.bytes())) {
            Some(over) => Err(NameError::TooLong {
                name: name.into(),
                over,
                limit: self.bytes(),
            }),
            None => Ok(HostName(name)),
        }
    }

    pub fn agent(self, text: &str) -> Result<AgentName, NameError> {
        let name = text.parse::<AgentName>()?;
        self.admit(name.session())?;
        Ok(name)
    }
}

/// A session name as the session host reports it. Session names are global,
/// so this is also the identity of an agent across the whole app.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SessionName(String);
string_newtype!(SessionName);

impl SessionName {
    pub fn is_other_case_of(&self, name: &Self) -> bool {
        self != name && same_ignoring_case(&self.0, &name.0)
    }
}

impl FromStr for SessionName {
    type Err = NameError;

    fn from_str(s: &str) -> Result<Self, NameError> {
        check_session_rules(s)?;
        let unsafe_char = |c: char| c.is_whitespace() || c.is_control() || c == '/';
        if s.starts_with('-') || s.chars().any(unsafe_char) {
            return Err(NameError::InvalidSession(s.into()));
        }
        Ok(Self(s.into()))
    }
}

/// Whether a disk that ignores case can take one name for the other.
pub(crate) fn same_ignoring_case(one: &str, other: &str) -> bool {
    one.to_lowercase() == other.to_lowercase()
}

/// The name of an agent worktree: a single safe path component that is also a
/// valid session name, so it can never escape the worktrees root.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AgentName(String);
string_newtype!(AgentName);

impl FromStr for AgentName {
    type Err = NameError;

    fn from_str(s: &str) -> Result<Self, NameError> {
        check_session_rules(s)?;
        let mut chars = s.chars();
        let valid_first = chars.next().is_some_and(|c| c.is_ascii_alphanumeric());
        let valid_rest = chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
        if !(valid_first && valid_rest) {
            return Err(NameError::InvalidAgent(s.into()));
        }
        Ok(Self(s.into()))
    }
}

impl AgentName {
    /// The branch's words, lowercased and joined with `-`, cut at the last
    /// whole word that fits `limit`.
    pub fn from_branch(branch: &BranchName, limit: NameLimit) -> Result<Self, NameError> {
        crate::naming::fit(crate::naming::words(branch.as_str()), limit)
            .ok_or_else(|| NameError::InvalidAgent(branch.to_string()))
    }

    pub fn session(&self) -> SessionName {
        SessionName(self.0.clone())
    }
}

impl From<AgentName> for SessionName {
    fn from(name: AgentName) -> Self {
        SessionName(name.0)
    }
}

/// A branch name that satisfies `git check-ref-format --branch`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct BranchName(String);
string_newtype!(BranchName);

impl FromStr for BranchName {
    type Err = NameError;

    fn from_str(s: &str) -> Result<Self, NameError> {
        // git's own rules: only ASCII controls and the space are refused, so
        // names with other Unicode whitespace or C1 controls are real branches.
        let forbidden = |c: char| c < ' ' || c == '\x7f' || c == ' ' || "~^:?*[\\".contains(c);
        let bad_component = |c: &str| {
            c.is_empty()
                || c.starts_with('.')
                || c.rsplit_once('.')
                    .is_some_and(|(_, extension)| extension == "lock")
        };
        let invalid = s.is_empty()
            || s == "@"
            || s.starts_with('-')
            || s.ends_with('.')
            || s.contains("..")
            || s.contains("@{")
            || s.chars().any(forbidden)
            || s.split('/').any(bad_component);
        if invalid {
            return Err(NameError::InvalidBranch(s.into()));
        }
        Ok(Self(s.into()))
    }
}

/// A link that is only ever opened in a browser: `http` or `https`, with a
/// host and nothing a terminal or a shell would act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebLink(String);
string_newtype!(WebLink, InvalidWebLink);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not a web link: {0:?}")]
pub struct InvalidWebLink(String);

impl FromStr for WebLink {
    type Err = InvalidWebLink;

    fn from_str(s: &str) -> Result<Self, InvalidWebLink> {
        let on_the_web = s.split_once("://").is_some_and(|(scheme, rest)| {
            let web = ["http", "https"]
                .iter()
                .any(|known| scheme.eq_ignore_ascii_case(known));
            web && !rest.is_empty() && !rest.starts_with(['/', '?', '#'])
        });
        let unprintable = |c: char| c.is_control() || c.is_whitespace() || is_hidden(c);
        if on_the_web && !s.contains(unprintable) {
            Ok(Self(s.into()))
        } else {
            Err(InvalidWebLink(s.into()))
        }
    }
}

/// The first control character in `text` other than a newline or tab, which
/// could end a bracketed paste early and run the rest as keystrokes.
#[must_use]
pub fn first_control(text: &str) -> Option<char> {
    text.chars()
        .find(|c| c.is_control() && !matches!(c, '\n' | '\t'))
}

/// What [`clean`] does with carriage returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CarriageReturn {
    Keep,
    Drop,
    /// `\r\n` and a lone `\r` both become `\n`.
    Newline,
}

/// `text` without its control characters other than newlines and tabs:
/// each is removed, or becomes `replacement` when there is one. Carriage
/// returns follow `cr`.
#[must_use]
pub fn clean(text: &str, cr: CarriageReturn, replacement: Option<char>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => match cr {
                CarriageReturn::Keep => out.push(c),
                CarriageReturn::Drop => {}
                CarriageReturn::Newline => {
                    chars.next_if_eq(&'\n');
                    out.push('\n');
                }
            },
            '\n' | '\t' => out.push(c),
            c if c.is_control() => out.extend(replacement),
            c => out.push(c),
        }
    }
    out
}

pub fn first_line(text: &str) -> Option<&str> {
    text.split(['\n', '\r'])
        .map(str::trim)
        .find(|line| !line.is_empty())
}

/// Text to send an agent: not blank, and no control characters other than
/// newlines and tabs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Prompt(String);
string_newtype!(Prompt, InvalidPrompt);

impl FromStr for Prompt {
    type Err = InvalidPrompt;

    fn from_str(s: &str) -> Result<Self, InvalidPrompt> {
        if s.trim().is_empty() {
            return Err(InvalidPrompt::Empty);
        }
        if let Some(c) = first_control(s) {
            return Err(InvalidPrompt::Control(c));
        }
        Ok(Self(s.into()))
    }
}

/// A model identifier passed to a harness's `--model` flag: non-empty, no
/// whitespace or control characters, and never starting with `-`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ModelName(String);
string_newtype!(ModelName, InvalidModelName);

impl FromStr for ModelName {
    type Err = InvalidModelName;

    fn from_str(s: &str) -> Result<Self, InvalidModelName> {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err(InvalidModelName::Empty);
        }
        if trimmed.starts_with('-') {
            return Err(InvalidModelName::StartsWithDash);
        }
        if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(InvalidModelName::InvalidChar);
        }
        Ok(Self(trimmed.to_owned()))
    }
}

impl ModelName {
    /// Parses an optional model name where a blank string means the harness
    /// default (`Ok(None)`).
    pub fn parse_optional(s: &str) -> Result<Option<Self>, InvalidModelName> {
        if s.trim().is_empty() {
            Ok(None)
        } else {
            s.parse().map(Some)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidModelName {
    Empty,
    StartsWithDash,
    InvalidChar,
}

impl std::fmt::Display for InvalidModelName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("model name cannot be empty"),
            Self::StartsWithDash => f.write_str("model name cannot start with '-'"),
            Self::InvalidChar => {
                f.write_str("model name cannot contain whitespace or control characters")
            }
        }
    }
}

impl std::error::Error for InvalidModelName {}

impl Prompt {
    /// `self`, then a blank line, then `other`.
    #[must_use]
    pub fn then(mut self, other: &Prompt) -> Self {
        self.0.push_str("\n\n");
        self.0.push_str(&other.0);
        self
    }
}

/// What was typed to start an agent with no repo, as one line: the first of its
/// task that has anything to see on it. It is shown by this until its harness
/// gives a [`GivenTitle`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Title(String);

impl Title {
    /// `None` when nothing in the task can be seen.
    pub fn of(task: &Prompt) -> Option<Self> {
        task.as_str()
            .split(['\n', '\u{2028}', '\u{2029}'])
            .map(|line| line.replace('\t', " ").replace(is_hidden, ""))
            .find(|line| has_visible(line))
            .map(|line| Self(line.trim().to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// What a harness calls a conversation, cleaned and cut. Kept apart from the
/// user's own [`Title`], which says which agent they meant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct GivenTitle(Title);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not a title")]
pub struct InvalidTitle;

impl GivenTitle {
    const MAX_CHARS: usize = 200;

    pub fn title(&self) -> &Title {
        &self.0
    }
}

impl FromStr for GivenTitle {
    type Err = InvalidTitle;

    fn from_str(text: &str) -> Result<Self, InvalidTitle> {
        let cleaned = clean(text, CarriageReturn::Newline, None);
        let cleaned: Prompt = cleaned.parse().map_err(|_| InvalidTitle)?;
        let Title(line) = Title::of(&cleaned).ok_or(InvalidTitle)?;
        let cut: String = line.chars().take(Self::MAX_CHARS).collect();
        if !has_visible(&cut) {
            return Err(InvalidTitle);
        }
        Ok(Self(Title(cut.trim_end().to_string())))
    }
}

impl TryFrom<String> for GivenTitle {
    type Error = InvalidTitle;

    fn try_from(text: String) -> Result<Self, InvalidTitle> {
        text.parse()
    }
}

impl From<GivenTitle> for String {
    fn from(GivenTitle(Title(text)): GivenTitle) -> Self {
        text
    }
}

/// A pull request on GitHub, by its link.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PullRequest {
    pub owner: String,
    pub repo: String,
    pub number: u64,
}

impl PullRequest {
    /// `owner/repo`, as `gh --repo` takes it.
    pub fn slug(&self) -> String {
        format!("{}/{}", self.owner, self.repo)
    }

    pub fn link(&self) -> String {
        format!("https://github.com/{}/pull/{}", self.slug(), self.number)
    }

    /// The same pull request: GitHub ignores the case of owners and repos.
    pub fn same_as(&self, other: &PullRequest) -> bool {
        self.number == other.number && self.is_in(&other.owner, &other.repo)
    }

    /// Whether it is in the repo `owner/repo`, ignoring case as GitHub does.
    pub fn is_in(&self, owner: &str, repo: &str) -> bool {
        self.owner.eq_ignore_ascii_case(owner) && self.repo.eq_ignore_ascii_case(repo)
    }
}

impl fmt::Display for PullRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}#{}", self.slug(), self.number)
    }
}

/// What to check out for an agent: a branch, or the branch behind a pull
/// request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Checkout {
    Branch(BranchName),
    PullRequest(PullRequest),
}

impl FromStr for Checkout {
    type Err = NameError;

    /// A GitHub link is a pull request (anything else under github.com is
    /// an error, not a branch). The rest is a branch name.
    fn from_str(s: &str) -> Result<Self, NameError> {
        let s = s.trim().trim_matches(|c: char| matches!(c, '<' | '>'));
        let Some(rest) = s.split("github.com/").nth(1) else {
            return s.parse().map(Self::Branch);
        };
        let invalid = || NameError::InvalidPullRequest;
        let mut parts = rest.split('/');
        let owner = parts.next().filter(|p| !p.is_empty()).ok_or_else(invalid)?;
        let repo = parts.next().filter(|p| !p.is_empty()).ok_or_else(invalid)?;
        if parts.next() != Some("pull") {
            return Err(invalid());
        }
        let number = parts
            .next()
            .and_then(|n| n.split(['#', '?']).next())
            .and_then(|n| n.parse().ok())
            .ok_or_else(invalid)?;
        Ok(Self::PullRequest(PullRequest {
            owner: owner.to_string(),
            repo: repo.to_string(),
            number,
        }))
    }
}

/// Names a harness in the registry and in agent records.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct HarnessId(String);

impl FromStr for HarnessId {
    type Err = InvalidHarnessId;

    fn from_str(s: &str) -> Result<Self, InvalidHarnessId> {
        let valid = !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if valid {
            Ok(Self(s.into()))
        } else {
            Err(InvalidHarnessId(s.into()))
        }
    }
}

impl TryFrom<String> for HarnessId {
    type Error = InvalidHarnessId;

    fn try_from(s: String) -> Result<Self, InvalidHarnessId> {
        s.parse()
    }
}

impl HarnessId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<HarnessId> for String {
    fn from(id: HarnessId) -> String {
        id.0
    }
}

impl fmt::Display for HarnessId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, thiserror::Error)]
#[error("'{0}' is not a harness id (lowercase letters, digits and '-')")]
pub struct InvalidHarnessId(String);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::NAME_LIMIT;

    #[test]
    fn only_http_and_https_with_nothing_unprintable_is_a_web_link() {
        for good in [
            "https://github.com/acme/api/pull/1#discussion_r1",
            "http://ci.example/runs/1?a=b",
            "HTTPS://ci.example",
        ] {
            assert_eq!(good.parse::<WebLink>().expect(good).as_str(), good);
        }
        for bad in [
            "",
            "https://",
            "https:///etc/passwd",
            "ci.example/1",
            "file:///Applications/Calculator.app",
            "javascript://alert(1)",
            "-a Calculator https://ci.example",
            "https://ci.example/\u{1b}]0;x\u{7}",
            "https://ci.example/a b",
            "https://ci.example/\u{202e}gpj.exe",
        ] {
            assert!(bad.parse::<WebLink>().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_name_is_another_case_of_one_that_is_the_same_in_lower_case() {
        let name = |text: &str| text.parse::<SessionName>().expect("parses");
        for (one, other, is) in [
            ("api", "API", true),
            ("\u{e9}", "\u{c9}", true),
            ("api", "api", false),
            ("\u{e9}", "e\u{301}", false),
        ] {
            assert_eq!(name(one).is_other_case_of(&name(other)), is, "{one}");
        }
    }

    #[test]
    fn a_given_title_is_one_clean_line_of_a_set_length() {
        let given = |text: &str| {
            let title = text.parse::<GivenTitle>().ok()?;
            Some(title.title().as_str().to_string())
        };
        for (text, shown) in [
            ("Merged PRs graph", "Merged PRs graph"),
            ("  Merged\tPRs\u{202e} \x07graph\nmore", "Merged PRs graph"),
            ("\r\n\n Merged", "Merged"),
        ] {
            assert_eq!(given(text).as_deref(), Some(shown), "{text:?}");
        }
        for blank in ["", " \n\t", "\u{200b}", "\x1b"] {
            assert_eq!(given(blank), None, "{blank:?}");
        }
        let long = given(&"週".repeat(9000)).expect("a title");
        assert_eq!(long, "週".repeat(GivenTitle::MAX_CHARS));
    }

    #[test]
    fn a_given_title_parses_back_from_what_is_stored() {
        let blanks = |count| "\u{2800}".repeat(count);
        let max = GivenTitle::MAX_CHARS;
        assert!(format!("{}x", blanks(max)).parse::<GivenTitle>().is_err());
        for text in [
            format!("{}xy", blanks(max - 1)),
            format!("{} y", "x".repeat(max - 1)),
        ] {
            let title: GivenTitle = text.parse().expect("a title");
            assert_eq!(String::from(title.clone()).parse(), Ok(title), "{text:?}");
        }
    }

    #[test]
    fn the_first_line_skips_blank_ones_and_is_trimmed() {
        assert_eq!(first_line("\n  \r\n  hello  \nworld"), Some("hello"));
        assert_eq!(first_line(" \n\t"), None);
        assert_eq!(first_line(""), None);
    }

    #[test]
    fn agent_names_are_single_safe_components() {
        for ok in ["fix-ci", "a", "payroll.v2", "x_1", "12345678901234567890"] {
            assert!(ok.parse::<AgentName>().is_ok(), "{ok}");
        }
        for bad in [
            "", ".", "..", "../x", "/tmp/x", "-rf", ".config", "a b", "a/b",
        ] {
            assert!(bad.parse::<AgentName>().is_err(), "{bad}");
        }
        assert!(matches!(
            NAME_LIMIT.agent("123456789012345678901"),
            Err(NameError::TooLong {
                over,
                limit: 20,
                ..
            }) if over.get() == 1
        ));
        assert!("123456789012345678901".parse::<AgentName>().is_ok());
    }

    #[test]
    fn a_name_at_the_limit_fits_and_one_byte_over_says_so_in_the_singular() {
        assert!(NAME_LIMIT.agent("12345678901234567890").is_ok());
        let over = NAME_LIMIT.agent("123456789012345678901").expect_err("over");
        assert_eq!(
            over.to_string(),
            "'123456789012345678901' is 1 byte over the session host's limit of 20"
        );
        let more = NAME_LIMIT
            .agent("12345678901234567890123")
            .expect_err("over");
        assert!(more.to_string().contains("is 3 bytes over"));
    }

    #[test]
    fn session_names_accept_repo_basenames_but_not_flags() {
        for ok in [".config", "tools_cli", "helpcentre"] {
            assert!(ok.parse::<SessionName>().is_ok(), "{ok}");
        }
        for bad in ["", "-x", "a b", "a/b", "tab\there"] {
            assert!(bad.parse::<SessionName>().is_err(), "{bad}");
        }
    }

    #[test]
    fn length_is_counted_in_bytes() {
        let name = "é".repeat(11);
        assert!(NAME_LIMIT.admit(name.parse().expect("parses")).is_err());
        assert!(
            NAME_LIMIT
                .admit("é".repeat(10).parse().expect("parses"))
                .is_ok()
        );
    }

    #[test]
    fn branch_names_follow_check_ref_format() {
        for ok in [
            "main",
            "feature/x",
            "fix-1.2",
            "user/a_b",
            "a\u{a0}b",
            "a\u{3000}b",
            "a\u{85}b",
            "a\u{2028}b",
        ] {
            assert!(ok.parse::<BranchName>().is_ok(), "{ok}");
        }
        for bad in [
            "", "-x", "a..b", "a b", "a/", "/a", "a.lock", "a/.b", "@", "a@{1}", "a~1", "a.",
            "a//b", "a\tb", "a\x7fb", "a\nb",
        ] {
            assert!(bad.parse::<BranchName>().is_err(), "{bad}");
        }
    }

    #[test]
    fn prompts_must_have_content() {
        assert!("fix the build".parse::<Prompt>().is_ok());
        assert_eq!("  \n ".parse::<Prompt>(), Err(InvalidPrompt::Empty));
        assert_eq!(
            "a\x1b[201~b".parse::<Prompt>(),
            Err(InvalidPrompt::Control('\x1b'))
        );
        assert!("line one\n\tline two".parse::<Prompt>().is_ok());
    }

    #[test]
    fn agent_name_from_branch_flattens_slashes_and_fits() {
        let branch: BranchName = "user/fix-ci".parse().expect("parses");
        assert_eq!(
            AgentName::from_branch(&branch, NAME_LIMIT)
                .expect("succeeds")
                .as_str(),
            "user-fix-ci"
        );
        let long: BranchName = "axel-chargebee-webhook-handler-classes"
            .parse()
            .expect("parses");
        assert_eq!(
            AgentName::from_branch(&long, NAME_LIMIT)
                .expect("succeeds")
                .as_str(),
            "axel-chargebee"
        );
        let cased: BranchName = "Feature/Add_Thing".parse().expect("parses");
        assert_eq!(
            AgentName::from_branch(&cased, NAME_LIMIT)
                .expect("succeeds")
                .as_str(),
            "feature-add-thing"
        );
    }

    #[test]
    fn a_checkout_is_a_pull_request_link_or_a_branch() {
        let pr: Checkout = "https://github.com/acme/api/pull/482/files"
            .parse()
            .expect("parses");
        assert_eq!(
            pr,
            Checkout::PullRequest(PullRequest {
                owner: "acme".into(),
                repo: "api".into(),
                number: 482,
            })
        );
        let branch: Checkout = "user/fix-ci".parse().expect("parses");
        assert_eq!(
            branch,
            Checkout::Branch("user/fix-ci".parse().expect("parses"))
        );
        assert!(
            "https://github.com/acme/api/issues/5"
                .parse::<Checkout>()
                .is_err()
        );
        assert!("https://github.com/acme/api".parse::<Checkout>().is_err());
        assert!("".parse::<Checkout>().is_err());
    }

    #[test]
    fn cleaning_text_handles_carriage_returns_and_other_controls_apart() {
        use CarriageReturn::{Drop, Keep, Newline};
        assert_eq!(
            clean("a\r\nb\rc\x1bd\te", Newline, Some('?')),
            "a\nb\nc?d\te"
        );
        assert_eq!(clean("a\r\nb\x1b", Keep, None), "a\r\nb");
        assert_eq!(clean("a\r\nb\x07", Drop, None), "a\nb");
        assert_eq!(first_control("a\r"), Some('\r'));
        assert_eq!(first_control("a\n\tb"), None);
    }

    #[test]
    fn a_title_is_the_first_line_of_the_task_with_anything_to_see_on_it() {
        let of = |task: &str| Title::of(&task.parse().expect("parses"));
        let title = |task| of(task).map(|title| title.as_str().to_owned());
        for (task, shown) in [
            ("pull the stats\nthen tell me", "pull the stats"),
            ("\n \u{200b}\n  \tpull\tthem  \nmore", "pull them"),
            ("one\u{2028}two", "one"),
            ("safe\u{202e}txt.exe", "safetxt.exe"),
            ("先週の統計を集める\n二", "先週の統計を集める"),
        ] {
            assert_eq!(title(task).as_deref(), Some(shown), "{task:?}");
        }
        assert_eq!(of("\u{200b}"), None);
        assert!("a\u{1b}[31mb".parse::<Prompt>().is_err());
    }
}
