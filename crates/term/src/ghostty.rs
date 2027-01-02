use std::cell::RefCell;

use libghostty_vt::error::Result;
use libghostty_vt::fmt::{Format, Formatter};
use libghostty_vt::key::KittyKeyFlags;
use libghostty_vt::mode::Mode;
use libghostty_vt::point::{Coordinate, Point};
use libghostty_vt::render::{CellIteration, CellIterator, RenderState, RowIterator};
use libghostty_vt::screen::CellContentTag;
use libghostty_vt::style::{StyleColor, Underline};
use libghostty_vt::terminal::ScrollViewport;
use libghostty_vt::{Terminal, screen, selection};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

use crate::{CellPos, Emulator, EnterKey, Modes, MouseReporting, Screen, Selection, TermSize};

const SCROLLBACK_LINES: usize = 10_000;

pub struct Ghostty {
    terminal: Terminal<'static>,
    /// A draw only has `&self`, and reading a frame needs these mutable.
    painter: RefCell<Painter>,
}

struct Painter {
    state: RenderState<'static>,
    rows: RowIterator<'static>,
    cells: CellIterator<'static>,
}

impl Ghostty {
    /// # Panics
    ///
    /// When memory runs out, the one way the library can fail here.
    pub fn new(size: TermSize) -> Self {
        Self::build(size).expect("memory for a terminal")
    }

    fn build(size: TermSize) -> Result<Self> {
        let mut terminal = Terminal::new(size.cols.get(), size.rows.get())?;
        terminal.set_scrollback_max_bytes(Some(usize::MAX))?;
        terminal.set_scrollback_max_lines(Some(SCROLLBACK_LINES))?;
        Ok(Self {
            terminal,
            painter: RefCell::new(Painter {
                state: RenderState::new()?,
                rows: RowIterator::new()?,
                cells: CellIterator::new()?,
            }),
        })
    }

    fn read_modes(&self) -> Result<Modes> {
        let terminal = &self.terminal;
        let sgr = terminal.mode(Mode::SGR_MOUSE)?;
        Ok(Modes {
            application_cursor: terminal.mode(Mode::DECCKM)?,
            bracketed_paste: terminal.mode(Mode::BRACKETED_PASTE)?,
            mouse: if sgr && terminal.is_mouse_tracking()? {
                MouseReporting::Sgr
            } else {
                MouseReporting::Off
            },
            cursor_visible: terminal.is_cursor_visible()?,
            screen: match terminal.active_screen()? {
                screen::Screen::Primary => Screen::Main,
                screen::Screen::Alternate => Screen::Alternate,
            },
            enter: if terminal
                .kitty_keyboard_flags()?
                .contains(KittyKeyFlags::DISAMBIGUATE)
            {
                EnterKey::Disambiguated
            } else {
                EnterKey::Legacy
            },
        })
    }

    fn rows_from_bottom(&self) -> Result<usize> {
        let bar = self.terminal.scrollbar()?;
        let below = bar.total.saturating_sub(bar.offset + bar.len);
        Ok(usize::try_from(below).unwrap_or(usize::MAX))
    }

    fn text_between(&self, selected: Selection) -> Result<String> {
        let (rows, cols) = (self.terminal.rows()?, self.terminal.cols()?);
        let at = |cell: CellPos| {
            self.terminal.grid_ref(Point::Viewport(Coordinate {
                x: (cell.col.get() - 1).min(cols - 1),
                y: u32::from((cell.row.get() - 1).min(rows - 1)),
            }))
        };
        let (start, end) = (at(selected.start())?, at(selected.end())?);
        let text = Formatter::new(&self.terminal)?
            .set_format(Format::Plain)?
            .set_unwrap(true)?
            .set_selection(Some(selection::Selection::new(
                &self.terminal,
                start,
                end,
                false,
            )))?
            .format_alloc(None)?
            .to_vec();
        Ok(String::from_utf8_lossy(&text).into_owned())
    }
}

impl Painter {
    fn paint(
        &mut self,
        terminal: &Terminal<'static>,
        area: Rect,
        buf: &mut Buffer,
        show_cursor: bool,
    ) -> Result<()> {
        let snapshot = self.state.update(terminal)?;
        let mut text = String::new();
        let mut rows = self.rows.update(&snapshot)?;
        for y in area.top()..area.bottom() {
            let Some(row) = rows.next() else {
                break;
            };
            let mut cells = self.cells.update(row)?;
            for x in area.left()..area.right() {
                let Some(cell) = cells.next() else {
                    break;
                };
                cell.graphemes_utf8(&mut text)?;
                let target = &mut buf[(x, y)];
                if !text.is_empty() {
                    target.set_symbol(&text);
                }
                target.set_style(style_of(cell)?);
            }
        }
        let cursor = snapshot.cursor()?;
        let shown = show_cursor && cursor.visible && terminal.viewport_active()?;
        let Some(at) = cursor.viewport.filter(|_| shown) else {
            return Ok(());
        };
        let (x, y) = (
            area.x.saturating_add(at.x - u16::from(at.at_wide_tail)),
            area.y.saturating_add(at.y),
        );
        if x < area.right() && y < area.bottom() {
            let under = &mut buf[(x, y)];
            if under.symbol() == " " {
                under
                    .set_symbol("█")
                    .set_style(Style::new().fg(Color::Gray));
            } else {
                under.set_style(Style::new().add_modifier(Modifier::REVERSED));
            }
        }
        Ok(())
    }
}

