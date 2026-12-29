//! Compatibility layer over `vt100::Parser` for ECMA-48 sequences that
//! `egress` forwards and real terminals implement, but `vt100 0.16` ignores.

const TAB_WIDTH: u16 = 8;
const MAX_CSI_BUF: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StringKind {
    Osc,
    Other,
}

#[derive(Debug, Default)]
enum Parse {
    #[default]
    Ground,
    Escape,
    EscapeIntermediate,
    Csi(Vec<u8>),
    CsiPassthrough,
    String(StringKind),
    StringEscape(StringKind),
}

#[derive(Debug, Default)]
struct Utf8Buf {
    bytes: [u8; 4],
    len: usize,
    expected: usize,
}

impl Utf8Buf {
    fn clear(&mut self) {
        self.len = 0;
        self.expected = 0;
    }

    fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn push(&mut self, byte: u8) -> Option<char> {
        if self.len == 0 {
            let expected = match byte {
                0xc2..=0xdf => 2,
                0xe0..=0xef => 3,
                0xf0..=0xf4 => 4,
                _ => return None,
            };
            self.bytes[0] = byte;
            self.len = 1;
            self.expected = expected;
            return None;
        }
        if !(0x80..=0xbf).contains(&byte) {
            self.clear();
            return None;
        }
        self.bytes[self.len] = byte;
        self.len += 1;
        if self.len < self.expected {
            return None;
        }
        let ch = std::str::from_utf8(&self.bytes[..self.len])
            .ok()
            .and_then(|s| s.chars().next())
            .filter(|c| !c.is_control());
        self.clear();
        ch
    }
}

/// Wraps `vt100::Parser` and translates cursor/edit sequences that `vt100 0.16`
/// silently drops (`CSI I`, `CSI Z`, `CSI b`, `CSI a`, `CSI e`, ``CSI ` ``,
/// `CSI f`, `CSI s`, `CSI u`, `ESC D`, `ESC E`) into equivalents it handles.
pub struct VtParser {
    parser: vt100::Parser,
    parse: Parse,
    utf8: Utf8Buf,
    last_char: Option<char>,
    saved_csi: Option<(u16, u16)>,
}

impl VtParser {
    pub fn new(rows: u16, cols: u16, scrollback_len: usize) -> Self {
        Self {
            parser: vt100::Parser::new(rows, cols, scrollback_len),
            parse: Parse::Ground,
            utf8: Utf8Buf::default(),
            last_char: None,
            saved_csi: None,
        }
    }

    pub fn screen(&self) -> &vt100::Screen {
        self.parser.screen()
    }

    pub fn screen_mut(&mut self) -> &mut vt100::Screen {
        self.parser.screen_mut()
    }

    pub fn process(&mut self, bytes: &[u8]) {
        let mut at = 0;
        while at < bytes.len() {
            if matches!(self.parse, Parse::Ground) && self.utf8.is_empty() {
                let run = bytes[at..]
                    .iter()
                    .take_while(|b| (0x20..=0x7e).contains(*b))
                    .count();
                if run > 0 {
                    let slice = &bytes[at..at + run];
                    self.parser.process(slice);
                    self.last_char = Some(char::from(slice[run - 1]));
                    at += run;
                    continue;
                }
            }
            self.step(bytes[at]);
            at += 1;
        }
    }

    fn step(&mut self, byte: u8) {
        match std::mem::take(&mut self.parse) {
            Parse::Ground => self.ground(byte),
            Parse::Escape => self.escape(byte),
            Parse::EscapeIntermediate => self.escape_intermediate(byte),
            Parse::Csi(buf) => self.csi(buf, byte),
            Parse::CsiPassthrough => self.csi_passthrough(byte),
            Parse::String(kind) => self.string(kind, byte),
            Parse::StringEscape(kind) => self.string_escape(kind, byte),
        }
    }

    fn ground(&mut self, byte: u8) {
        match byte {
            0x1b => {
                self.utf8.clear();
                self.parse = Parse::Escape;
            }
            0x20..=0x7e => {
                self.utf8.clear();
                self.parser.process(&[byte]);
                self.last_char = Some(char::from(byte));
            }
            0x00..=0x1a | 0x1c..=0x1f | 0x7f => {
                self.utf8.clear();
                self.parser.process(&[byte]);
            }
            _ => {
                self.parser.process(&[byte]);
                if let Some(ch) = self.utf8.push(byte) {
                    self.last_char = Some(ch);
                }
            }
        }
    }

