use vte::{Params, Parser, Perform};

use crate::egress::Mode;

/// The private modes that switch to the alternate screen.
pub const ALTERNATE_SCREEN_MODES: [Mode; 3] = [
    Mode::AlternateScreenLegacy,
    Mode::AlternateScreenClear,
    Mode::AlternateScreen,
];

const KITTY_STACK_LIMIT: usize = 16;

/// Which of a terminal's two screens is showing. Each has its own stack of
/// kitty keyboard flags.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Grid {
    #[default]
    Main,
    Alternate,
}

#[derive(Debug, Default)]
struct KittyStacks {
    main: Vec<u32>,
    alternate: Vec<u32>,
}

impl KittyStacks {
    fn of(&self, grid: Grid) -> &Vec<u32> {
        match grid {
            Grid::Main => &self.main,
            Grid::Alternate => &self.alternate,
        }
    }

    fn of_mut(&mut self, grid: Grid) -> &mut Vec<u32> {
        match grid {
            Grid::Main => &mut self.main,
            Grid::Alternate => &mut self.alternate,
        }
    }
}

/// What a byte stream has set that a terminal has to be told to undo. It
/// reads the stream the egress parser forwarded, so every sequence in it is
/// whole and one the host lists. A soft reset undoes some of it, and which
/// depends on the terminal, so nothing is forgotten for one. A client undoes it on exit. The host asks it only what Ghostty can't say.
pub struct Ledger {
    parser: Parser,
    state: State,
}

#[derive(Debug, Clone, Copy)]
struct ModeChange {
    mode: Mode,
    on: bool,
}

#[derive(Debug)]
struct State {
    changes: Vec<ModeChange>,
    showing: Grid,
    kitty: KittyStacks,
    modify_other_keys: Option<u16>,
    application_keypad: bool,
    margins: bool,
}

impl State {
    fn new() -> Self {
        Self {
            changes: Vec::new(),
            showing: Grid::default(),
            kitty: KittyStacks::default(),
            modify_other_keys: None,
            application_keypad: false,
            margins: false,
        }
    }

    fn set_mode(&mut self, mode: Mode, on: bool) {
        self.changes.retain(|change| change.mode != mode);
        self.changes.push(ModeChange { mode, on });
        if ALTERNATE_SCREEN_MODES.contains(&mode) {
            self.showing = if on { Grid::Alternate } else { Grid::Main };
        }
    }

    fn push_kitty(&mut self, flags: u32) {
        let stack = self.kitty.of_mut(self.showing);
        if stack.len() == KITTY_STACK_LIMIT {
            stack.remove(0);
        }
        stack.push(flags);
    }

    fn pop_kitty(&mut self, count: usize) {
        let stack = self.kitty.of_mut(self.showing);
        stack.truncate(stack.len().saturating_sub(count));
    }

    fn set_kitty(&mut self, flags: u32, how: u16) {
        let Some(top) = self.kitty.of_mut(self.showing).last_mut() else {
            self.push_kitty(flags);
            return;
        };
        *top = match how {
            2 => *top | flags,
            3 => *top & !flags,
            _ => flags,
        };
    }
}

fn first(params: &Params) -> Option<u16> {
    params
        .iter()
        .next()
        .and_then(|param| param.first().copied())
}

fn second(params: &Params) -> Option<u16> {
    params
        .iter()
        .nth(1)
        .and_then(|param| param.first().copied())
}

impl Perform for State {
    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char) {
        if ignore {
            return;
        }
        let number = |default: u16| first(params).filter(|n| *n != 0).unwrap_or(default);
        match (intermediates, action) {
            ([b'?'], 'h' | 'l') => {
                for param in params {
                    if let Some(mode) = param.first().and_then(|number| Mode::from_number(*number))
                    {
                        self.set_mode(mode, action == 'h');
                    }
                }
            }
            ([b'>'], 'u') => self.push_kitty(u32::from(first(params).unwrap_or(0))),
            ([b'<'], 'u') => self.pop_kitty(usize::from(number(1))),
            ([b'='], 'u') => self.set_kitty(
                u32::from(first(params).unwrap_or(0)),
                second(params).unwrap_or(1),
            ),
            ([b'>'], 'm') if first(params) == Some(4) => {
                self.modify_other_keys = second(params).filter(|level| *level != 0);
            }
            ([b'>'], 'n') if first(params) == Some(4) => self.modify_other_keys = None,
            ([], 'r') => {
                let (top, bottom) = (first(params).unwrap_or(0), second(params).unwrap_or(0));
                self.margins = top > 1 || bottom != 0;
            }
            _ => {}
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], ignore: bool, byte: u8) {
        if ignore || !intermediates.is_empty() {
            return;
        }
        match byte {
            b'=' => self.application_keypad = true,
            b'>' => self.application_keypad = false,
            b'c' => *self = Self::new(),
            _ => {}
        }
    }
}

impl Ledger {
    pub fn new() -> Self {
        Self {
            parser: Parser::new(),
            state: State::new(),
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.state, bytes);
    }

    /// The private modes that are not as a terminal starts: the ones set that
    /// start off and the ones reset that start on ([`Mode::starts_on`]).
    pub fn modes(&self) -> impl Iterator<Item = Mode> {
        self.state
            .changes
            .iter()
            .filter(|change| change.on != change.mode.starts_on())
            .map(|change| change.mode)
    }