fn style_of(cell: &CellIteration<'_, '_>) -> Result<Style> {
    let raw = cell.raw_cell()?;
    let style = cell.style()?;
    let background = match raw.content_tag()? {
        CellContentTag::BgColorPalette => StyleColor::Palette(raw.bg_color_palette()?),
        CellContentTag::BgColorRgb => StyleColor::Rgb(raw.bg_rgb_color()?),
        CellContentTag::Codepoint | CellContentTag::CodepointGrapheme => style.bg_color,
    };
    let modifiers = [
        (style.bold, Modifier::BOLD),
        (style.faint, Modifier::DIM),
        (style.italic, Modifier::ITALIC),
        (style.underline != Underline::None, Modifier::UNDERLINED),
        (style.inverse, Modifier::REVERSED),
        (style.invisible, Modifier::HIDDEN),
        (style.strikethrough, Modifier::CROSSED_OUT),
    ]
    .into_iter()
    .filter_map(|(on, modifier)| on.then_some(modifier))
    .collect();
    Ok(Style::reset()
        .fg(colour(style.fg_color))
        .bg(colour(background))
        .add_modifier(modifiers))
}

fn colour(colour: StyleColor) -> Color {
    match colour {
        StyleColor::None => Color::Reset,
        StyleColor::Palette(index) => Color::Indexed(index.0),
        StyleColor::Rgb(rgb) => Color::Rgb(rgb.r, rgb.g, rgb.b),
    }
}

/// These fail only when memory runs out. A frame is then drawn in part or
/// with the modes a terminal starts with, and the next one tries again.
impl Emulator for Ghostty {
    fn feed(&mut self, bytes: &[u8]) {
        self.terminal.vt_write(bytes);
    }

    fn resize(&mut self, size: TermSize) {
        let _ = self.terminal.resize(size.cols.get(), size.rows.get(), 0, 0);
    }

    fn modes(&self) -> Modes {
        self.read_modes().unwrap_or_default()
    }

    fn render(&self, area: Rect, buf: &mut Buffer, show_cursor: bool) {
        let _ = self
            .painter
            .borrow_mut()
            .paint(&self.terminal, area, buf, show_cursor);
    }

    fn scroll(&mut self, delta: isize) -> usize {
        let _ = self
            .terminal
            .scroll_viewport(ScrollViewport::Delta(delta.saturating_neg()));
        self.rows_from_bottom().unwrap_or(0)
    }

    fn reset_scrollback(&mut self) {
        let _ = self.terminal.scroll_viewport(ScrollViewport::Bottom);
    }

