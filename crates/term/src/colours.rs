use std::io::{IsTerminal, Write};
use std::os::fd::AsFd;
use std::time::{Duration, Instant};

use agent_core::theme::Rgb;
use nix::errno::Errno;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};

const PROBE_WAIT: Duration = Duration::from_secs(1);
const REPLY_MAX: usize = 4096;

/// Which inline graphics protocol the outer terminal supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Graphics {
    #[default]
    None,
    Kitty,
    ITerm2,
}

impl Graphics {
    pub fn supported(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// What the outer terminal reported to one startup probe: its default
/// foreground/background colours (`OSC 10`/`11`), 16-colour ANSI palette
/// (`OSC 4`), and inline graphics support.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TerminalProbe {
    pub colours: Option<(Rgb, Rgb)>,
    pub palette: Option<[Rgb; 16]>,
    pub graphics: Graphics,
}

/// Probes the controlling terminal once for default colours, ANSI palette, and
/// inline graphics support. When `no_color` is set, touches nothing and
/// returns empty capabilities.
pub fn probe_terminal(no_color: bool) -> TerminalProbe {
    if no_color {
        return TerminalProbe::default();
    }
    let stdin = std::io::stdin();
    if !stdin.is_terminal() || !std::io::stdout().is_terminal() {
        return TerminalProbe {
            colours: None,
            palette: None,
            graphics: env_graphics(),
        };
    }
    if crossterm::terminal::enable_raw_mode().is_err() {
        return TerminalProbe {
            colours: None,
            palette: None,
            graphics: env_graphics(),
        };
    }
    let reply = probe_raw();
    let _ = crossterm::terminal::disable_raw_mode();
    let colours = match (answer(&reply, b"10"), answer(&reply, b"11")) {
        (Some(foreground), Some(background)) => Some((foreground, background)),
        _ => None,
    };
    let palette = parse_palette(&reply);
    let graphics = resolve_graphics(&reply, env_graphics());
    TerminalProbe {
        colours,
        palette,
        graphics,
    }
}

/// The terminal's default foreground, background, and 16-colour ANSI palette.
pub fn reported() -> Option<(Rgb, Rgb, Option<[Rgb; 16]>)> {
    let no_color = std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty());
    let probe = probe_terminal(no_color);
    let (foreground, background) = probe.colours?;
    Some((foreground, background, probe.palette))
}

fn env_graphics() -> Graphics {
    if std::env::var_os("TMUX").is_some_and(|v| !v.is_empty()) {
        return Graphics::None;
    }
    match std::env::var("TERM_PROGRAM").ok().as_deref() {
        Some("WezTerm" | "iTerm.app") => Graphics::ITerm2,
        _ => Graphics::None,
    }
}

fn resolve_graphics(reply: &[u8], env: Graphics) -> Graphics {
    match env {
        Graphics::ITerm2 => Graphics::ITerm2,
        _ => parse_graphics(reply).unwrap_or(Graphics::None),
    }
}

fn parse_graphics(reply: &[u8]) -> Option<Graphics> {
    reply
        .windows(b"\x1b_Gi=31;OK\x1b\\".len())
        .any(|w| w == b"\x1b_Gi=31;OK\x1b\\")
        .then_some(Graphics::Kitty)
}

fn parse_palette(reply: &[u8]) -> Option<[Rgb; 16]> {
    let mut palette = [Rgb { r: 0, g: 0, b: 0 }; 16];
    for (idx, slot) in palette.iter_mut().enumerate() {
        let code = format!("4;{idx}");
        *slot = answer(reply, code.as_bytes())?;
    }
    Some(palette)
}

