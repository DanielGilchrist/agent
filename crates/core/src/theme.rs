//! The `[theme]` table, which says the colour the TUI uses for each role, and
//! the terminal's own colours.
//!
//! ```toml
//! [theme]
//! accent = "#89b4fa"
//! dim = "faint"
//! warning = "yellow"
//! ```

use serde::Deserialize;

use crate::command;

/// One of the terminal's 16 palette colours, so it follows the user's theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ansi {
    Black,
    Red,
    Green,
    Yellow,
    Blue,
    Magenta,
    Cyan,
    White,
    BrightBlack,
    BrightRed,
    BrightGreen,
    BrightYellow,
    BrightBlue,
    BrightMagenta,
    BrightCyan,
    BrightWhite,
}

impl Ansi {
    const NAMES: [(&'static str, Self); 16] = [
        ("black", Self::Black),
        ("red", Self::Red),
        ("green", Self::Green),
        ("yellow", Self::Yellow),
        ("blue", Self::Blue),
        ("magenta", Self::Magenta),
        ("cyan", Self::Cyan),
        ("white", Self::White),
        ("bright-black", Self::BrightBlack),
        ("bright-red", Self::BrightRed),
        ("bright-green", Self::BrightGreen),
        ("bright-yellow", Self::BrightYellow),
        ("bright-blue", Self::BrightBlue),
        ("bright-magenta", Self::BrightMagenta),
        ("bright-cyan", Self::BrightCyan),
        ("bright-white", Self::BrightWhite),
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    /// Six hex digits with no `#`.
    fn from_hex(hex: &str) -> Option<Self> {
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let channel = |at: usize| u8::from_str_radix(&hex[at..at + 2], 16).ok();
        Some(Self {
            r: channel(0)?,
            g: channel(2)?,
            b: channel(4)?,
        })
    }

    fn hex(self) -> String {
        format!("{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }
}

/// A terminal's own colours, as one of these processes hands them to another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalColours {
    pub foreground: Rgb,
    pub background: Rgb,
    pub palette: Option<[Rgb; 16]>,
}

impl TerminalColours {
    const FOREGROUND: &str = "FOREGROUND";
    const BACKGROUND: &str = "BACKGROUND";
    /// The 16 colours as one run of hex digits.
    const PALETTE: &str = "PALETTE";

    /// `None` when foreground or background is missing or invalid.
    pub fn from_env() -> Option<Self> {
        Self::read(|setting| std::env::var(command::variable(setting)).ok())
    }

    pub fn variable_names() -> [String; 3] {
        [Self::FOREGROUND, Self::BACKGROUND, Self::PALETTE].map(command::variable)
    }

    pub fn variables(&self) -> impl Iterator<Item = (String, String)> {
        let palette = self
            .palette
            .map(|palette| palette.into_iter().map(Rgb::hex).collect());
        [
            Some((Self::FOREGROUND, self.foreground.hex())),
            Some((Self::BACKGROUND, self.background.hex())),
            palette.map(|palette| (Self::PALETTE, palette)),
        ]
        .into_iter()
        .flatten()
        .map(|(setting, value)| (command::variable(setting), value))
    }

    fn read(value: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let colour = |setting| {
            let raw = value(setting)?;
            Rgb::from_hex(raw.strip_prefix('#').unwrap_or(&raw))
        };
        Some(Self {
            foreground: colour(Self::FOREGROUND)?,
            background: colour(Self::BACKGROUND)?,
            palette: value(Self::PALETTE).and_then(|raw| Self::read_palette(&raw)),
        })
    }

    fn read_palette(raw: &str) -> Option<[Rgb; 16]> {
        if raw.len() != 16 * 6 {
            return None;
        }
        let mut palette = [Rgb { r: 0, g: 0, b: 0 }; 16];
        for (at, slot) in palette.iter_mut().enumerate() {
            *slot = Rgb::from_hex(raw.get(at * 6..(at + 1) * 6)?)?;
        }
        Some(palette)
    }
}

/// How much of a colour goes into a mix, from 0 to 100 percent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Share(u8);

impl Share {
    /// Anything over 100 counts as 100.
    pub fn percent(percent: u8) -> Self {
        Self(percent.min(100))
    }
}

impl Rgb {
    /// `share` of `self` and the rest of `other`, per channel.
    #[must_use]
    pub fn mix(self, other: Self, share: Share) -> Self {
        let own = u16::from(share.0);
        let channel = |a: u8, b: u8| {
            let mixed = (u16::from(a) * own + u16::from(b) * (100 - own) + 50) / 100;
            u8::try_from(mixed).unwrap_or(u8::MAX)
        };
        Self {
            r: channel(self.r, other.r),
            g: channel(self.g, other.g),
            b: channel(self.b, other.b),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Colour {
    /// The terminal's own foreground.
    Default,
    Ansi(Ansi),
    Rgb(Rgb),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} isn't a colour (use #rrggbb, default, or an ANSI name like cyan or bright-cyan)")]
pub struct InvalidColour(String);

impl std::str::FromStr for Colour {
    type Err = InvalidColour;

    fn from_str(s: &str) -> Result<Self, InvalidColour> {
        let invalid = || InvalidColour(s.to_string());
        let lower = s.trim().to_ascii_lowercase();
        if let Some(hex) = lower.strip_prefix('#') {
            return Rgb::from_hex(hex).map(Self::Rgb).ok_or_else(invalid);
        }
        if lower == "default" {
            return Ok(Self::Default);
        }
        Ansi::NAMES
            .iter()
            .find(|(name, _)| *name == lower)
            .map(|(_, ansi)| Self::Ansi(*ansi))
            .ok_or_else(invalid)
    }
}

/// How secondary text is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Dim {
    /// Blend the terminal's foreground into its background when the
    /// terminal reports them, else [`Dim::Faint`].
    #[default]
    Auto,
    /// The terminal's faint attribute (SGR 2).
    Faint,
    Colour(Colour),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    /// Focused borders and titles, the selection gutter, badges.
    pub accent: Colour,
    pub dim: Dim,
    /// Asking you, shared terminals, files other agents changed.
    pub warning: Colour,
    /// Failures, errors, removed lines.
    pub error: Colour,
    /// Finished activities, added lines.
    pub success: Colour,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            accent: Colour::Ansi(Ansi::Cyan),
            dim: Dim::Auto,
            warning: Colour::Ansi(Ansi::Yellow),
            error: Colour::Ansi(Ansi::Red),
            success: Colour::Ansi(Ansi::Green),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ThemeError {
    #[error("theme.{field}: {source}")]
    Colour {
        field: &'static str,
        source: InvalidColour,
    },
    #[error(
        "theme.dim: {0:?} isn't faint or a colour (use #rrggbb, default, or an ANSI name like cyan or bright-cyan)"
    )]
    Dim(String),
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawTheme {
    accent: Option<String>,
    dim: Option<String>,
    warning: Option<String>,
    error: Option<String>,
    success: Option<String>,
}

impl RawTheme {
    pub(crate) fn parse(self) -> Result<Theme, ThemeError> {
        let defaults = Theme::default();
        let colour = |field: &'static str, raw: Option<String>, default: Colour| match raw {
            Some(raw) => raw
                .parse()
                .map_err(|source| ThemeError::Colour { field, source }),
            None => Ok(default),
        };
        let dim = match self.dim {
            None => defaults.dim,
            Some(raw) if raw.trim().eq_ignore_ascii_case("faint") => Dim::Faint,
            Some(raw) => Dim::Colour(raw.parse().map_err(|_| ThemeError::Dim(raw))?),
        };
        Ok(Theme {
            accent: colour("accent", self.accent, defaults.accent)?,
            dim,
            warning: colour("warning", self.warning, defaults.warning)?,
            error: colour("error", self.error, defaults.error)?,
            success: colour("success", self.success, defaults.success)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgb(r: u8, g: u8, b: u8) -> Colour {
        Colour::Rgb(Rgb { r, g, b })
    }

    #[test]
    fn colours_parse_from_hex_ansi_names_and_default() {
        let parse = |s: &str| s.parse::<Colour>();
        assert_eq!(parse("#89b4fa"), Ok(rgb(0x89, 0xb4, 0xfa)));
        assert_eq!(parse("#89B4FA"), Ok(rgb(0x89, 0xb4, 0xfa)));
        assert_eq!(parse("cyan"), Ok(Colour::Ansi(Ansi::Cyan)));
        assert_eq!(parse("Bright-Black"), Ok(Colour::Ansi(Ansi::BrightBlack)));
        assert_eq!(parse("default"), Ok(Colour::Default));
        for bad in [
            "#89b4f",
            "#89b4fa0",
            "#gg0000",
            "#+1+1+1",
            "mauve",
            "",
            "brightcyan",
        ] {
            assert!(parse(bad).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn unset_slots_keep_the_ansi_defaults() {
        let theme = RawTheme {
            accent: Some("#89b4fa".into()),
            ..RawTheme::default()
        }
        .parse()
        .expect("parses");
        assert_eq!(theme.accent, rgb(0x89, 0xb4, 0xfa));
        assert_eq!(theme.dim, Dim::Auto);
        assert_eq!(theme.warning, Colour::Ansi(Ansi::Yellow));
    }

    #[test]
    fn dim_is_faint_a_colour_or_auto() {
        let dim = |raw: &str| {
            RawTheme {
                dim: Some(raw.into()),
                ..RawTheme::default()
            }
            .parse()
            .map(|t| t.dim)
        };
        assert_eq!(dim("faint"), Ok(Dim::Faint));
        assert_eq!(dim("#585b70"), Ok(Dim::Colour(rgb(0x58, 0x5b, 0x70))));
        assert_eq!(
            dim("bright-black"),
            Ok(Dim::Colour(Colour::Ansi(Ansi::BrightBlack)))
        );
        let err = dim("grey").expect_err("fails");
        assert_eq!(err, ThemeError::Dim("grey".into()));
        assert!(
            err.to_string()
                .starts_with("theme.dim: \"grey\" isn't faint or a colour")
        );
    }

    fn read_from(variables: &[(&str, &str)]) -> Option<TerminalColours> {
        TerminalColours::read(|setting| {
            let name = command::variable(setting);
            variables
                .iter()
                .find(|(variable, _)| *variable == name)
                .map(|(_, value)| (*value).to_owned())
        })
    }

    #[test]
    fn terminal_colours_are_passed_on_as_older_versions_read_them() {
        let colour = |n| Rgb {
            r: n,
            g: 0xab,
            b: 1,
        };
        let mut palette = [colour(0); 16];
        palette[15] = colour(15);
        let hex = "00ab01".repeat(15) + "0fab01";
        let written = [
            ("AGENT_FOREGROUND", "f0ab01"),
            ("AGENT_BACKGROUND", "10ab01"),
            ("AGENT_PALETTE", hex.as_str()),
        ];
        for (palette, written) in [(Some(palette), &written[..]), (None, &written[..2])] {
            let passed = TerminalColours {
                foreground: colour(0xf0),
                background: colour(0x10),
                palette,
            };
            let variables: Vec<_> = passed.variables().collect();
            let expected: Vec<_> = written
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect();
            assert_eq!(variables, expected);
            assert_eq!(read_from(written), Some(passed));
        }
    }

    #[test]
    fn colours_are_read_only_with_a_valid_foreground_and_background() {
        let foreground = ("AGENT_FOREGROUND", "#010203");
        let background = ("AGENT_BACKGROUND", "040506");
        let read = TerminalColours {
            foreground: Rgb { r: 1, g: 2, b: 3 },
            background: Rgb { r: 4, g: 5, b: 6 },
            palette: None,
        };
        assert_eq!(read_from(&[foreground, background]), Some(read));
        assert_eq!(read_from(&[foreground]), None);
        assert_eq!(
            read_from(&[foreground, ("AGENT_BACKGROUND", "04050g")]),
            None
        );
        assert_eq!(
            read_from(&[foreground, background, ("AGENT_PALETTE", "010203")]),
            Some(read)
        );
    }

    #[test]
    fn mixing_weighs_the_first_colour() {
        let fg = Rgb {
            r: 0xf8,
            g: 0xf9,
            b: 0xe8,
        };
        let bg = Rgb {
            r: 0x1e,
            g: 0x25,
            b: 0x28,
        };
        assert_eq!(fg.mix(bg, Share::percent(100)), fg);
        assert_eq!(fg.mix(bg, Share::percent(0)), bg);
        assert_eq!(
            fg.mix(bg, Share::percent(50)),
            Rgb {
                r: 0x8b,
                g: 0x8f,
                b: 0x88
            }
        );
    }
}
