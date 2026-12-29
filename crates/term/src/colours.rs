use std::io::{IsTerminal, Write};
use std::os::fd::AsFd;
use std::time::{Duration, Instant};

use agent_core::theme::Rgb;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};

const PROBE_WAIT: Duration = Duration::from_secs(1);
const REPLY_MAX: usize = 1024;

/// The terminal's default foreground and background, from `OSC 10` and
/// `OSC 11`. `None` when either answer is missing.
pub fn reported() -> Option<(Rgb, Rgb)> {
    let stdin = std::io::stdin();
    if !stdin.is_terminal() || !std::io::stdout().is_terminal() {
        return None;
    }
    if crossterm::terminal::enable_raw_mode().is_err() {
        return None;
    }
    let found = probe();
    let _ = crossterm::terminal::disable_raw_mode();
    found
}

fn probe() -> Option<(Rgb, Rgb)> {
    let mut out = std::io::stdout();
    if out
        .write_all(b"\x1b]10;?\x1b\\\x1b]11;?\x1b\\\x1b[c")
        .and_then(|()| out.flush())
        .is_err()
    {
        return None;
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
            _ => break,
        }
        match nix::unistd::read(stdin.as_fd(), &mut byte) {
            Ok(1) => reply.push(byte[0]),
            _ => break,
        }
    }
    match (answer(&reply, b"10"), answer(&reply, b"11")) {
        (Some(foreground), Some(background)) => Some((foreground, background)),
        _ => None,
    }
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
}
