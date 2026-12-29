//! Inline harness icons rendered over the Kitty Graphics Protocol or iTerm2
//! `OSC 1337`, with automatic fallback to `[bin]` text when unsupported.

use std::collections::HashMap;
use std::io::{self, Write};

use agent_core::ports::{HarnessIcon, HarnessId};

/// Columns reserved for a square harness icon (`2×1` cells).
pub const ICON_WIDTH: usize = 2;

const SYNC_ON: &[u8] = b"\x1b[?2026h";
const SYNC_OFF: &[u8] = b"\x1b[?2026l";
const KITTY_CLEAR: &[u8] = b"\x1b_Ga=d,d=a,q=2\x1b\\";
const KITTY_CHUNK: usize = 4096;

/// Which inline graphics protocol the terminal supports.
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

/// Light or dark terminal background, used to pick monochrome icon variants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tone {
    #[default]
    Dark,
    Light,
}

/// Where to draw one harness icon in 0-based terminal coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconPlacement {
    pub col: u16,
    pub row: u16,
    pub harness: HarnessId,
    pub exited: bool,
}

struct Prepared {
    kitty_id: u32,
    b64: String,
}

/// Uploads harness icons once (on Kitty) and synchronizes their visible
/// placements after each ratatui frame flush.
pub struct IconRenderer {
    graphics: Graphics,
    prepared: HashMap<(HarnessId, bool), Prepared>,
    uploaded: bool,
    last: Vec<IconPlacement>,
}

impl IconRenderer {
    pub fn new(graphics: Graphics, tone: Tone, icons: HashMap<HarnessId, HarnessIcon>) -> Self {
        let mut prepared = HashMap::new();
        let mut next_id = 1u32;
        if graphics.supported() {
            let mut entries: Vec<_> = icons.into_iter().collect();
            entries.sort_by(|(a, _), (b, _)| a.as_str().cmp(b.as_str()));
            for (id, icon) in entries {
                for exited in [false, true] {
                    let bytes = match (tone, exited) {
                        (Tone::Dark, false) => icon.dark_active,
                        (Tone::Dark, true) => icon.dark_dim,
                        (Tone::Light, false) => icon.light_active,
                        (Tone::Light, true) => icon.light_dim,
                    };
                    prepared.insert(
                        (id.clone(), exited),
                        Prepared {
                            kitty_id: next_id,
                            b64: crate::base64(bytes),
                        },
                    );
                    next_id += 1;
                }
            }
        }
        Self {
            graphics,
            prepared,
            uploaded: false,
            last: Vec::new(),
        }
    }

    pub fn sync(&mut self, out: &mut impl Write, placements: &[IconPlacement]) -> io::Result<()> {
        match self.graphics {
            Graphics::None => Ok(()),
            Graphics::Kitty => self.sync_kitty(out, placements),
            Graphics::ITerm2 => self.sync_iterm2(out, placements),
        }
    }

    pub fn clear(&mut self, out: &mut impl Write) -> io::Result<()> {
        if self.graphics == Graphics::Kitty && !self.last.is_empty() {
            out.write_all(KITTY_CLEAR)?;
            out.flush()?;
        }
        self.last.clear();
        Ok(())
    }

    fn upload_kitty(&mut self, out: &mut impl Write) -> io::Result<()> {
        if self.uploaded {
            return Ok(());
        }
        let mut items: Vec<_> = self.prepared.values().collect();
        items.sort_by_key(|p| p.kitty_id);
        for item in items {
            let bytes = item.b64.as_bytes();
            let total = bytes.len().div_ceil(KITTY_CHUNK).max(1);
            for (idx, chunk) in bytes.chunks(KITTY_CHUNK).enumerate() {
                let more = u8::from(idx + 1 < total);
                let chunk_str = std::str::from_utf8(chunk).unwrap_or("");
                if idx == 0 {
                    write!(
                        out,
                        "\x1b_Ga=t,f=100,t=d,i={},q=2,m={more};{chunk_str}\x1b\\",
                        item.kitty_id
                    )?;
                } else {
                    write!(out, "\x1b_Gm={more};{chunk_str}\x1b\\")?;
                }
            }
        }
        self.uploaded = true;
        Ok(())
    }

