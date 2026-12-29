use agent_core::theme::Rgb;
use agent_host::Colours;

/// The colours a starter passed in `FOREGROUND` and `BACKGROUND`, each six
/// hex digits. `None` when either is missing or not a colour.
pub fn from_env() -> Option<Colours> {
    Some(Colours {
        foreground: env_colour("FOREGROUND")?,
        background: env_colour("BACKGROUND")?,
    })
}

pub fn hex(colour: Rgb) -> String {
    format!("{:02x}{:02x}{:02x}", colour.r, colour.g, colour.b)
}

fn env_colour(setting: &str) -> Option<Rgb> {
    let raw = std::env::var(agent_core::command::variable(setting)).ok()?;
    let raw = raw.strip_prefix('#').unwrap_or(&raw);
    if raw.len() != 6 || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(Rgb {
        r: u8::from_str_radix(&raw[0..2], 16).ok()?,
        g: u8::from_str_radix(&raw[2..4], 16).ok()?,
        b: u8::from_str_radix(&raw[4..6], 16).ok()?,
    })
}
