use std::num::{NonZeroU16, NonZeroU64};

use agent_core::size::TermSize;
use agent_host::{Colours, Scrollback, Style};
use libghostty_vt::error::Error;
use libghostty_vt::fmt::{Extras, Format, Formatter};
use libghostty_vt::grid_ref::GridRef;
use libghostty_vt::point::{Coordinate, Point};
use libghostty_vt::screen::{CellWide, Screen as Showing};
use libghostty_vt::selection::Selection;
use libghostty_vt::snapshot::Decoder;
use libghostty_vt::{Terminal, TerminalView, effect, mode};

use crate::answer::{Facts, ReportedCursor, reply};
use crate::egress::{Asked, Mode};
use crate::ledger::{ALTERNATE_SCREEN_MODES, Ledger};

/// How much scrollback a host keeps, in bytes, so the cost doesn't depend
/// on the width of the owner's terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScrollbackCap(NonZeroU64);

impl ScrollbackCap {
    pub const DEFAULT: Self = Self(NonZeroU64::MIN.saturating_add(32 * 1024 * 1024 - 1));

    pub fn bytes(bytes: NonZeroU64) -> Self {
        Self(bytes)
    }

    fn get(self) -> usize {
        usize::try_from(self.0.get()).unwrap_or(usize::MAX)
    }
}

type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct ScreenError(#[from] Error);

/// The host's own terminal screen, fed everything the program prints. A
/// different emulator replaces [`GhosttyScreen`] behind it, so everything
/// the host needs from an emulator is here: what to send a client that
/// attaches, and what a snapshot prints.
pub(crate) trait Screen {
    /// Takes what the program printed once the egress parser had read it,
    /// which is what the clients are shown, and returns what a terminal would
    /// answer to the queries that were in it, to be typed back into the
    /// program. `asked` says how many bytes of `cleaned` came before each
    /// query, in order, so a reply reads the screen as it was at that point
    /// and not at the end of the chunk. `colours` are the owner's, for the
    /// queries about them. All of `cleaned` is taken even when a query
    /// couldn't be answered, and then none of the replies are given.
    fn feed(
        &mut self,
        cleaned: &[u8],
        asked: &[Asked],
        colours: Option<Colours>,
    ) -> Result<Vec<u8>, ScreenError>;
    fn resize(&mut self, size: TermSize) -> Result<(), ScreenError>;
    /// Whether the program is between the start and end of a synchronized
    /// update, so a replay now would show half a frame.
    fn synchronized(&self) -> Result<bool, ScreenError>;
    /// Bytes that rebuild this screen on a terminal that has never seen it.
    fn replay(&self) -> Result<Vec<u8>, ScreenError>;
    /// Styled text rows for people: the screen, or its scrollback too.
    fn dump(&self, scrollback: Scrollback, style: Style) -> Result<Vec<u8>, ScreenError>;
}

const PEN: Extras = Extras::STYLE
    .union(Extras::HYPERLINK)
    .union(Extras::CHARSETS);

const PLAIN_PEN: &[u8] = b"\x1b[0m\x0f\x1b(B\x1b]8;;\x1b\\";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cursor {
    Shown,
    Saved,
}

/// What the terminal answered, which only [`GhosttyScreen::reported_cursor`]
/// asks for. Queries never reach it, since the egress parser takes them out.
#[derive(Default)]
struct Answers(Vec<u8>);

impl effect::OnPtyWrite for Answers {
    fn on_pty_write(&mut self, _terminal: &TerminalView<'_>, data: &[u8]) {
        self.0.extend_from_slice(data);
    }
}

/// Levels of kitty keyboard flags Ghostty keeps for each screen.
const KITTY_LEVELS: usize = 8;

/// The level of `modifyOtherKeys` that Ghostty tracks.
const MODIFY_OTHER_KEYS: u16 = 2;

/// Ghostty's terminal, plus a [`Ledger`] for what it can't be asked: the order
/// modes were set in, and the levels of `modifyOtherKeys` it doesn't track.
pub(crate) struct GhosttyScreen {
    terminal: Terminal<'static>,
    ledger: Ledger,
}

impl GhosttyScreen {
    pub fn new(size: TermSize, scrollback: ScrollbackCap) -> Result<Self, ScreenError> {
        let mut terminal = Terminal::new(size.cols.get(), size.rows.get())?;
        terminal.set_scrollback_max_bytes(Some(scrollback.get()))?;
        terminal
            .register_effects(Answers::default())?
            .with_on_pty_write()?;
        Ok(Self {
            terminal,
            ledger: Ledger::new(),
        })
    }

    fn answer(&mut self, asked: Asked, colours: Option<Colours>) -> Result<Option<Vec<u8>>> {
        let facts = Facts {
            cursor: reported_cursor(&mut self.terminal)?,
            size: self.size()?,
            keyboard_flags: self.terminal.kitty_keyboard_flags()?.bits().into(),
            modes: &self.modes()?,
            colours,
        };
        Ok(reply(asked.query, &facts))
    }

    fn take(&mut self, bytes: &[u8]) {
        self.ledger.feed(bytes);
        self.terminal.vt_write(bytes);
    }

    /// The main screen as it will be once the program leaves the alternate
    /// one.
    fn main_screen(&self) -> Result<Vec<u8>> {
        let mut main = copy_of(&self.terminal)?;
        main.vt_write(b"\x1b[?1049l\x1b7");
        let mut out = start_of(&main)?;
        out.extend(contents(&main, Extras::NONE, Trim::Nothing)?);
        out.extend(cursor(&main, Cursor::Saved)?);
        out.extend(kitty_stack(&main)?);
        Ok(out)
    }

    fn size(&self) -> Result<TermSize> {
        let non_zero = |cells| NonZeroU16::new(cells).ok_or(Error::InvalidValue);
        Ok(TermSize {
            rows: non_zero(self.terminal.rows()?)?,
            cols: non_zero(self.terminal.cols()?)?,
        })
    }

    /// The private modes that are not as a terminal starts.
    fn modes(&self) -> Result<Vec<Mode>> {
        let mut modes = Vec::new();
        for mode in Mode::ALL {
            if is_set(&self.terminal, mode)? != mode.starts_on() {
                modes.push(mode);
            }
        }
        Ok(modes)
    }

    /// What sets `extras`, without the contents.
    fn setting(&self, extras: Extras) -> Result<Vec<u8>> {
        let mut copy = copy_of(&self.terminal)?;
        copy.vt_write(b"\x1b[0m\x1b[2J\x1b[3J");
        contents(&copy, extras, Trim::Blanks)
    }

    /// A level Ghostty doesn't track is sent even after a soft reset, which the
    /// ledger doesn't forget for.
    fn modify_other_keys(&self) -> Result<Vec<u8>> {
        match self.ledger.modify_other_keys() {
            None => Ok(Vec::new()),
            Some(MODIFY_OTHER_KEYS) => self.setting(Extras::KEYBOARD),
            Some(level) => Ok(format!("\x1b[>4;{level}m").into_bytes()),
        }
    }
}

/// What puts a cursor in place. The saved one goes before the scroll region,
/// which it can be outside of. It is read from a copy with nothing else on it,
/// emptied with a plain pen, since erasing paints with the pen.
fn cursor(terminal: &Terminal<'_>, which: Cursor) -> Result<Vec<u8>> {
    let mut copy = copy_of(terminal)?;
    if which == Cursor::Shown {
        copy.vt_write(b"\x1b7");
    }
    copy.vt_write(b"\x1b[0m\x1b[2J\x1b[3J\x1b8");
    let mut out = PLAIN_PEN.to_vec();
    out.extend(if is_set(&copy, Mode::Origin)? {
        b"\x1b[?6h"
    } else {
        b"\x1b[?6l"
    });
    let col = copy.cursor_x()? + 1;
    let row = match which {
        Cursor::Shown => reported_cursor(&mut copy)?.row,
        Cursor::Saved => copy.cursor_y()? + 1,
    };
    if copy.is_cursor_pending_wrap()? {
        let (cell, width) = last_cell(terminal, copy.cursor_y()?)?;
        out.extend(format!("\x1b[{row};{}H", col + 1 - width).bytes());
        out.extend(cell);
        // Stays on the last column and no longer waits. The formatter
        // would use up the saved cursor to make it wait.
        copy.vt_write(b"\x1b[C");
    } else {
        out.extend(format!("\x1b[{row};{col}H").bytes());
    }
    out.extend(contents(&copy, PEN, Trim::Blanks)?);
    Ok(out)
}

/// What is in the last column of a row and how wide it is. Printing it
/// there again leaves the cursor waiting to wrap.
fn last_cell(terminal: &Terminal<'_>, row: u16) -> Result<(Vec<u8>, u16)> {
    let last = terminal.cols()? - 1;
    let width = match at(terminal, (last, row))?.cell()?.wide()? {
        CellWide::SpacerTail => 2,
        CellWide::Narrow | CellWide::Wide | CellWide::SpacerHead => 1,
    };
    let cell = formatter(terminal, Extras::NONE, Trim::Blanks)?
        .set_selection(Some(cells(terminal, (last + 1 - width, row), (last, row))?))?
        .format_alloc(None)?
        .to_vec();
    Ok((if cell.is_empty() { b" ".to_vec() } else { cell }, width))
}

/// From one cell to another in reading order, as columns and rows from 0.
fn cells<'t>(
    terminal: &'t Terminal<'_>,
    from: (u16, u16),
    to: (u16, u16),
) -> Result<Selection<'t>> {
    let (from, to) = (at(terminal, from)?, at(terminal, to)?);
    Ok(Selection::new(terminal, from, to, false))
}

