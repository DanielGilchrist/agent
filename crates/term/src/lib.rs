mod clipboard;
mod colours;
mod commands;
mod escapes;
mod ghostty;
mod handoff;
mod hosted;
mod input;
mod pty;

pub use clipboard::{CLIPBOARD_LIMIT, CLIPBOARD_SELECTIONS, ClipboardWrite, Selections};
pub use colours::{Graphics, TerminalProbe, probe_terminal, reported as reported_colours};
pub use commands::{
    CommandsShown, Remainder, ShownCommand, ShownName, command_lines, move_stops, printable_id,
    skipped_because, stops_for, truncate_end,
};
pub use escapes::{Lines, output_lines, printable, strip_escapes};
pub use ghostty::Ghostty;
pub use handoff::{Ended, hand_over};
pub use hosted::{Hosted, HostedChild, HostedCommand, HostedExit, HostedPty, spawn_hosted};
pub use input::{CellPos, Selection, encode_key, encode_mouse};
#[cfg(any(test, feature = "testing"))]
pub use pty::wait_until;
pub use pty::{Closed, Liveness, Pumped, Terminal};

use std::num::NonZeroU16;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

pub use agent_core::size::TermSize;

#[cfg(test)]
const PATIENCE: std::time::Duration = std::time::Duration::from_secs(30);

pub fn area_size(area: Rect) -> Option<TermSize> {
    Some(TermSize {
        rows: NonZeroU16::new(area.height)?,
        cols: NonZeroU16::new(area.width)?,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MouseReporting {
    #[default]
    Off,
    /// The program asked for mouse events in SGR encoding.
    Sgr,
}

/// The terminal modes that change how input must be encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Modes {
    pub application_cursor: bool,
    pub bracketed_paste: bool,
    pub mouse: MouseReporting,
    pub cursor_visible: bool,
    pub screen: Screen,
    pub enter: EnterKey,
}

/// How Enter with a modifier is sent. A plain terminal can't tell it from
/// Enter alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EnterKey {
    #[default]
    Legacy,
    /// The program asked the kitty keyboard protocol to disambiguate keys.
    Disambiguated,
}

/// Which of a terminal's two screens a program is drawing on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Screen {
    #[default]
    Main,
    Alternate,
}

/// Parses program output into a screen. Implementations need not be `Send`:
/// a [`Terminal`] feeds its emulator on the thread that owns it.
pub trait Emulator {
    fn feed(&mut self, bytes: &[u8]);
    fn resize(&mut self, size: TermSize);
    fn modes(&self) -> Modes;
    fn render(&self, area: Rect, buf: &mut Buffer, show_cursor: bool);
    /// Adjusts the scrollback offset by `delta` (positive scrolls up into
    /// history, negative scrolls back toward the live screen) and returns the
    /// resulting offset.
    fn scroll(&mut self, delta: isize) -> usize;
    fn reset_scrollback(&mut self);
    fn selected_text(&self, selection: Selection) -> String;
}

impl<E: Emulator + ?Sized> Emulator for Box<E> {
    fn feed(&mut self, bytes: &[u8]) {
        (**self).feed(bytes);
    }

    fn resize(&mut self, size: TermSize) {
        (**self).resize(size);
    }

    fn modes(&self) -> Modes {
        (**self).modes()
    }

    fn render(&self, area: Rect, buf: &mut Buffer, show_cursor: bool) {
        (**self).render(area, buf, show_cursor);
    }

    fn scroll(&mut self, delta: isize) -> usize {
        (**self).scroll(delta)
    }

    fn reset_scrollback(&mut self) {
        (**self).reset_scrollback();
    }

    fn selected_text(&self, selection: Selection) -> String {
        (**self).selected_text(selection)
    }
}

/// Builds an emulator for a new terminal. Lets the TUI swap emulators.
pub type EmulatorFactory = fn(TermSize) -> Box<dyn Emulator>;

pub fn ghostty(size: TermSize) -> Box<dyn Emulator> {
    Box::new(Ghostty::new(size))
}
