//! The configured theme resolved against what the terminal reports.

use agent_core::theme::{Ansi, Colour, Dim, Rgb, Share, TerminalColours, Theme};
use ratatui::style::{Color, Modifier, Style};

/// Dim text gets the least of the foreground that reaches this contrast
/// with the background, starting from half. Halfway is plenty on most dark
/// themes but barely readable on light ones and Solarized.
const DIM_CONTRAST: f32 = 3.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub accent: Color,
    pub dim: Secondary,
    pub warning: Color,
    pub error: Color,
    pub success: Color,
}

/// How secondary text is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Secondary {
    Faint,
    Colour(Color),
}

impl Secondary {
    pub fn style(self) -> Style {
        match self {
            Self::Faint => Style::new().add_modifier(Modifier::DIM),
            Self::Colour(colour) => Style::new().fg(colour),
        }
    }
}

impl Palette {
    pub const DEFAULT: Self = Self {
        accent: Color::Cyan,
        dim: Secondary::Faint,
        warning: Color::Yellow,
        error: Color::Red,
        success: Color::Green,
    };

    const MONOCHROME: Self = Self {
        accent: Color::Reset,
        dim: Secondary::Faint,
        warning: Color::Reset,
        error: Color::Reset,
        success: Color::Reset,
    };

    pub fn resolve(theme: &Theme, backdrop: Backdrop, colours: Colours) -> Self {
        let dim = match (colours, theme.dim, backdrop) {
            (Colours::Off, ..) => return Self::MONOCHROME,
            (_, Dim::Colour(colour), _) => Secondary::Colour(color(colour)),
            (Colours::TrueColour, Dim::Auto, Backdrop::Reported { fg, bg }) => {
                Secondary::Colour(color(Colour::Rgb(dim_over(fg, bg))))
            }
            (Colours::Ansi, Dim::Auto, _)
            | (_, Dim::Auto, Backdrop::Unknown)
            | (_, Dim::Faint, _) => Secondary::Faint,
        };
        Self {
            accent: color(theme.accent),
            dim,
            warning: color(theme.warning),
            error: color(theme.error),
            success: color(theme.success),
        }
    }
}

/// What colours the terminal takes: `NO_COLOR` turns them off, and only
/// `COLORTERM` says 24-bit colour won't be rounded to the nearest of 256.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Colours {
    Off,
    Ansi,
    TrueColour,
}

impl Colours {
    pub fn from_env() -> Self {
        let set = |name| std::env::var_os(name).filter(|value| !value.is_empty());
        match (set("NO_COLOR"), set("COLORTERM")) {
            (Some(_), _) => Self::Off,
            (None, Some(depth)) if depth == "truecolor" || depth == "24bit" => Self::TrueColour,
            (None, _) => Self::Ansi,
        }
    }
}

/// The terminal's default foreground and background, from `OSC 10` and
/// `OSC 11`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backdrop {
    Reported { fg: Rgb, bg: Rgb },
    Unknown,
}

impl Backdrop {
    pub fn from_reported(colours: Option<TerminalColours>) -> Self {
        match colours {
            Some(TerminalColours {
                foreground: fg,
                background: bg,
                ..
            }) => Self::Reported { fg, bg },
            None => Self::Unknown,
        }
    }

    pub fn tone(self) -> crate::icons::Tone {
        match self {
            Self::Reported { bg, .. } if luminance(bg) > 0.5 => crate::icons::Tone::Light,
            Self::Reported { .. } | Self::Unknown => crate::icons::Tone::Dark,
        }
    }
}

fn dim_over(fg: Rgb, bg: Rgb) -> Rgb {
    (0u8..=10)
        .map(|step| fg.mix(bg, Share::percent(50 + step * 5)))
        .find(|dim| contrast(*dim, bg) >= DIM_CONTRAST)
        .unwrap_or(fg)
}