    fn selected_text(&self, selection: Selection) -> String {
        self.text_between(selection).unwrap_or_default()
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

    fn cell(col: u16, row: u16) -> CellPos {
        CellPos {
            col: NonZeroU16::new(col).expect("non-zero"),
            row: NonZeroU16::new(row).expect("non-zero"),
        }
    }

    fn fed(rows: u16, cols: u16, bytes: &[u8]) -> Ghostty {
        let mut terminal = Ghostty::new(size(rows, cols));
        terminal.feed(bytes);
        terminal
    }

    fn drawn(terminal: &Ghostty, rows: u16, cols: u16) -> Buffer {
        let area = Rect::new(0, 0, cols, rows);
        let mut buf = Buffer::empty(area);
        terminal.render(area, &mut buf, true);
        buf
    }

    fn line(buf: &Buffer, y: u16) -> String {
        (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
    }

    #[test]
    fn selected_text_reads_single_reversed_multiline_and_wrapped_ranges() {
        let terminal = fed(5, 10, b"hello\r\nworld\r\nabcdefghijkl");
        let text = |from, to| terminal.selected_text(Selection::new(from, to));
        assert_eq!(text(cell(1, 1), cell(5, 1)), "hello");
        assert_eq!(text(cell(5, 1), cell(1, 1)), "hello");
        assert_eq!(text(cell(3, 1), cell(3, 2)), "llo\nwor");
        assert_eq!(text(cell(1, 3), cell(2, 4)), "abcdefghijkl");
        assert_eq!(text(cell(1, 1), cell(99, 1)), "hello");
    }

    #[test]
    fn selected_text_takes_a_wide_character_from_either_half() {
        let terminal = fed(2, 10, "日本x".as_bytes());
        let text = |from, to| terminal.selected_text(Selection::new(from, to));
        assert_eq!(text(cell(2, 1), cell(3, 1)), "日本");
        assert_eq!(text(cell(1, 1), cell(5, 1)), "日本x");
    }

    #[test]
    fn a_backward_tab_stops_at_earlier_tab_stops_on_the_same_row() {
        // How agy redraws: column 100, a line feed, two tab stops back to 88,
        // then twelve characters.
        let terminal = fed(
            6,
            110,
            b"\x1b[1;72Hcrates/core/src/ports.rs:1399\n\x1b[2Z.rs](file://",
        );
        let buf = drawn(&terminal, 6, 110);
        assert_eq!(
            line(&buf, 1).trim_end_matches(['█', ' ']),
            format!("{:88}.rs](file://", "")
        );
        assert_eq!(line(&buf, 2).trim(), "");
    }

    #[test]
    fn a_cell_is_drawn_with_its_colours_and_attributes() {
        let terminal = fed(
            3,
            12,
            b"\x1b[1;3;4;31;48;2;1;2;3ma\x1b[0m\x1b[2;7;9mb\x1b[0m\r\n\x1b[44m\x1b[2K\x1b[0m",
        );
        let buf = drawn(&terminal, 3, 12);
        assert_eq!(
            (buf[(0, 0)].fg, buf[(0, 0)].bg, buf[(0, 0)].modifier),
            (
                Color::Indexed(1),
                Color::Rgb(1, 2, 3),
                Modifier::BOLD | Modifier::ITALIC | Modifier::UNDERLINED
            )
        );
        assert_eq!(
            buf[(1, 0)].modifier,
            Modifier::DIM | Modifier::REVERSED | Modifier::CROSSED_OUT
        );
        assert_eq!(buf[(5, 1)].bg, Color::Indexed(4), "an erased cell");
    }

    #[test]
    fn a_wide_character_is_drawn_in_its_first_cell_only() {
        let buf = drawn(&fed(1, 6, "日x".as_bytes()), 1, 6);
        assert_eq!(buf[(0, 0)].symbol(), "日");
        assert_eq!(buf[(1, 0)].symbol(), " ");
        assert_eq!(buf[(2, 0)].symbol(), "x");
    }

    #[test]
    fn the_cursor_inverts_what_it_is_on_and_is_a_block_on_an_empty_cell() {
        let buf = drawn(&fed(1, 5, b"ab"), 1, 5);
        assert_eq!((buf[(2, 0)].symbol(), buf[(2, 0)].fg), ("█", Color::Gray));
        let buf = drawn(&fed(1, 5, b"ab\x1b[1G"), 1, 5);
        assert_eq!(buf[(0, 0)].symbol(), "a");
        assert!(buf[(0, 0)].modifier.contains(Modifier::REVERSED));
        let buf = drawn(&fed(1, 5, b"ab\x1b[?25l"), 1, 5);
        assert_eq!(line(&buf, 0), "ab   ");
    }

    #[test]
    fn scrolling_goes_back_through_history_and_hides_the_cursor_until_the_bottom() {
        let mut terminal = fed(2, 6, b"1\r\n2\r\n3\r\n4");
        assert_eq!(terminal.scroll(1), 1);
        let buf = drawn(&terminal, 2, 6);
        assert_eq!((line(&buf, 0).trim(), line(&buf, 1).trim()), ("2", "3"));
        assert_eq!(terminal.scroll(isize::MAX), 2);
        assert_eq!(line(&drawn(&terminal, 2, 6), 0).trim(), "1");
        assert_eq!(terminal.scroll(-1), 1);
        terminal.reset_scrollback();
        assert_eq!(line(&drawn(&terminal, 2, 6), 1), "4█    ");
    }

    #[test]
    fn a_screen_larger_or_smaller_than_the_area_draws_what_fits() {
        let terminal = fed(3, 8, b"abcdefgh\r\n2\r\n3");
        assert_eq!(line(&drawn(&terminal, 1, 4), 0), "abcd");
        assert_eq!(line(&drawn(&terminal, 5, 12), 0), "abcdefgh    ");
    }

    #[test]
    fn modes_are_what_the_program_last_set() {
        assert_eq!(
            fed(2, 6, b"").modes(),
            Modes {
                cursor_visible: true,
                ..Modes::default()
            }
        );
        let asked = b"\x1b[?1h\x1b[?2004h\x1b[?1000h\x1b[?1006h\x1b[?25l\x1b[?1049h\x1b[>5u";
        assert_eq!(
            fed(2, 6, asked).modes(),
            Modes {
                application_cursor: true,
                bracketed_paste: true,
                mouse: MouseReporting::Sgr,
                cursor_visible: false,
                screen: Screen::Alternate,
                enter: EnterKey::Disambiguated,
            }
        );
        let taken_back = [&asked[..], b"\x1b[<u\x1b[?1000l"].concat();
        let modes = fed(2, 6, &taken_back).modes();
        assert_eq!(
            (modes.enter, modes.mouse),
            (EnterKey::Legacy, MouseReporting::Off)
        );
    }
}
