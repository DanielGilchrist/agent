use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::widgets::Widget;
use tui_term::widget::{Cursor, PseudoTerminal};

use crate::compat::VtParser;
use crate::{Emulator, KittyFlags, Modes, MouseReporting, Screen, TermSize};

const SCROLLBACK: usize = 10_000;

pub struct Vt100(VtParser, KittyFlags);

impl Vt100 {
    pub fn new(size: TermSize) -> Self {
        Self(
            VtParser::new(size.rows.get(), size.cols.get(), SCROLLBACK),
            KittyFlags::default(),
        )
    }
}

impl Emulator for Vt100 {
    fn feed(&mut self, bytes: &[u8]) {
        self.0.process(bytes);
        self.1.feed(bytes);
    }

    fn resize(&mut self, size: TermSize) {
        self.0
            .screen_mut()
            .set_size(size.rows.get(), size.cols.get());
    }

    fn modes(&self) -> Modes {
        let screen = self.0.screen();
        let reporting = screen.mouse_protocol_mode() != vt100::MouseProtocolMode::None;
        let sgr = screen.mouse_protocol_encoding() == vt100::MouseProtocolEncoding::Sgr;
        Modes {
            application_cursor: screen.application_cursor(),
            bracketed_paste: screen.bracketed_paste(),
            mouse: if reporting && sgr {
                MouseReporting::Sgr
            } else {
                MouseReporting::Off
            },
            cursor_visible: !screen.hide_cursor(),
            screen: if screen.alternate_screen() {
                Screen::Alternate
            } else {
                Screen::Main
            },
            keyboard_flags: self.1.current(),
        }
    }

    fn render(&self, area: Rect, buf: &mut Buffer, show_cursor: bool) {
        let mut cursor = Cursor::default();
        if !show_cursor || self.0.screen().scrollback() > 0 {
            cursor.hide();
        }
        PseudoTerminal::new(self.0.screen())
            .cursor(cursor)
            .render(area, buf);
    }

    fn scroll(&mut self, delta: isize) -> usize {
        let next = self.0.screen().scrollback().saturating_add_signed(delta);
        self.0.screen_mut().set_scrollback(next);
        self.0.screen().scrollback()
    }

    fn reset_scrollback(&mut self) {
        self.0.screen_mut().set_scrollback(0);
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU16;

    use super::*;

    fn size(rows: u16, cols: u16) -> TermSize {
        TermSize {
            rows: NonZeroU16::new(rows).expect("non-zero"),
            cols: NonZeroU16::new(cols).expect("non-zero"),
        }
    }

    #[test]
    fn csi_z_backward_tab_moves_cursor_to_previous_tab_stops_without_wrapping() {
        let mut vt = Vt100::new(size(6, 110));
        // Reproduces agy's ultraviolet redraw: write up to col 100, LF, CSI 2 Z
        // (back 2 tab stops: 100 -> 96 -> 88), then write 12 chars ending at col 100.
        vt.feed(b"\x1b[1;72Hcrates/core/src/ports.rs:1399\n\x1b[2Z.rs](file://");
        assert_eq!(vt.0.screen().cursor_position(), (1, 100));
        assert_eq!(
            vt.0.screen().rows(0, 110).nth(1).as_deref().map(str::trim),
            Some(".rs](file://")
        );
        assert_eq!(
            vt.0.screen().rows(0, 110).nth(2).as_deref().map(str::trim),
            Some("")
        );
    }
}