    fn sync_kitty(&mut self, out: &mut impl Write, placements: &[IconPlacement]) -> io::Result<()> {
        if placements == self.last.as_slice() {
            return Ok(());
        }
        out.write_all(SYNC_ON)?;
        self.upload_kitty(out)?;
        out.write_all(KITTY_CLEAR)?;
        for (idx, place) in placements.iter().enumerate() {
            let Some(item) = self.prepared.get(&(place.harness.clone(), place.exited)) else {
                continue;
            };
            let pid = idx + 1;
            write!(
                out,
                "\x1b[{};{}H\x1b_Ga=p,i={},p={pid},c={ICON_WIDTH},r=1,C=1,q=2\x1b\\",
                place.row + 1,
                place.col + 1,
                item.kitty_id,
            )?;
        }
        out.write_all(SYNC_OFF)?;
        out.flush()?;
        self.last.clear();
        self.last.extend_from_slice(placements);
        Ok(())
    }

    fn sync_iterm2(
        &mut self,
        out: &mut impl Write,
        placements: &[IconPlacement],
    ) -> io::Result<()> {
        if placements.is_empty() {
            self.last.clear();
            return Ok(());
        }
        out.write_all(SYNC_ON)?;
        for place in placements {
            let Some(item) = self.prepared.get(&(place.harness.clone(), place.exited)) else {
                continue;
            };
            write!(
                out,
                "\x1b[{};{}H\x1b]1337;File=inline=1;width={ICON_WIDTH};height=1;preserveAspectRatio=1:{}\x07",
                place.row + 1,
                place.col + 1,
                item.b64,
            )?;
        }
        out.write_all(SYNC_OFF)?;
        out.flush()?;
        self.last.clear();
        self.last.extend_from_slice(placements);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_icon() -> HarnessIcon {
        HarnessIcon {
            dark_active: b"DA",
            dark_dim: b"DD",
            light_active: b"LA",
            light_dim: b"LD",
        }
    }

    #[test]
    fn none_graphics_writes_nothing() {
        let id: HarnessId = "agy".parse().expect("id");
        let mut renderer = IconRenderer::new(
            Graphics::None,
            Tone::Dark,
            HashMap::from([(id.clone(), sample_icon())]),
        );
        let mut out = Vec::new();
        renderer
            .sync(
                &mut out,
                &[IconPlacement {
                    col: 4,
                    row: 2,
                    harness: id,
                    exited: false,
                }],
            )
            .expect("sync");
        assert_eq!(out, b"");
    }

    #[test]
    fn kitty_uploads_once_and_skips_unchanged_frames() {
        let id: HarnessId = "agy".parse().expect("id");
        let mut renderer = IconRenderer::new(
            Graphics::Kitty,
            Tone::Light,
            HashMap::from([(id.clone(), sample_icon())]),
        );
        let placements = vec![IconPlacement {
            col: 4,
            row: 2,
            harness: id,
            exited: false,
        }];
        let mut first = Vec::new();
        renderer.sync(&mut first, &placements).expect("first");
        let text = String::from_utf8(first).expect("utf8");
        assert!(text.contains("a=t,f=100,t=d,i=1,q=2,m=0;TEE="), "{text}");
        assert!(
            text.contains("\x1b[3;5H\x1b_Ga=p,i=1,p=1,c=2,r=1,C=1,q=2\x1b\\"),
            "{text}"
        );

        let mut second = Vec::new();
        renderer.sync(&mut second, &placements).expect("second");
        assert_eq!(second, b"");

        let mut cleared = Vec::new();
        renderer.clear(&mut cleared).expect("clear");
        assert_eq!(cleared, KITTY_CLEAR);
    }

    #[test]
    fn iterm2_writes_osc_1337_inline_image() {
        let id: HarnessId = "agy".parse().expect("id");
        let mut renderer = IconRenderer::new(
            Graphics::ITerm2,
            Tone::Dark,
            HashMap::from([(id.clone(), sample_icon())]),
        );
        let mut out = Vec::new();
        renderer
            .sync(
                &mut out,
                &[IconPlacement {
                    col: 1,
                    row: 0,
                    harness: id,
                    exited: true,
                }],
            )
            .expect("sync");
        let text = String::from_utf8(out).expect("utf8");
        assert!(
            text.contains(
                "\x1b[1;2H\x1b]1337;File=inline=1;width=2;height=1;preserveAspectRatio=1:REQ=\x07"
            ),
            "{text}"
        );
    }
}