fn at<'t>(terminal: &'t Terminal<'_>, (x, y): (u16, u16)) -> Result<GridRef<'t>> {
    terminal.grid_ref(Point::Active(Coordinate { x, y: y.into() }))
}

/// The cursor as a terminal reports it: from 1, and from the top margin
/// while origin mode is set.
fn reported_cursor(terminal: &mut Terminal<'_>) -> Result<ReportedCursor> {
    terminal.vt_write(b"\x1b[6n");
    let answers = terminal.effect_handler_mut::<Answers>()?;
    let report = std::mem::take(&mut answers.0);
    parse_cursor(&report).ok_or(Error::InvalidValue)
}

fn parse_cursor(report: &[u8]) -> Option<ReportedCursor> {
    let (row, col) = std::str::from_utf8(report)
        .ok()?
        .strip_prefix("\x1b[")?
        .strip_suffix('R')?
        .split_once(';')?;
    Some(ReportedCursor {
        row: row.parse().ok()?,
        col: col.parse().ok()?,
    })
}

fn is_set(terminal: &Terminal<'_>, mode: Mode) -> Result<bool> {
    terminal.mode(mode::Mode::new(mode.number(), mode::Kind::Dec))
}

/// Pushes the kitty keyboard flags of the screen that is showing, which are
/// read by popping them off a copy.
fn kitty_stack(terminal: &Terminal<'_>) -> Result<Vec<u8>> {
    let mut copy = copy_of(terminal)?;
    let mut levels = Vec::new();
    for _ in 0..KITTY_LEVELS {
        levels.push(copy.kitty_keyboard_flags()?.bits());
        copy.vt_write(b"\x1b[<u");
    }
    Ok(levels
        .into_iter()
        .rev()
        .skip_while(|flags| *flags == 0)
        .flat_map(|flags| format!("\x1b[>{flags}u").into_bytes())
        .collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Trim {
    Blanks,
    Nothing,
}

fn copy_of(terminal: &Terminal<'_>) -> Result<Terminal<'static>> {
    let snapshot = terminal
        .encode_snapshot_alloc(None)?
        .ok_or(Error::Unsupported)?;
    let mut copy = Decoder::new_buf(&snapshot)?.decode()?;
    copy.register_effects(Answers::default())?
        .with_on_pty_write()?;
    Ok(copy)
}

/// The text and styles of the screen that is showing and its scrollback,
/// with lines that wrapped left for the terminal to wrap again.
fn contents(terminal: &Terminal<'_>, extras: Extras, trim: Trim) -> Result<Vec<u8>> {
    Ok(formatter(terminal, extras, trim)?
        .format_alloc(None)?
        .to_vec())
}

fn formatter<'t>(
    terminal: &'t Terminal<'_>,
    extras: Extras,
    trim: Trim,
) -> Result<Formatter<'t, 'static>> {
    let mut formatter = Formatter::new(terminal)?;
    formatter
        .set_format(Format::Vt)?
        .set_unwrap(true)?
        .set_trim(trim == Trim::Blanks)?
        .set_extras(extras)?;
    Ok(formatter)
}

/// Without scrollback the contents fill exactly one screen. With it, what
/// the terminal showed before is pushed into its own scrollback by them.
fn start_of(terminal: &Terminal<'_>) -> Result<Vec<u8>> {
    let clear: &[u8] = if terminal.scrollback_rows()? == 0 {
        b"\x1b[0m\x1b[H\x1b[J"
    } else {
        b"\x1b[0m\x1b[J"
    };
    Ok(clear.to_vec())
}

impl Screen for GhosttyScreen {
    fn feed(
        &mut self,
        cleaned: &[u8],
        asked: &[Asked],
        colours: Option<Colours>,
    ) -> Result<Vec<u8>, ScreenError> {
        let mut replies = Ok(Vec::new());
        let mut from = 0;
        for question in asked {
            self.take(&cleaned[from..question.at]);
            from = question.at;
            let answer = self.answer(*question, colours);
            replies = replies.and_then(|mut replies| {
                replies.extend(answer?.unwrap_or_default());
                Ok(replies)
            });
        }
        self.take(&cleaned[from..]);
        replies
    }

    fn resize(&mut self, size: TermSize) -> Result<(), ScreenError> {
        if size != self.size()? {
            self.terminal
                .resize(size.cols.get(), size.rows.get(), 0, 0)?;
        }
        Ok(())
    }

    fn synchronized(&self) -> Result<bool, ScreenError> {
        Ok(is_set(&self.terminal, Mode::SynchronizedOutput)?)
    }

    fn replay(&self) -> Result<Vec<u8>, ScreenError> {
        let mut out = match self.terminal.active_screen()? {
            Showing::Primary => start_of(&self.terminal)?,
            Showing::Alternate => {
                let mut out = self.main_screen()?;
                out.extend(b"\x1b[?1049h");
                out.extend(PLAIN_PEN);
                out.extend(b"\x1b[H");
                out
            }
        };
        out.extend(contents(&self.terminal, Extras::NONE, Trim::Nothing)?);
        out.extend(cursor(&self.terminal, Cursor::Saved)?);
        out.extend(b"\x1b7");
        out.extend(self.setting(Extras::SCROLLING_REGION)?);
        out.extend(cursor(&self.terminal, Cursor::Shown)?);
        // Resets too, since resetting one mouse mode turns off the others that
        // are still set.
        for mode in self.ledger.changed_modes() {
            if ALTERNATE_SCREEN_MODES.contains(&mode)
                || matches!(mode, Mode::SynchronizedOutput | Mode::Origin)
            {
                continue;
            }
            let direction = if is_set(&self.terminal, mode)? {
                'h'
            } else {
                'l'
            };
            out.extend(format!("\x1b[?{}{direction}", mode.number()).bytes());
        }
        out.extend(kitty_stack(&self.terminal)?);
        out.extend(self.modify_other_keys()?);
        if self.terminal.mode(mode::Mode::KEYPAD_KEYS)? {
            out.extend(b"\x1b=");
        }
        let title = self.terminal.title()?;
        if !title.is_empty() {
            out.extend([b"\x1b]2;", title, b"\x1b\\"].concat());
        }
        Ok(out)
    }

    fn dump(&self, scrollback: Scrollback, style: Style) -> Result<Vec<u8>, ScreenError> {
        let size = self.size()?;
        let last = (size.cols.get() - 1, size.rows.get() - 1);
        let screen = cells(&self.terminal, (0, 0), last)?;
        Ok(Formatter::new(&self.terminal)?
            .set_format(match style {
                Style::Styled => Format::Vt,
                Style::Plain => Format::Plain,
            })?
            .set_extras(Extras::NONE)?
            .set_selection((scrollback == Scrollback::Screen).then_some(screen))?
            .format_alloc(None)?
            .to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::size;

    impl GhosttyScreen {
        fn feed_plain(&mut self, bytes: &[u8]) {
            self.feed(bytes, &[], None).expect("taken");
        }
    }

    fn screen(rows: u16, cols: u16) -> GhosttyScreen {
        GhosttyScreen::new(size(rows, cols), ScrollbackCap::DEFAULT).expect("a screen")
    }

    /// Whether rows a long line wrapped over count as one.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Wrapped {
        Joined,
        AsDrawn,
    }

    /// Everything a terminal shows and was told to do, one line a row, with
    /// these left out:
    /// - which of the modes that choose the screen was used, since a program
    ///   can enter by one and leave by another. The screen itself is in it.
    /// - ASCII as the character set, which draws what the default one does.
    /// - tab stops, which aren't replayed. Nothing would undo them on the
    ///   user's terminal.
    /// - whether a blank at the end of a row was printed or never was. A
    ///   cursor waiting to wrap after a blank gets there by printing one.
    /// - that the last letter of a link is part of the rest of it, when a cursor
    ///   waits to wrap after it. It is printed again, as a link of its own.
    ///
    /// A cursor that was restored to outside the scroll region in origin mode
    /// is replayed inside it, since no output can put it there. The fuzz leaves
    /// that mode out for it.
    ///
    /// Two more that aren't replayed can't be read here: the cursor's shape,
    /// which Ghostty's formatter doesn't write, and the kitty
    /// keyboard flags of an alternate screen that isn't showing.
    fn state(terminal: &Terminal<'_>, wrapped: Wrapped) -> Vec<String> {
        let extras = Extras::ALL - Extras::PALETTE - Extras::TABSTOPS;
        let bytes = formatter(terminal, extras, Trim::Nothing)
            .and_then(|mut formatter| {
                formatter.set_unwrap(wrapped == Wrapped::Joined)?;
                Ok(formatter.format_alloc(None)?.to_vec())
            })
            .expect("the contents");
        let mut shown = String::from_utf8_lossy(&bytes).replace("\x1b(B", "");
        for mode in ALTERNATE_SCREEN_MODES {
            shown = shown.replace(&format!("\x1b[?{}h", mode.number()), "");
        }
        let screen = terminal.active_screen().expect("a screen");
        std::iter::once(format!("{screen:?}"))
            .chain(
                shown
                    .split("\r\n")
                    .map(|row| row.trim_end_matches(' ').escape_debug().to_string()),
            )
            .collect()
    }

    fn differences(left: &Terminal<'_>, right: &Terminal<'_>) -> Vec<String> {
        compared(left, right, Wrapped::Joined)
    }

    fn compared(left: &Terminal<'_>, right: &Terminal<'_>, wrapped: Wrapped) -> Vec<String> {
        let (left, right) = (state(left, wrapped), state(right, wrapped));
        let mut differences: Vec<String> = left
            .iter()
            .zip(&right)
            .filter(|(left, right)| left != right)
            .map(|(left, right)| format!("{left} | {right}"))
            .collect();
        if left.len() != right.len() {
            differences.push(format!("{} rows against {}", left.len(), right.len()));
        }
        differences
    }

    fn is_alternate(terminal: &Terminal<'_>) -> bool {
        terminal.active_screen().expect("a screen") == Showing::Alternate
    }

    fn text(terminal: &Terminal<'_>) -> String {
        let plain = Formatter::new(terminal)
            .and_then(|mut formatter| Ok(formatter.format_alloc(None)?.to_vec()));
        String::from_utf8(plain.expect("the text")).expect("utf-8")
    }

    /// The row and column, from 0.
    fn cursor_at(terminal: &Terminal<'_>) -> (u16, u16) {
        (
            terminal.cursor_y().expect("a row"),
            terminal.cursor_x().expect("a column"),
        )
    }

    fn client_of(source: &GhosttyScreen) -> Terminal<'static> {
        let size = source.size().expect("a size");
        let mut client = screen(size.rows.get(), size.cols.get()).terminal;
        client.vt_write(&source.replay().expect("a replay"));
        client
    }

    const LEAVE: &[u8] = b"\x1b[?1049l";

    fn feed_both(source: &mut GhosttyScreen, client: &mut Terminal<'_>, bytes: &[u8]) {
        source.feed_plain(bytes);
        client.vt_write(bytes);
    }

    #[test]
    fn a_replay_of_styled_text_matches_cell_for_cell() {
        let mut source = screen(10, 40);
        source.feed_plain(
            "\x1b[1;31mred bold\x1b[0m plain\r\n\x1b[48;2;1;2;3m\x1b[4munder\x1b[0m wide: 日本\r\n"
                .as_bytes(),
        );
        source.feed_plain(b"\x1b[3;7r\x1b[5;5Hxyz\x1b[?25l");
        let client = client_of(&source);
        assert_eq!(differences(&source.terminal, &client), Vec::<String>::new());
    }

    #[test]
    fn a_client_that_attaches_during_an_alternate_screen_program_sees_the_main_screen_after_it_quits()
     {
        let mut source = screen(10, 40);
        source.feed_plain(b"$ ls\r\nfile one\r\nfile two\r\n$ vim\r\n");
        source.feed_plain(b"\x1b[?1049h\x1b[2J\x1b[Hediting\x1b[5;1Hmore");
        let mut client = client_of(&source);
        assert!(is_alternate(&client));
        feed_both(&mut source, &mut client, LEAVE);
        feed_both(&mut source, &mut client, b"$ ");
        assert_eq!(differences(&source.terminal, &client), Vec::<String>::new());
        assert!(text(&source.terminal).contains("file two"));
    }

    #[test]
    fn plain_rows_keep_the_gaps_that_cursor_moves_and_tabs_left() {
        let mut source = screen(2, 30);
        source.feed_plain(b"a\tb  c\x1b[5Cd");
        let plain = String::from_utf8(
            source
                .dump(Scrollback::Screen, Style::Plain)
                .expect("a dump"),
        )
        .expect("utf8");
        assert_eq!(plain.lines().next(), Some("a       b  c     d"));
        assert!(!plain.contains('\x1b'));
    }

    #[test]
    fn the_replay_carries_the_scroll_region_so_later_output_scrolls_the_same_rows() {
        let mut source = screen(10, 20);
        source.feed_plain(b"\x1b[?1049h\x1b[H\x1b[2J");
        for row in 1..=10 {
            source.feed_plain(format!("\x1b[{row};1Hrow {row}").as_bytes());
        }
        source.feed_plain(b"\x1b[3;8r\x1b[8;1H");
        let mut client = client_of(&source);
        for line in 0..6 {
            feed_both(
                &mut source,
                &mut client,
                format!("\r\nnew {line}").as_bytes(),
            );
        }
        assert_eq!(differences(&source.terminal, &client), Vec::<String>::new());
    }

    #[test]
    fn the_replay_carries_a_cursor_saved_with_csi_s_and_restores_it_with_csi_u() {
        let mut source = screen(10, 20);
        source.feed_plain(b"\x1b[4;6H\x1b[s\x1b[9;1Hfooter");
        source.feed_plain(b"\x1b[u");
        assert_eq!(cursor_at(&source.terminal), (3, 5));
        let mut client = screen(10, 20);
        client.feed_plain(&source.replay().expect("a replay"));
        for bytes in [&b"\x1b[8;2Hmore\x1b[u!"[..], b"\x1b[2;2Hx\x1b[u?"] {
            source.feed_plain(bytes);
            client.feed_plain(bytes);
        }
        assert_eq!(
            differences(&source.terminal, &client.terminal),
            Vec::<String>::new()
        );
        assert_eq!(cursor_at(&client.terminal), (3, 6));
    }

    #[test]
    fn the_replay_carries_a_cursor_saved_with_esc_7() {
        let mut source = screen(10, 20);
        source.feed_plain(b"\x1b[4;6H\x1b7\x1b[9;1Hfooter");
        let mut client = client_of(&source);
        feed_both(&mut source, &mut client, b"\x1b8!");
        assert_eq!(differences(&source.terminal, &client), Vec::<String>::new());
    }

    #[test]
    fn a_chunk_that_ends_inside_the_sequence_that_enters_the_alternate_screen_still_saves_the_main_screen()
     {
        let mut source = screen(6, 20);
        source.feed_plain(b"main text\x1b[?10");
        source.feed_plain(b"49h\x1b[2Jalt");
        let mut client = client_of(&source);
        feed_both(&mut source, &mut client, LEAVE);
        assert_eq!(differences(&source.terminal, &client), Vec::<String>::new());
        assert!(text(&client).contains("main text"));
    }

    #[test]
    fn modes_the_screen_does_not_serialise_are_replayed() {
        let mut source = screen(6, 20);
        source.feed_plain(b"\x1b[?1004h\x1b[>1u\x1b[>5u\x1b[>4;2m\x1b]2;a title\x07\x1b=\x1b[?7l");
        let replay = String::from_utf8(source.replay().expect("a replay")).expect("utf-8");
        for wanted in [
            "\x1b[?1004h",
            "\x1b[>1u\x1b[>5u",
            "\x1b[>4;2m",
            "\x1b]2;a title\x1b\\",
            "\x1b=",
            "\x1b[?7l",
        ] {
            assert!(
                replay.contains(wanted),
                "{wanted:?} missing from {replay:?}"
            );
        }
    }

    #[test]
    fn the_replay_sets_mouse_modes_in_the_order_the_program_did_since_the_last_counts() {
        use vt100::MouseProtocolEncoding::{Sgr, Utf8};
        for (asked, encoding) in [
            (&b"\x1b[?1000h\x1b[?1015h\x1b[?1006h"[..], Sgr),
            (b"\x1b[?1000h\x1b[?1005h\x1b[?1006h", Sgr),
            (b"\x1b[?1000h\x1b[?1006h\x1b[?1005h", Utf8),
            (b"\x1b[?1000h\x1b[?1006h\x1b[?1005h\x1b[?1006h", Sgr),
        ] {
            let mut source = screen(6, 20);
            source.feed_plain(asked);
            let replay = source.replay().expect("a replay");
            let mut client = vt100::Parser::new(6, 20, 0);
            client.process(&replay);
            assert_eq!(client.screen().mouse_protocol_encoding(), encoding);
        }
    }

    #[test]
    fn a_mouse_mode_that_was_reset_is_reset_again_after_the_ones_still_set() {
        for (bytes, ends) in [
            (
                "\x1b[?1000h\x1b[?1002h\x1b[?1002l",
                "\x1b[?1000h\x1b[?1002l",
            ),
            (
                "\x1b[?1005h\x1b[?1006h\x1b[?1006l",
                "\x1b[?1005h\x1b[?1006l",
            ),
        ] {
            let mut source = screen(6, 20);
            source.feed_plain(bytes.as_bytes());
            let replay = String::from_utf8(source.replay().expect("a replay")).expect("utf-8");
            assert!(replay.ends_with(ends), "{replay:?}");
        }
    }

    #[test]
    fn a_mode_a_restored_cursor_brought_back_is_reported_as_set() {
        let mut source = screen(6, 20);
        source.feed_plain(b"\x1b[?6h\x1b7\x1b[?6l\x1b8");
        assert_eq!(source.modes().expect("modes"), [Mode::Origin]);
    }

    #[test]
    fn the_replay_carries_modify_other_keys_and_forgets_level_two_at_a_soft_reset() {
        let mut source = screen(6, 20);
        for (bytes, carried) in [
            (&b"\x1b[>4;1m"[..], true),
            (b"\x1b[>4;2m", true),
            (b"\x1b[!p", false),
        ] {
            source.feed_plain(bytes);
            let replay = String::from_utf8(source.replay().expect("a replay")).expect("utf-8");
            assert_eq!(replay.contains("\x1b[>4;"), carried, "{bytes:?}");
        }
    }

    #[test]
    fn a_title_is_replayed_with_its_semicolons() {
        let mut source = screen(6, 20);
        source.feed_plain(b"\x1b]0;first\x07\x1b]2;a;b\x1b\\");
        let replay = String::from_utf8(source.replay().expect("a replay")).expect("utf-8");
        assert!(replay.contains("\x1b]2;a;b\x1b\\"), "{replay:?}");
    }

    #[test]
    fn a_program_that_enters_the_alternate_screen_twice_keeps_the_first_main_screen() {
        let mut source = screen(6, 20);
        source.feed_plain(b"shell\x1b[?1049h\x1b[2Jone\x1b[?1049l\x1b[?1049h\x1b[2Jtwo");
        let mut client = client_of(&source);
        feed_both(&mut source, &mut client, LEAVE);
        assert_eq!(differences(&source.terminal, &client), Vec::<String>::new());
    }

    #[test]
    fn a_main_screen_that_was_resized_behind_the_alternate_one_is_still_replayed() {
        let mut source = screen(6, 20);
        source.feed_plain(b"shell\x1b[?1049h\x1b[2Jalt");
        source.resize(size(8, 30)).expect("resized");
        let mut client = client_of(&source);
        assert!(is_alternate(&client));
        assert_eq!(differences(&source.terminal, &client), Vec::<String>::new());
        feed_both(&mut source, &mut client, LEAVE);
        assert_eq!(differences(&source.terminal, &client), Vec::<String>::new());
        assert!(text(&client).contains("shell"));
    }

    #[test]
    fn a_mode_47_reset_leaves_the_replay_on_the_main_screen() {
        let mut source = screen(6, 20);
        source.feed_plain(b"shell\x1b[?1049h\x1b[2Jalt\x1b[?47l");
        assert!(!is_alternate(&source.terminal));
        let client = client_of(&source);
        assert!(!is_alternate(&client));
        assert_eq!(differences(&source.terminal, &client), Vec::<String>::new());
    }

    #[test]
    fn a_soft_or_full_reset_forgets_the_scroll_region() {
        for reset in [&b"\x1b[!p"[..], b"\x1bc"] {
            let mut source = screen(10, 20);
            source.feed_plain(b"\x1b[3;8r");
            assert!(
                String::from_utf8_lossy(&source.replay().expect("a replay")).contains("\x1b[3;8r")
            );
            source.feed_plain(reset);
            let replay = String::from_utf8_lossy(&source.replay().expect("a replay")).into_owned();
            assert!(!replay.contains("\x1b[3;8r"), "{reset:?}");
        }
    }

    #[test]
    fn a_client_that_attaches_when_a_line_just_filled_the_width_wraps_the_next_character() {
        for line in [
            "abcdefgh",
            "\x1b[32mabcd日本",
            "abcdefgh\x1b7",
            "\x1b[2;3r\x1b[?6habcdefgh",
        ] {
            let mut source = screen(3, 8);
            source.feed_plain(line.as_bytes());
            let mut client = client_of(&source);
            assert_eq!(differences(&source.terminal, &client), Vec::<String>::new());
            feed_both(&mut source, &mut client, b"next");
            assert_eq!(differences(&source.terminal, &client), Vec::<String>::new());
            assert!(text(&client).ends_with("\nnext"), "{line:?}");
        }
    }

    #[test]
    fn a_cursor_waiting_to_wrap_over_an_erased_cell_still_wraps_for_a_client() {
        let mut source = screen(3, 8);
        source.feed_plain(b"abcdefgh\x1b[2S");
        let mut client = client_of(&source);
        feed_both(&mut source, &mut client, b"next");
        assert_eq!(cursor_at(&source.terminal), (1, 4));
        assert_eq!(cursor_at(&client), (1, 4));
        assert!(text(&client).ends_with("\nnext"));
    }

    #[test]
    fn the_replay_carries_origin_mode_with_the_cursor_where_it_was() {
        let mut source = screen(10, 20);
        source.feed_plain(b"\x1b[3;8r\x1b[?6h\x1b[2;4Hx");
        let mut client = client_of(&source);
        assert_eq!(cursor_at(&client), (3, 4));
        feed_both(&mut source, &mut client, b"\x1b[1;1Htop");
        assert_eq!(differences(&source.terminal, &client), Vec::<String>::new());
    }

    #[test]
    fn a_replay_read_twice_is_the_same_and_leaves_the_screen_alone() {
        let mut source = screen(6, 20);
        source.feed_plain(b"one\x1b7\x1b[3;3H\x1b[44mtwo\x1b[?1049h\x1b[?6halt");
        let before = state(&source.terminal, Wrapped::Joined);
        let replay = source.replay().expect("a replay");
        assert_eq!(source.replay().expect("a replay"), replay);
        assert_eq!(state(&source.terminal, Wrapped::Joined), before);
    }

    #[test]
    fn synchronized_output_is_reported_while_a_frame_is_open() {
        let mut source = screen(6, 20);
        source.feed_plain(b"\x1b[?2026hhalf a frame");
        assert!(source.synchronized().expect("a mode"));
        source.feed_plain(b"\x1b[?2026l");
        assert!(!source.synchronized().expect("a mode"));
    }

    #[test]
    fn a_screen_dump_is_the_visible_rows_and_a_full_dump_adds_what_scrolled_off() {
        let mut source = screen(3, 10);
        for line in 1..=5 {
            source.feed_plain(format!("line {line}\r\n").as_bytes());
        }
        for style in [Style::Styled, Style::Plain] {
            let lines = |scrollback| {
                let dump = source.dump(scrollback, style).expect("a dump");
                String::from_utf8(dump)
                    .expect("utf-8")
                    .lines()
                    .map(ToOwned::to_owned)
                    .collect::<Vec<_>>()
            };
            assert_eq!(lines(Scrollback::Screen), ["line 4", "line 5"]);
            assert_eq!(
                lines(Scrollback::Full),
                ["line 1", "line 2", "line 3", "line 4", "line 5"]
            );
        }
    }

    #[test]
    fn a_dump_leaves_the_screen_where_it_was_so_the_next_replay_is_unchanged() {
        let mut source = screen(3, 10);
        for line in 1..=8 {
            source.feed_plain(format!("line {line}\r\n").as_bytes());
        }
        let before = source.replay().expect("a replay");
        source
            .dump(Scrollback::Full, Style::Styled)
            .expect("a dump");
        assert_eq!(source.replay().expect("a replay"), before);
    }

    #[test]
    fn scrollback_is_capped_by_bytes_so_a_wider_screen_keeps_fewer_rows() {
        let kept = |cols| {
            let cap = ScrollbackCap::bytes(NonZeroU64::new(1_000_000).expect("non-zero"));
            let mut source = GhosttyScreen::new(size(2, cols), cap).expect("a screen");
            for line in 1..=20_000 {
                source.feed_plain(format!("line {line}\r\n").as_bytes());
            }
            source.terminal.scrollback_rows().expect("rows")
        };
        let (narrow, wide) = (kept(20), kept(200));
        assert!(narrow < 20_000, "{narrow}");
        assert!(wide * 2 < narrow, "{wide} against {narrow}");
    }

    use agent_core::config::Osc52;
    use agent_core::theme::Rgb;

    use crate::egress::{Egress, Policy, Recipient};

    const POLICY: Policy = Policy {
        clipboard: Osc52::Off,
    };

    /// A screen and the parser that finds what it is asked, as the host
    /// runs them.
    struct Host {
        screen: GhosttyScreen,
        egress: Egress,
        colours: Option<Colours>,
    }

    impl Host {
        fn new(rows: u16, cols: u16) -> Self {
            Self {
                screen: screen(rows, cols),
                egress: Egress::new(POLICY),
                colours: None,
            }
        }

        fn print(&mut self, bytes: &[u8]) -> String {
            let filtered = self.egress.feed(bytes);
            let replies = self
                .screen
                .feed(&filtered.owner, &filtered.asked, self.colours);
            String::from_utf8(replies.expect("answered")).expect("replies are text")
        }
    }

    #[test]
    fn a_cursor_position_report_reads_the_cursor_at_the_byte_that_asked() {
        let mut terminal = Host::new(10, 40);
        assert_eq!(terminal.print(b"\x1b[5;10H\x1b[6n"), "\x1b[5;10R");
        assert_eq!(
            terminal.print(b"\x1b[1;1Hab\x1b[6ncd\x1b[6n\x1b[?6n"),
            "\x1b[1;3R\x1b[1;5R\x1b[?1;5;1R"
        );
    }

    #[test]
    fn a_cursor_position_report_split_across_reads_still_reads_the_cursor_where_it_ended() {
        let mut terminal = Host::new(10, 40);
        assert_eq!(terminal.print(b"\x1b[3;4Hxy\x1b["), "");
        assert_eq!(terminal.print(b"6n"), "\x1b[3;6R");
    }

    #[test]
    fn a_cursor_position_report_counts_from_the_top_margin_in_origin_mode() {
        let mut terminal = Host::new(10, 40);
        assert_eq!(
            terminal.print(b"\x1b[3;8r\x1b[?6h\x1b[2;4H\x1b[6n"),
            "\x1b[2;4R"
        );
        assert_eq!(cursor_at(&terminal.screen.terminal), (3, 3));
        assert_eq!(terminal.print(b"\x1b[?6l\x1b[6n"), "\x1b[1;1R");
    }

    #[test]
    fn the_keyboard_flags_reply_follows_the_pushes_and_pops_the_program_made() {
        let mut terminal = Host::new(6, 20);
        assert_eq!(terminal.print(b"\x1b[?u"), "\x1b[?0u");
        assert_eq!(terminal.print(b"\x1b[>1u\x1b[>5u\x1b[?u"), "\x1b[?5u");
        assert_eq!(terminal.print(b"\x1b[<u\x1b[?u"), "\x1b[?1u");
        assert_eq!(terminal.print(b"\x1b[=8;1u\x1b[?u"), "\x1b[?8u");
        assert_eq!(terminal.print(b"\x1b[<5u\x1b[?u"), "\x1b[?0u");
    }

    #[test]
    fn a_mode_report_says_set_reset_or_unknown_from_what_the_program_set() {
        let mut terminal = Host::new(6, 20);
        assert_eq!(terminal.print(b"\x1b[?2026$p"), "\x1b[?2026;2$y");
        assert_eq!(terminal.print(b"\x1b[?2004h\x1b[?2004$p"), "\x1b[?2004;1$y");
        assert_eq!(terminal.print(b"\x1b[?2004l\x1b[?2004$p"), "\x1b[?2004;2$y");
        assert_eq!(
            terminal.print(b"\x1b[?7$p\x1b[?25$p"),
            "\x1b[?7;1$y\x1b[?25;1$y"
        );
        assert_eq!(
            terminal.print(b"\x1b[?7l\x1b[?25l\x1b[?7$p\x1b[?25$p"),
            "\x1b[?7;2$y\x1b[?25;2$y"
        );
        assert_eq!(terminal.print(b"\x1b[?1049h\x1b[?1049$p"), "\x1b[?1049;1$y");
        assert_eq!(terminal.print(b"\x1b[?9999$p"), "\x1b[?9999;0$y");
        assert_eq!(terminal.print(b"\x1b[?1001$p"), "\x1b[?1001;0$y");
        assert_eq!(terminal.print(b"\x1b[4$p"), "\x1b[4;0$y");
    }

    #[test]
    fn the_identity_replies_are_the_documented_bytes() {
        let mut terminal = Host::new(24, 80);
        assert_eq!(terminal.print(b"\x1b[c"), "\x1b[?62;22c");
        assert_eq!(terminal.print(b"\x1b[0c"), "\x1b[?62;22c");
        assert_eq!(terminal.print(b"\x1bZ"), "\x1b[?62;22c");
        assert_eq!(terminal.print(b"\x1b[>c"), "\x1b[>1;10;0c");
        assert_eq!(terminal.print(b"\x1b[5n"), "\x1b[0n");
        assert_eq!(
            terminal.print(b"\x1b[>0q"),
            format!("\x1bP>|agent-host({})\x1b\\", env!("CARGO_PKG_VERSION"))
        );
        assert_eq!(terminal.print(b"\x1b[18t"), "\x1b[8;24;80t");
        assert_eq!(terminal.print(b"\x1b[14t"), "\x1b[4;384;640t");
        terminal.screen.resize(size(30, 100)).expect("resized");
        assert_eq!(terminal.print(b"\x1b[18t"), "\x1b[8;30;100t");
    }

    #[test]
    fn colour_queries_are_answered_from_the_owner_with_the_terminator_they_used_and_not_without() {
        let mut terminal = Host::new(6, 20);
        assert_eq!(terminal.print(b"\x1b]11;?\x07\x1b]10;?\x1b\\"), "");
        let mut palette = [Rgb { r: 0, g: 0, b: 0 }; 16];
        palette[5] = Rgb {
            r: 0xc0,
            g: 0x99,
            b: 0xff,
        };
        terminal.colours = Some(Colours {
            foreground: Rgb {
                r: 0xe0,
                g: 0x01,
                b: 0xff,
            },
            background: Rgb {
                r: 0,
                g: 0x10,
                b: 0x20,
            },
            palette: Some(palette),
        });
        assert_eq!(
            terminal.print(b"\x1b]11;?\x07\x1b]10;?\x1b\\\x1b]4;5;?\x07"),
            "\x1b]11;rgb:0000/1010/2020\x07\x1b]10;rgb:e0e0/0101/ffff\x1b\\\x1b]4;5;rgb:c0c0/9999/ffff\x07"
        );
    }

    #[test]
    fn a_query_in_the_middle_of_a_chunk_leaves_the_screen_as_the_program_meant_it() {
        let mut terminal = Host::new(6, 20);
        let mut plain = screen(6, 20);
        let bytes: &[u8] = b"one\x1b[6ntwo\x1b[c\r\nthree";
        terminal.print(bytes);
        plain.feed_plain(b"one\x1b[6ntwo\x1b[c\r\nthree");
        assert_eq!(
            differences(&terminal.screen.terminal, &plain.terminal),
            Vec::<String>::new()
        );
    }

    fn replay_after(bytes: &[u8]) -> Vec<u8> {
        let mut terminal = Host::new(10, 40);
        terminal.print(bytes);
        terminal.screen.replay().expect("a replay")
    }

    #[test]
    fn a_replay_passes_the_allowlist_untouched_for_the_owner() {
        for bytes in [
            &b"\x1b[1;31mred bold\x1b[0m plain\r\n\x1b[48;2;1;2;3m\x1b[4munder\x1b[0m wide: \xe6\x97\xa5\xe6\x9c\xac\r\n"[..],
            b"$ ls\r\nfile\r\n\x1b[?1049h\x1b[2J\x1b[Hediting\x1b[5;1Hmore\x1b[?25l\x1b[?1000h\x1b[?1006h\x1b[?2004h",
            b"\x1b[3;7r\x1b[5;5Hxyz\x1b[4;6H\x1b[s\x1b7\x1b[9;1Hfooter\x1b[?1004h\x1b[>1u\x1b[>5u\x1b[>4;2m\x1b]2;a title\x07\x1b=\x1b[?7l\x1b[?1h",
            b"\x1b[?47h\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1005h\x1b[?1015h\x1b[?9h\x1b[?12h\x1b[?5h\x1b[?6h\x1b[?1047h",
        ] {
            let replay = replay_after(bytes);
            let cleaned = Egress::new(POLICY).clean(&replay, Recipient::Owner);
            assert_eq!(
                String::from_utf8_lossy(&cleaned.bytes),
                String::from_utf8_lossy(&replay)
            );
            assert!(cleaned.refused.is_empty(), "{}", cleaned.refused);
        }
    }

    #[test]
    fn a_replay_never_carries_what_live_output_was_not_allowed_to() {
        let replay = replay_after(
            b"text\x1b[?9999h\x1b[?1001h\x1b[?3h\x1b]2;owner only title\x07\x1b]1337;SetUserVar=a=Yg==\x07\x1b]7;file:///tmp\x07",
        );
        let owner = Egress::new(POLICY).clean(&replay, Recipient::Owner);
        let watcher = Egress::new(POLICY).clean(&replay, Recipient::Watcher);
        let owner_text = String::from_utf8_lossy(&owner.bytes).into_owned();
        let watcher_text = String::from_utf8_lossy(&watcher.bytes).into_owned();
        assert!(owner_text.contains("owner only title"), "{owner_text:?}");
        assert!(
            !watcher_text.contains("owner only title"),
            "{watcher_text:?}"
        );
        for text in [&owner_text, &watcher_text] {
            for forbidden in ["?9999", "?1001", "?3h", "1337", "]7;"] {
                assert!(!text.contains(forbidden), "{forbidden} in {text:?}");
            }
        }
        assert!(owner.refused.is_empty(), "{}", owner.refused);
        assert!(watcher.refused.is_empty(), "{}", watcher.refused);
    }

    #[test]
    fn a_dump_of_a_styled_screen_passes_the_allowlist_untouched() {
        let mut terminal = Host::new(4, 30);
        terminal.print(
            b"\x1b[1;31mred\x1b[0m \xe6\x97\xa5\xe6\x9c\xac a\x01b\x1b]2;t\x07\x1b_G\x1b\\c",
        );
        let dump = terminal
            .screen
            .dump(Scrollback::Full, Style::Styled)
            .expect("a dump");
        let cleaned = Egress::new(POLICY).clean(&dump, Recipient::Watcher);
        assert_eq!(cleaned.bytes, dump);
        assert!(cleaned.refused.is_empty(), "{}", cleaned.refused);
    }

    struct Random(u64);

    impl Random {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, bound: usize) -> usize {
            usize::try_from(self.next() % u64::try_from(bound).unwrap_or(u64::MAX)).unwrap_or(0)
        }
    }

    /// What the table forwards.
    fn forwarded_fragments() -> Vec<Vec<u8>> {
        [
            &b"text "[..],
            "h\u{e9}llo \u{65e5}\u{672c} ".as_bytes(),
            b"\r\n",
            b"\x08",
            b"\t",
            b"\x1b[1;31m",
            b"\x1b[0m",
            b"\x1b[38;2;1;2;3m",
            b"\x1b[H",
            b"\x1b[5;10H",
            b"\x1b[2J",
            b"\x1b[K",
            b"\x1b[3A",
            b"\x1b[2L",
            b"\x1b[2P",
            b"\x1b[2S",
            b"\x1b[3;6r",
            b"\x1b[r",
            b"\x1b7",
            b"\x1b8",
            b"\x1bM",
            b"\x1bD",
            b"\x1bE",
            b"\x1bc",
            b"\x1b[!p",
            b"\x1b[?25l",
            b"\x1b[?25h",
            b"\x1b[?1049h",
            b"\x1b[?1049l",
            b"\x1b[?47h",
            b"\x1b[?47l",
            b"\x1b[?1h",
            b"\x1b[?7l",
            b"\x1b[?7h",
            b"\x1b[?2004h",
            b"\x1b[?1000;1006h",
            b"\x1b[?1000;1006l",
            b"\x1b[?1004h",
            b"\x1b[>1u",
            b"\x1b[<u",
            b"\x1b[=4;2u",
            b"\x1b[>4;2m",
            b"\x1b[>4;m",
            b"\x1b[>4n",
            b"\x1b=",
            b"\x1b>",
            b"\x1b]2;a title\x07",
            b"\x1b]0;other\x1b\\",
            b"\x1b]8;;http://example.com\x07link\x1b]8;;\x07",
            b"\x1b]52;c;aGk=\x07",
            b"\x1b[2 q",
            b"\x1b[22t",
            b"\x1b[23t",
            b"\x1b(0",
            b"\x1b(B",
            b"\x1b[3b",
        ]
        .into_iter()
        .map(<[u8]>::to_vec)
        .collect()
    }

    /// What the host answers itself.
    fn answered_fragments() -> Vec<Vec<u8>> {
        [
            &b"\x1b[6n"[..],
            b"\x1b[c",
            b"\x1b[>c",
            b"\x1bZ",
            b"\x1b]11;?\x07",
            b"\x1b[?u",
            b"\x1b[?2026$p",
            b"\x1b[18t",
        ]
        .into_iter()
        .map(<[u8]>::to_vec)
        .collect()
    }

    /// What is dropped, trimmed or cut short.
    fn hostile_fragments() -> Vec<Vec<u8>> {
        [
            &b"\x1b[?1049;2031h"[..],
            b"\x1b[?2031;1049l",
            b"\x1b[?9999h",
            b"\x1b[?1001;2004h",
            b"\x1b[?3h",
            b"\x1b[1;2;3;4;5T",
            b"\x1b[2\x08;5H",
            b"\x1b[2\n;5H",
            b"\x1b[3\x18m",
            b"\x1b[3\x1b[31m",
            b"\x9b31m",
            b"\xff",
            b"\xe2\x82",
            b"\x01",
            b"\x7f",
            b"\x18",
            b"\x1b\x1b",
            b"\x1b[3",
            b"\x1b]0;unterminated",
            b"\x1b]52;c;?\x07",
            b"\x1b]1337;SetUserVar=a=Yg==\x07",
            b"\x1b]7;file:///tmp\x1b\\",
            b"\x1bPq#0;2;0;0;0\x1b\\",
            b"\x1b_Gf=100;AAAA\x1b\\",
            b"\x1b^pm\x1b\\",
            b"\x1bXsos\x1b\\",
            b"\x1b[<1;2;3M",
        ]
        .into_iter()
        .map(<[u8]>::to_vec)
        .collect()
    }

    /// Every class the egress table forwards, answers or drops, and the ways
    /// a program can cut a sequence short.
    fn fragments() -> Vec<Vec<u8>> {
        let long = |start: &[u8], filler: u8, count: usize, end: &[u8]| {
            let mut bytes = start.to_vec();
            bytes.extend(std::iter::repeat_n(filler, count));
            bytes.extend_from_slice(end);
            bytes
        };
        let mut all = forwarded_fragments();
        all.extend(answered_fragments());
        all.extend(hostile_fragments());
        all.push(long(b"\x1b]1337;File=inline=1:", b'A', 20_000, b"\x07"));
        all.push(long(b"\x1bPq", b'#', 20_000, b"\x1b\\"));
        all.push(long(b"\x1b[", b'1', 400, b"H"));
        all.push(long(b"\x1b]2;", b'T', 5000, b"\x07"));
        all.push(long(b"\x1b(", b' ', 400, b"0"));
        all
    }

    fn screen_of(egress: &Egress, bytes: &[u8]) -> Vec<u8> {
        egress.clean(bytes, Recipient::Owner).bytes
    }

    #[test]
    fn a_live_client_a_late_client_and_a_reference_fed_the_cleaned_stream_end_on_the_same_screen() {
        let fragments = fragments();
        let (rows, cols) = (8, 30);
        let mut random = Random(0x9e37_79b9_7f4a_7c15);
        for round in 0..400 {
            let mut stream = Vec::new();
            for _ in 0..=random.below(60) {
                stream.extend_from_slice(&fragments[random.below(fragments.len())]);
                if random.below(8) == 0 {
                    stream.push(u8::try_from(random.below(256)).unwrap_or(0));
                }
            }
            let mut egress = Egress::new(POLICY);
            let mut host = screen(rows, cols);
            let mut live = screen(rows, cols).terminal;
            let mut left = stream.as_slice();
            while !left.is_empty() {
                let take = (1 + random.below(40)).min(left.len());
                let (chunk, rest) = left.split_at(take);
                left = rest;
                let filtered = egress.feed(chunk);
                host.feed(&filtered.owner, &filtered.asked, None)
                    .expect("taken");
                live.vt_write(&filtered.owner);
            }
            let mut late = screen(rows, cols).terminal;
            late.vt_write(&screen_of(&egress, &host.replay().expect("a replay")));
            let mut reference = screen(rows, cols).terminal;
            reference.vt_write(&Egress::new(POLICY).feed(&stream).owner);
            let shown: String = format!("{stream:?}").chars().take(300).collect();
            let context = format!("round {round}: {shown}");
            assert_eq!(
                differences(&live, &reference)
                    .into_iter()
                    .take(5)
                    .collect::<Vec<_>>(),
                Vec::<String>::new(),
                "live against reference, {context}"
            );
            for (next, wrapped) in [
                ("", Wrapped::Joined),
                // An emptied row can still be marked as wrapped, which no
                // output shows and so no replay carries.
                ("more \u{65e5}\u{672c}\r\n\x1b8restored", Wrapped::AsDrawn),
                ("\x1b[?1049l\x1b8left", Wrapped::AsDrawn),
            ] {
                late.vt_write(next.as_bytes());
                live.vt_write(next.as_bytes());
                assert_eq!(
                    compared(&late, &live, wrapped)
                        .into_iter()
                        .take(5)
                        .collect::<Vec<_>>(),
                    Vec::<String>::new(),
                    "late against live after {next:?}, {context}"
                );
            }
        }
    }

    #[test]
    fn a_replay_restores_main_screen_scrollback_for_a_late_client() {
        let mut source = screen(6, 40);
        for i in 1..=20 {
            source.feed_plain(format!("row-{i:02}\r\n").as_bytes());
        }
        let client = client_of(&source);
        assert_eq!(differences(&source.terminal, &client), Vec::<String>::new());
        assert_eq!(client.scrollback_rows().expect("rows"), 15);
        assert!(text(&client).starts_with("row-01\n"));
    }
}