/// WCAG 2's contrast ratio.
fn contrast(a: Rgb, b: Rgb) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn luminance(Rgb { r, g, b }: Rgb) -> f32 {
    let linear = |byte: u8| {
        let c = f32::from(byte) / 255.0;
        if c <= 0.040_45 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

fn color(colour: Colour) -> Color {
    match colour {
        Colour::Default => Color::Reset,
        Colour::Rgb(Rgb { r, g, b }) => Color::Rgb(r, g, b),
        Colour::Ansi(ansi) => match ansi {
            Ansi::Black => Color::Black,
            Ansi::Red => Color::Red,
            Ansi::Green => Color::Green,
            Ansi::Yellow => Color::Yellow,
            Ansi::Blue => Color::Blue,
            Ansi::Magenta => Color::Magenta,
            Ansi::Cyan => Color::Cyan,
            Ansi::White => Color::Gray,
            Ansi::BrightBlack => Color::DarkGray,
            Ansi::BrightRed => Color::LightRed,
            Ansi::BrightGreen => Color::LightGreen,
            Ansi::BrightYellow => Color::LightYellow,
            Ansi::BrightBlue => Color::LightBlue,
            Ansi::BrightMagenta => Color::LightMagenta,
            Ansi::BrightCyan => Color::LightCyan,
            Ansi::BrightWhite => Color::White,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FG: Rgb = Rgb {
        r: 0xf8,
        g: 0xf9,
        b: 0xe8,
    };
    const BG: Rgb = Rgb {
        r: 0x1e,
        g: 0x25,
        b: 0x28,
    };

    #[test]
    fn dim_blends_the_reported_colours_unless_configured() {
        let reported = Backdrop::Reported { fg: FG, bg: BG };
        let auto = Palette::resolve(&Theme::default(), reported, Colours::TrueColour);
        assert_eq!(auto.dim, Secondary::Colour(Color::Rgb(0x8b, 0x8f, 0x88)));
        assert_eq!(auto.accent, Color::Cyan);

        let unknown = Palette::resolve(&Theme::default(), Backdrop::Unknown, Colours::TrueColour);
        assert_eq!(unknown, Palette::DEFAULT);

        let faint = Theme {
            dim: Dim::Faint,
            ..Theme::default()
        };
        assert_eq!(
            Palette::resolve(&faint, reported, Colours::TrueColour).dim,
            Palette::DEFAULT.dim
        );

        let fixed = Theme {
            dim: Dim::Colour(Colour::Ansi(Ansi::BrightBlack)),
            ..Theme::default()
        };
        assert_eq!(
            Palette::resolve(&fixed, reported, Colours::TrueColour).dim,
            Secondary::Colour(Color::DarkGray)
        );
    }

    #[test]
    fn dim_stays_readable_on_light_and_low_contrast_themes() {
        let hex = |hex: &str| match hex.parse() {
            Ok(Colour::Rgb(rgb)) => rgb,
            other => panic!("{hex} parsed as {other:?}"),
        };
        for (theme, fg, bg) in [
            ("owner", "#f8f9e8", "#1e2528"),
            ("mocha", "#cdd6f4", "#1e1e2e"),
            ("latte", "#4c4f69", "#eff1f5"),
            ("solarized dark", "#839496", "#002b36"),
            ("solarized light", "#657b83", "#fdf6e3"),
            ("gruvbox light", "#3c3836", "#fbf1c7"),
            ("black on white", "#000000", "#ffffff"),
        ] {
            let (fg, bg) = (hex(fg), hex(bg));
            let dim = dim_over(fg, bg);
            assert!(
                contrast(dim, bg) >= DIM_CONTRAST || dim == fg,
                "{theme}: {:.2}",
                contrast(dim, bg)
            );
            assert!(contrast(fg, dim) > 1.0, "{theme}: dim is the foreground");
        }
        let (fg, bg) = (hex("#f8f9e8"), hex("#1e2528"));
        assert_eq!(
            dim_over(fg, bg),
            fg.mix(bg, Share::percent(50)),
            "dark themes keep the halfway mix"
        );
    }

    #[test]
    fn without_truecolour_dim_stays_faint() {
        let reported = Backdrop::Reported { fg: FG, bg: BG };
        let palette = Palette::resolve(&Theme::default(), reported, Colours::Ansi);
        assert_eq!(palette.dim, Palette::DEFAULT.dim);
        let fixed = Theme {
            dim: Dim::Colour(Colour::Rgb(BG)),
            ..Theme::default()
        };
        assert_eq!(
            Palette::resolve(&fixed, reported, Colours::Ansi).dim,
            Secondary::Colour(Color::Rgb(0x1e, 0x25, 0x28)),
            "a configured colour is the user's call"
        );
    }

    #[test]
    fn no_color_drops_every_colour() {
        let theme = Theme {
            accent: Colour::Rgb(FG),
            ..Theme::default()
        };
        let palette = Palette::resolve(&theme, Backdrop::Reported { fg: FG, bg: BG }, Colours::Off);
        assert_eq!(palette, Palette::MONOCHROME);
    }
}