    fn escape(&mut self, byte: u8) {
        match byte {
            b'[' => self.parse = Parse::Csi(vec![0x1b, b'[']),
            b'D' => self.parser.process(b"\n"),
            b'E' => self.parser.process(b"\r\n"),
            b'c' => {
                self.parser.process(b"\x1bc");
                self.last_char = None;
                self.saved_csi = None;
            }
            b']' => {
                self.parser.process(b"\x1b]");
                self.parse = Parse::String(StringKind::Osc);
            }
            b'P' | b'X' | b'^' | b'_' => {
                self.parser.process(&[0x1b, byte]);
                self.parse = Parse::String(StringKind::Other);
            }
            0x20..=0x2f => {
                self.parser.process(&[0x1b, byte]);
                self.parse = Parse::EscapeIntermediate;
            }
            0x1b => {
                self.parser.process(b"\x1b");
                self.parse = Parse::Escape;
            }
            _ => self.parser.process(&[0x1b, byte]),
        }
    }

    fn escape_intermediate(&mut self, byte: u8) {
        self.parser.process(&[byte]);
        self.parse = match byte {
            0x20..=0x2f => Parse::EscapeIntermediate,
            0x1b => Parse::Escape,
            _ => Parse::Ground,
        };
    }

    fn csi(&mut self, mut buf: Vec<u8>, byte: u8) {
        match byte {
            0x00..=0x17 | 0x19 | 0x1c..=0x1f | 0x7f => {
                self.parser.process(&[byte]);
                self.parse = Parse::Csi(buf);
            }
            0x1b => {
                self.parser.process(&buf);
                self.parse = Parse::Escape;
            }
            b'0'..=b'9' | b';' if buf.len() < MAX_CSI_BUF => {
                buf.push(byte);
                self.parse = Parse::Csi(buf);
            }
            b'I' | b'Z' | b'b' | b'a' | b'e' | b'`' | b'f' => {
                self.translate_csi(&buf[2..], byte);
            }
            b's' if buf.len() == 2 => {
                self.saved_csi = Some(self.parser.screen().cursor_position());
            }
            b'u' if buf.len() == 2 => {
                if let Some((row, col)) = self.saved_csi {
                    let seq = format!("\x1b[{};{}H", row + 1, col + 1);
                    self.parser.process(seq.as_bytes());
                }
            }
            0x18 | 0x1a | 0x40..=0x7e => {
                buf.push(byte);
                self.parser.process(&buf);
            }
            _ => {
                buf.push(byte);
                self.parser.process(&buf);
                self.parse = Parse::CsiPassthrough;
            }
        }
    }

    fn csi_passthrough(&mut self, byte: u8) {
        match byte {
            0x1b => self.parse = Parse::Escape,
            0x18 | 0x1a | 0x40..=0x7e => self.parser.process(&[byte]),
            _ => {
                self.parser.process(&[byte]);
                self.parse = Parse::CsiPassthrough;
            }
        }
    }

    fn string(&mut self, kind: StringKind, byte: u8) {
        self.parser.process(&[byte]);
        self.parse = match byte {
            0x07 if kind == StringKind::Osc => Parse::Ground,
            0x18 | 0x1a => Parse::Ground,
            0x1b => Parse::StringEscape(kind),
            _ => Parse::String(kind),
        };
    }

    fn string_escape(&mut self, kind: StringKind, byte: u8) {
        self.parser.process(&[byte]);
        self.parse = match byte {
            b'\\' | 0x18 | 0x1a => Parse::Ground,
            0x07 if kind == StringKind::Osc => Parse::Ground,
            0x1b => Parse::StringEscape(kind),
            _ => Parse::String(kind),
        };
    }

