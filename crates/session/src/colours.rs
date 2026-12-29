use agent_core::theme::Rgb;
use agent_host::Colours;

/// The colours a starter passed in `FOREGROUND`, `BACKGROUND`, and optionally
/// `PALETTE` (16 six-digit hex values). `None` when foreground or background
/// is missing or invalid.
pub fn from_env() -> Option<Colours> {
    Some(Colours {
        foreground: env_colour("FOREGROUND")?,
        background: env_colour("BACKGROUND")?,
        palette: palette_from_env(),
    })
}

pub fn hex(colour: Rgb) -> String {
    format!("{:02x}{:02x}{:02x}", colour.r, colour.g, colour.b)
}

pub fn palette_hex(palette: &[Rgb; 16]) -> String {
    let mut out = String::with_capacity(16 * 6);
    for colour in palette {
        out.push_str(&hex(*colour));
    }
    out
}

fn palette_from_env() -> Option<[Rgb; 16]> {
    let raw = std::env::var(agent_core::command::variable("PALETTE")).ok()?;
    if raw.len() != 16 * 6 || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut palette = [Rgb { r: 0, g: 0, b: 0 }; 16];
    for (idx, slot) in palette.iter_mut().enumerate() {
        *slot = parse_rgb(&raw[idx * 6..(idx + 1) * 6])?;
    }
    Some(palette)
}

fn env_colour(setting: &str) -> Option<Rgb> {
    let raw = std::env::var(agent_core::command::variable(setting)).ok()?;
    parse_rgb(raw.strip_prefix('#').unwrap_or(&raw))
}

fn parse_rgb(raw: &str) -> Option<Rgb> {
    if raw.len() != 6 || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(Rgb {
        r: u8::from_str_radix(&raw[0..2], 16).ok()?,
        g: u8::from_str_radix(&raw[2..4], 16).ok()?,
        b: u8::from_str_radix(&raw[4..6], 16).ok()?,
    })
}
