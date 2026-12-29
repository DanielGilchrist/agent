//! Inline harness icons rendered over the Kitty Graphics Protocol or iTerm2
//! `OSC 1337`, with automatic fallback to `[bin]` text when unsupported.

use std::collections::HashMap;
use std::io::{self, Write};

use agent_core::ports::{HarnessIcon, HarnessId};
pub use agent_term::Graphics;

/// Columns reserved for a square harness icon (`2×1` cells).
pub const ICON_WIDTH: usize = 2;

const SYNC_ON: &[u8] = b"\x1b[?2026h";
const SYNC_OFF: &[u8] = b"\x1b[?2026l";
const SAVE_CURSOR: &[u8] = b"\x1b7";
const RESTORE_CURSOR: &[u8] = b"\x1b8";
const KITTY_CLEAR: &[u8] = b"\x1b_Ga=d,d=a,q=2\x1b\\";
const KITTY_CHUNK: usize = 4096;

/// Light or dark terminal background, used to pick monochrome icon variants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tone {
    #[default]
    Dark,
    Light,
}

/// Brightness of one rendered harness icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IconTone {
    Active,
    Dim,
}

/// Where to draw one harness icon in 0-based terminal coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconPlacement {
    pub col: u16,
    pub row: u16,
    pub harness: HarnessId,
    pub tone: IconTone,
}

struct Prepared {
    kitty_id: u32,
    b64: String,
}

/// Uploads harness icons once (on Kitty) and synchronizes their visible
/// placements after each ratatui frame flush.
pub struct IconRenderer {
    graphics: Graphics,
    prepared: HashMap<(HarnessId, IconTone), Prepared>,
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
                for icon_tone in [IconTone::Active, IconTone::Dim] {
                    let bytes = match (tone, icon_tone) {
                        (Tone::Dark, IconTone::Active) => icon.dark_active,
                        (Tone::Dark, IconTone::Dim) => icon.dark_dim,
                        (Tone::Light, IconTone::Active) => icon.light_active,
                        (Tone::Light, IconTone::Dim) => icon.light_dim,
                    };
                    prepared.insert(
                        (id.clone(), icon_tone),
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
        match self.graphics {
            Graphics::None => {}
            Graphics::Kitty => {
                if !self.last.is_empty() || self.uploaded {
                    out.write_all(KITTY_CLEAR)?;
                    out.flush()?;
                }
                self.uploaded = false;
            }
            Graphics::ITerm2 => {
                if !self.last.is_empty() {
                    out.write_all(SYNC_ON)?;
                    out.write_all(SAVE_CURSOR)?;
                    for old in &self.last {
                        write!(out, "\x1b[{};{}H  ", old.row + 1, old.col + 1)?;
                    }
                    out.write_all(RESTORE_CURSOR)?;
                    out.write_all(SYNC_OFF)?;
                    out.flush()?;
                }
            }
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
        out.write_all(SAVE_CURSOR)?;
        self.upload_kitty(out)?;
        out.write_all(KITTY_CLEAR)?;
        for (idx, place) in placements.iter().enumerate() {
            let Some(item) = self.prepared.get(&(place.harness.clone(), place.tone)) else {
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
        out.write_all(RESTORE_CURSOR)?;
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
        if placements == self.last.as_slice() {
            return Ok(());
        }
        out.write_all(SYNC_ON)?;
        out.write_all(SAVE_CURSOR)?;
        for old in &self.last {
            let still_same_spot = placements
                .iter()
                .any(|p| p.col == old.col && p.row == old.row);
            if !still_same_spot {
                write!(out, "\x1b[{};{}H  ", old.row + 1, old.col + 1)?;
            }
        }
        for place in placements {
            let Some(item) = self.prepared.get(&(place.harness.clone(), place.tone)) else {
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
        out.write_all(RESTORE_CURSOR)?;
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
                    tone: IconTone::Active,
                }],
            )
            .expect("sync");
        assert_eq!(out, b"");
    }

    #[test]
    fn kitty_uploads_once_skips_unchanged_and_reuploads_after_clear() {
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
            tone: IconTone::Active,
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

        let mut after_clear = Vec::new();
        renderer
            .sync(&mut after_clear, &placements)
            .expect("after clear");
        let text = String::from_utf8(after_clear).expect("utf8");
        assert!(
            text.contains("a=t,f=100,t=d,i=1,q=2,m=0;TEE="),
            "re-uploads after clear: {text}"
        );
    }

    #[test]
    fn iterm2_skips_unchanged_and_erases_stale_positions() {
        let id: HarnessId = "agy".parse().expect("id");
        let mut renderer = IconRenderer::new(
            Graphics::ITerm2,
            Tone::Dark,
            HashMap::from([(id.clone(), sample_icon())]),
        );
        let first = vec![IconPlacement {
            col: 1,
            row: 0,
            harness: id,
            tone: IconTone::Dim,
        }];
        let mut out = Vec::new();
        renderer.sync(&mut out, &first).expect("sync");
        let text = String::from_utf8(out).expect("utf8");
        assert!(
            text.contains(
                "\x1b[1;2H\x1b]1337;File=inline=1;width=2;height=1;preserveAspectRatio=1:REQ=\x07"
            ),
            "{text}"
        );

        let mut unchanged = Vec::new();
        renderer.sync(&mut unchanged, &first).expect("unchanged");
        assert_eq!(unchanged, b"");

        let mut erased = Vec::new();
        renderer.sync(&mut erased, &[]).expect("empty");
        let text = String::from_utf8(erased).expect("utf8");
        assert!(text.contains("\x1b[1;2H  "), "{text}");
    }
}