    fn translate_csi(&mut self, raw_params: &[u8], final_byte: u8) {
        let params = parse_params(raw_params);
        match final_byte {
            b'I' => {
                let stops = param_or(&params, 0, 1);
                let (_, cols) = self.parser.screen().size();
                let last_col = cols.saturating_sub(1);
                let col = self.parser.screen().cursor_position().1.min(last_col);
                let target = (col / TAB_WIDTH)
                    .saturating_add(stops)
                    .saturating_mul(TAB_WIDTH)
                    .min(last_col);
                let seq = format!("\x1b[{}G", target + 1);
                self.parser.process(seq.as_bytes());
            }
            b'Z' => {
                let stops = param_or(&params, 0, 1);
                let (_, cols) = self.parser.screen().size();
                let last_col = cols.saturating_sub(1);
                let col = self.parser.screen().cursor_position().1.min(last_col);
                let target = if col == 0 {
                    0
                } else {
                    ((col - 1) / TAB_WIDTH)
                        .saturating_sub(stops.saturating_sub(1))
                        .saturating_mul(TAB_WIDTH)
                };
                let seq = format!("\x1b[{}G", target + 1);
                self.parser.process(seq.as_bytes());
            }
            b'b' => {
                let Some(ch) = self.last_char else {
                    return;
                };
                let (rows, cols) = self.parser.screen().size();
                let limit = usize::from(rows).saturating_mul(usize::from(cols));
                let count = usize::from(param_or(&params, 0, 1)).min(limit);
                let mut encoded = [0u8; 4];
                let bytes = ch.encode_utf8(&mut encoded).as_bytes();
                let mut repeated = Vec::with_capacity(bytes.len().saturating_mul(count));
                for _ in 0..count {
                    repeated.extend_from_slice(bytes);
                }
                self.parser.process(&repeated);
            }
            b'a' => {
                let n = param_or(&params, 0, 1);
                let seq = format!("\x1b[{n}C");
                self.parser.process(seq.as_bytes());
            }
            b'e' => {
                let n = param_or(&params, 0, 1);
                let seq = format!("\x1b[{n}B");
                self.parser.process(seq.as_bytes());
            }
            b'`' => {
                let col = param_or(&params, 0, 1);
                let seq = format!("\x1b[{col}G");
                self.parser.process(seq.as_bytes());
            }
            b'f' => {
                let row = param_or(&params, 0, 1);
                let col = param_or(&params, 1, 1);
                let seq = format!("\x1b[{row};{col}H");
                self.parser.process(seq.as_bytes());
            }
            _ => {}
        }
    }
}

fn parse_params(raw: &[u8]) -> Vec<u16> {
    if raw.is_empty() {
        return Vec::new();
    }
    raw.split(|b| *b == b';')
        .map(|part| {
            part.iter().fold(0u16, |acc, &digit| {
                acc.saturating_mul(10)
                    .saturating_add(u16::from(digit - b'0'))
            })
        })
        .collect()
}

fn param_or(params: &[u16], index: usize, default: u16) -> u16 {
    params
        .get(index)
        .copied()
        .filter(|&v| v > 0)
        .unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csi_z_and_csi_i_move_across_eight_column_tab_stops() {
        let mut p = VtParser::new(4, 110, 0);
        p.process(b"\x1b[1;101H");
        assert_eq!(p.screen().cursor_position(), (0, 100));
        p.process(b"\x1b[2Z");
        assert_eq!(p.screen().cursor_position(), (0, 88));
        p.process(b"\x1b[Z");
        assert_eq!(p.screen().cursor_position(), (0, 80));
        p.process(b"\x1b[20Z");
        assert_eq!(p.screen().cursor_position(), (0, 0));
        p.process(b"\x1b[3I");
        assert_eq!(p.screen().cursor_position(), (0, 24));
        p.process(b"\x1b[99I");
        assert_eq!(p.screen().cursor_position(), (0, 109));
    }

    #[test]
    fn csi_b_repeats_ascii_and_utf8_and_ignores_osc_payloads() {
        let mut p = VtParser::new(3, 20, 0);
        p.process(b"\x1b]8;id=1;https://example.com\x07x\x1b]8;;\x07\x1b[3b");
        assert_eq!(
            p.screen().rows(0, 20).next().as_deref().map(str::trim_end),
            Some("xxxx")
        );
        p.process(b"\r\n\xe2\x94\x80\x1b[4b");
        assert_eq!(
            p.screen().rows(0, 20).nth(1).as_deref().map(str::trim_end),
            Some("─────")
        );
        p.process(b"\x1bc\x1b[3b");
        assert_eq!(
            p.screen().rows(0, 20).next().as_deref().map(str::trim_end),
            Some("")
        );
    }

    #[test]
    fn hpr_vpr_hpa_hvp_csi_save_restore_and_esc_index_work_across_splits() {
        let mut p = VtParser::new(6, 40, 0);
        let stream = b"\x1b[2;5fA\x1b[s\x1b[3a\x1b[2eB\x1b[uC\x1b[10`D\x1bDE\x1bEF";
        for byte in stream {
            p.process(std::slice::from_ref(byte));
        }
        assert_eq!(p.screen().cell(1, 4).expect("cell").contents(), "A");
        assert_eq!(p.screen().cell(1, 5).expect("cell").contents(), "C");
        assert_eq!(p.screen().cell(3, 8).expect("cell").contents(), "B");
        assert_eq!(p.screen().cell(1, 9).expect("cell").contents(), "D");
        assert_eq!(p.screen().cell(2, 10).expect("cell").contents(), "E");
        assert_eq!(p.screen().cell(3, 0).expect("cell").contents(), "F");
    }
}