fn probe_raw() -> Vec<u8> {
    let mut out = std::io::stdout();
    let mut query = Vec::from(&b"\x1b]10;?\x1b\\\x1b]11;?\x1b\\"[..]);
    for idx in 0..16u8 {
        let _ = write!(query, "\x1b]4;{idx};?\x1b\\");
    }
    query.extend_from_slice(b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c");
    if out.write_all(&query).and_then(|()| out.flush()).is_err() {
        return Vec::new();
    }
    let deadline = Instant::now() + PROBE_WAIT;
    let mut reply = Vec::new();
    let mut byte = [0u8; 1];
    let stdin = std::io::stdin();
    while reply.len() < REPLY_MAX && !ends_with_attributes(&reply) {
        let left = deadline.saturating_duration_since(Instant::now());
        let Ok(wait) = PollTimeout::try_from(left) else {
            break;
        };
        let mut fds = [PollFd::new(stdin.as_fd(), PollFlags::POLLIN)];
        match poll(&mut fds, wait) {
            Ok(n) if n > 0 => {}
            Err(Errno::EINTR) => continue,
            _ => break,
        }
        match nix::unistd::read(stdin.as_fd(), &mut byte) {
            Ok(1) => reply.push(byte[0]),
            Err(Errno::EINTR) => {}
            _ => break,
        }
    }
    reply
}

fn ends_with_attributes(reply: &[u8]) -> bool {
    let Some(start) = reply.windows(3).rposition(|w| w == b"\x1b[?") else {
        return false;
    };
    match reply[start + 3..].split_last() {
        Some((b'c', params)) => params.iter().all(|b| b.is_ascii_digit() || *b == b';'),
        _ => false,
    }
}

fn answer(reply: &[u8], code: &[u8]) -> Option<Rgb> {
    let prefix = [b"\x1b]".as_slice(), code, b";rgb:"].concat();
    let start = reply.windows(prefix.len()).position(|w| w == prefix)? + prefix.len();
    let rest = &reply[start..];
    let end = rest.iter().position(|b| matches!(b, b'\x07' | b'\x1b'))?;
    let spec = std::str::from_utf8(&rest[..end]).ok()?;
    let mut channels = spec.split('/').map(channel);
    match (
        channels.next(),
        channels.next(),
        channels.next(),
        channels.next(),
    ) {
        (Some(Some(r)), Some(Some(g)), Some(Some(b)), None) => Some(Rgb { r, g, b }),
        _ => None,
    }
}

fn channel(part: &str) -> Option<u8> {
    if !(1..=4).contains(&part.len()) || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let value = u32::from_str_radix(part, 16).ok()?;
    let max = (1u32 << (4 * part.len())) - 1;
    u8::try_from((value * 255 + max / 2) / max).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_colour_answers_are_read_and_a_missing_one_is_not() {
        let reply = b"\x1b]10;rgb:e0e0/0101/ffff\x1b\\\x1b]11;rgb:0000/1010/2020\x07\x1b[?62;22c";
        assert_eq!(
            (
                answer(reply, b"10"),
                answer(reply, b"11"),
                answer(b"\x1b]10;rgb:e0e0/0101/ffff\x07", b"11")
            ),
            (
                Some(Rgb {
                    r: 0xe0,
                    g: 0x01,
                    b: 0xff
                }),
                Some(Rgb {
                    r: 0x00,
                    g: 0x10,
                    b: 0x20
                }),
                None
            )
        );
    }

    #[test]
    fn osc4_palette_answers_are_parsed_for_all_sixteen_slots() {
        let mut reply = Vec::new();
        for idx in 0..16u8 {
            let _ = write!(reply, "\x1b]4;{idx};rgb:{idx:02x}{idx:02x}/1010/2020\x1b\\");
        }
        let palette = parse_palette(&reply).expect("palette");
        assert_eq!(
            palette[0],
            Rgb {
                r: 0,
                g: 0x10,
                b: 0x20
            }
        );
        assert_eq!(
            palette[5],
            Rgb {
                r: 5,
                g: 0x10,
                b: 0x20
            }
        );
        assert_eq!(
            palette[15],
            Rgb {
                r: 15,
                g: 0x10,
                b: 0x20
            }
        );
        assert_eq!(parse_palette(b"\x1b]4;0;rgb:00/00/00\x1b\\"), None);
    }

    #[test]
    fn kitty_graphics_reply_is_detected_and_no_color_skips_probing() {
        assert_eq!(
            parse_graphics(b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22c"),
            Some(Graphics::Kitty)
        );
        assert_eq!(parse_graphics(b"\x1b[?62;22c"), None);
        assert_eq!(
            resolve_graphics(b"\x1b_Gi=31;OK\x1b\\", Graphics::ITerm2),
            Graphics::ITerm2
        );
        assert_eq!(
            resolve_graphics(b"\x1b_Gi=31;OK\x1b\\", Graphics::None),
            Graphics::Kitty
        );
        assert_eq!(
            resolve_graphics(b"\x1b[?62;22c", Graphics::None),
            Graphics::None
        );
        assert_eq!(probe_terminal(true), TerminalProbe::default());
    }
}