    /// Every private mode the program set or reset, the one it did so to last
    /// at the end.
    pub fn changed_modes(&self) -> impl Iterator<Item = Mode> {
        self.state.changes.iter().map(|change| change.mode)
    }

    /// Whether a scroll region other than the whole screen was set.
    pub fn margins_set(&self) -> bool {
        self.state.margins
    }

    pub fn showing(&self) -> Grid {
        self.state.showing
    }

    /// The kitty keyboard flags pushed on `grid` and not yet popped, oldest
    /// first.
    pub fn kitty_stack(&self, grid: Grid) -> &[u32] {
        self.state.kitty.of(grid)
    }

    pub fn modify_other_keys(&self) -> Option<u16> {
        self.state.modify_other_keys
    }

    pub fn application_keypad(&self) -> bool {
        self.state.application_keypad
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fed(bytes: &[u8]) -> Ledger {
        let mut ledger = Ledger::new();
        ledger.feed(bytes);
        ledger
    }

    #[test]
    fn modes_are_the_ones_set_and_not_reset() {
        let ledger = fed(b"\x1b[?1004h\x1b[?1000;1006h\x1b[?1000l\x1b[?2004h");
        assert_eq!(
            ledger.modes().collect::<Vec<_>>(),
            [Mode::FocusReports, Mode::MouseSgr, Mode::BracketedPaste]
        );
    }

    #[test]
    fn a_scroll_region_is_noted_when_it_isnt_the_whole_screen() {
        assert!(fed(b"\x1b[3;20r").margins_set());
        assert!(!fed(b"\x1b[3;20r\x1b[r").margins_set());
    }

    #[test]
    fn the_kitty_stack_pushes_pops_and_changes_its_top() {
        assert_eq!(fed(b"\x1b[>1u\x1b[>5u").kitty_stack(Grid::Main), [1, 5]);
        assert_eq!(fed(b"\x1b[>1u\x1b[>5u\x1b[<u").kitty_stack(Grid::Main), [1]);
        assert_eq!(
            fed(b"\x1b[>1u\x1b[>5u\x1b[<9u").kitty_stack(Grid::Main),
            Vec::<u32>::new()
        );
        assert_eq!(fed(b"\x1b[>1u\x1b[=4;2u").kitty_stack(Grid::Main), [5]);
        assert_eq!(fed(b"\x1b[>5u\x1b[=4;3u").kitty_stack(Grid::Main), [1]);
        assert_eq!(fed(b"\x1b[>1u\x1b[=8u").kitty_stack(Grid::Main), [8]);
    }

    #[test]
    fn each_screen_has_its_own_kitty_stack() {
        let inside = fed(b"\x1b[>1u\x1b[?1049h\x1b[>5u\x1b[>7u");
        assert_eq!(inside.showing(), Grid::Alternate);
        assert_eq!(inside.kitty_stack(Grid::Main), [1]);
        assert_eq!(inside.kitty_stack(Grid::Alternate), [5, 7]);
        let left = fed(b"\x1b[>1u\x1b[?1049h\x1b[>5u\x1b[?1049l\x1b[<u");
        assert_eq!(left.showing(), Grid::Main);
        assert_eq!(left.kitty_stack(Grid::Main), [0u32; 0]);
    }

    #[test]
    fn the_kitty_stack_has_a_limit() {
        let mut bytes = Vec::new();
        for flags in 0..40 {
            bytes.extend(format!("\x1b[>{flags}u").bytes());
        }
        let ledger = fed(&bytes);
        assert_eq!(ledger.kitty_stack(Grid::Main).len(), KITTY_STACK_LIMIT);
        assert_eq!(ledger.kitty_stack(Grid::Main).last(), Some(&39));
    }

    #[test]
    fn modify_other_keys_is_set_and_reset() {
        assert_eq!(fed(b"\x1b[>4;2m").modify_other_keys(), Some(2));
        assert_eq!(fed(b"\x1b[>4;2m\x1b[>4m").modify_other_keys(), None);
        assert_eq!(fed(b"\x1b[>4;2m\x1b[>4;m").modify_other_keys(), None);
        assert_eq!(fed(b"\x1b[>4;2m\x1b[>4n").modify_other_keys(), None);
    }

    #[test]
    fn a_full_reset_forgets_everything() {
        let ledger = fed(b"\x1b[?1004h\x1b[>1u\x1b[3;9r\x1b=\x1bc");
        assert_eq!(ledger.modes().count(), 0);
        assert_eq!(ledger.kitty_stack(Grid::Main), [0u32; 0]);
        assert!(!ledger.margins_set());
        assert!(!ledger.application_keypad());
    }

    #[test]
    fn a_mode_reset_that_starts_on_is_tracked_until_it_is_set_again() {
        assert!(
            fed(b"\x1b[?7l\x1b[?25l")
                .modes()
                .any(|mode| mode == Mode::Autowrap)
        );
        assert!(
            fed(b"\x1b[?7l\x1b[?25l")
                .modes()
                .any(|mode| mode == Mode::CursorVisible)
        );
        assert_eq!(fed(b"\x1b[?7l\x1b[?7h").modes().count(), 0);
        assert_eq!(fed(b"\x1b[?7h").modes().count(), 0);
    }

    #[test]
    fn a_sequence_split_across_feeds_counts_once() {
        let mut ledger = Ledger::new();
        ledger.feed(b"\x1b[?10");
        ledger.feed(b"04h");
        assert!(ledger.modes().any(|mode| mode == Mode::FocusReports));
    }
}
