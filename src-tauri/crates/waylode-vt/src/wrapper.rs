//! The `Handler` wrapper. Every method of `vte::ansi::Handler` is forwarded to
//! the engine (the trait gives each a no-op default, so a method missed here
//! would silently drop behaviour; `tests/forwarding_contract.rs` pins the list
//! against the vte source Cargo.lock resolves). Three methods carry a
//! correction behind a [`Switches`] flag.

use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Term, TermMode};
use alacritty_terminal::vte::ansi::cursor_icon::CursorIcon;
use alacritty_terminal::vte::ansi::{
    Attr, CharsetIndex, ClearMode, CursorShape, CursorStyle, Handler, Hyperlink, KeyboardModes,
    KeyboardModesApplyBehavior, LineClearMode, Mode, ModifyOtherKeys, PrivateMode, Rgb,
    ScpCharPath, ScpUpdateMode, StandardCharset, TabulationClearMode,
};

use crate::core::Switches;

/// Borrows the engine for one parse call and forwards the parser's actions to it.
pub struct Guard<'a, L: EventListener> {
    term: &'a mut Term<L>,
    switches: Switches,
}

impl<'a, L: EventListener> Guard<'a, L> {
    pub fn new(term: &'a mut Term<L>, switches: Switches) -> Self {
        Self { term, switches }
    }

    pub fn term(&self) -> &Term<L> {
        self.term
    }
}

/// State captured before `input`, for deciding whether it wrapped and which
/// continuation flags need putting back.
struct Before {
    line: Line,
    column: Column,
    needs_wrap: bool,
    history: usize,
    /// WRAPLINE on the last cell of the cursor row.
    own_flag: bool,
    /// WRAPLINE on the last cell of the row below, the row a wrap lands on
    /// when it does not scroll.
    below_flag: bool,
}

impl<L: EventListener> Guard<'_, L> {
    fn last_cell_flag(&self, line: Line) -> bool {
        let last = Column(self.term.columns() - 1);
        self.term.grid()[line][last].flags.contains(Flags::WRAPLINE)
    }

    fn set_last_cell_flag(&mut self, line: Line) {
        let last = Column(self.term.columns() - 1);
        self.term.grid_mut()[line][last]
            .flags
            .insert(Flags::WRAPLINE);
    }

    /// Whether `input(c)` moved the cursor to the next row, judged from public
    /// cursor and grid state only (the glyph width is not available here).
    ///
    /// A wrap always lands in column 0 and writes there. Seen from outside that
    /// is a different line, more history, a smaller column or a cleared
    /// pending-wrap flag. The one signature it shares with a plain write is a
    /// wide glyph on a grid of 3 or fewer columns, where the column and the
    /// pending-wrap flag come out the same; there the wide glyph itself in
    /// column 0 tells them apart (a narrow input cannot leave a wide cell).
    /// Without a wrap to tell apart, a pre-existing identical glyph in column
    /// 0 would otherwise pass for one, hence the last-column condition.
    fn input_wrapped(&self, before: &Before, c: char) -> bool {
        if !self.term.mode().contains(TermMode::LINE_WRAP) {
            return false;
        }
        let cursor = &self.term.grid().cursor;
        if cursor.point.line != before.line
            || self.term.history_size() > before.history
            || cursor.point.column < before.column
            || (before.needs_wrap && !cursor.input_needs_wrap)
        {
            return true;
        }
        // A wrap starts from the last column; only there can a plain write look like one.
        before.column.0 + 1 == self.term.columns() && self.term.columns() <= 3 && {
            let first = &self.term.grid()[cursor.point.line][Column(0)];
            first.c == c && first.flags.contains(Flags::WIDE_CHAR)
        }
    }
}

macro_rules! forward {
    ($(fn $name:ident(&mut self $(, $arg:ident: $ty:ty)*);)*) => {
        $(
        fn $name(&mut self $(, $arg: $ty)*) {
                Handler::$name(&mut *self.term $(, $arg)*)
            }
        )*
    };
}

impl<L: EventListener> Handler for Guard<'_, L> {
    /// Writing into the last cell of a soft-wrapped row (a cursor-addressed
    /// overwrite, a wide glyph's spacer, or an INSERT-mode shift) replaces the
    /// cell's flags and drops WRAPLINE. Put it back on the row's last cell
    /// unless this call wrapped, in which case the engine set it itself.
    fn input(&mut self, c: char) {
        if !self.switches.keep_wrap_flag {
            return Handler::input(&mut *self.term, c);
        }
        let cursor = &self.term.grid().cursor;
        let (line, column, needs_wrap) = (
            cursor.point.line,
            cursor.point.column,
            cursor.input_needs_wrap,
        );
        let below = Line(line.0 + 1);
        let before = Before {
            line,
            column,
            needs_wrap,
            history: self.term.history_size(),
            own_flag: self.last_cell_flag(line),
            below_flag: (below.0 as usize) < self.term.screen_lines() && self.last_cell_flag(below),
        };
        if !before.own_flag && !before.below_flag {
            return Handler::input(&mut *self.term, c);
        }
        Handler::input(&mut *self.term, c);
        if !self.input_wrapped(&before, c) {
            if before.own_flag {
                self.set_last_cell_flag(line);
            }
        } else if before.below_flag && self.term.grid().cursor.point.line == below {
            // The wrap landed on the row below without scrolling, and an
            // INSERT-mode shift there can rotate its flagged last cell away.
            self.set_last_cell_flag(below);
        }
    }

    /// ED 2 on the primary screen: clear in place through the same public
    /// path the engine uses on the alternate screen, instead of pushing the
    /// screen into scrollback.
    fn clear_screen(&mut self, mode: ClearMode) {
        if self.switches.ed2_in_place
            && matches!(mode, ClearMode::All)
            && !self.term.mode().contains(TermMode::ALT_SCREEN)
        {
            self.term.grid_mut().reset_region(..);
            return;
        }
        Handler::clear_screen(&mut *self.term, mode)
    }

    /// SGR 21 is double underline in ECMA-48 and xterm; the engine cancels bold.
    fn terminal_attribute(&mut self, attr: Attr) {
        let attr = match attr {
            Attr::CancelBold if self.switches.sgr21_double_underline => Attr::DoubleUnderline,
            other => other,
        };
        Handler::terminal_attribute(&mut *self.term, attr)
    }

    forward! {
        fn set_title(&mut self, arg0: Option<String>);
        fn set_cursor_style(&mut self, arg0: Option<CursorStyle>);
        fn set_cursor_shape(&mut self, shape: CursorShape);
        fn goto(&mut self, line: i32, col: usize);
        fn goto_line(&mut self, line: i32);
        fn goto_col(&mut self, col: usize);
        fn insert_blank(&mut self, arg0: usize);
        fn move_up(&mut self, arg0: usize);
        fn move_down(&mut self, arg0: usize);
        fn identify_terminal(&mut self, intermediate: Option<char>);
        fn device_status(&mut self, arg0: usize);
        fn move_forward(&mut self, col: usize);
        fn move_backward(&mut self, col: usize);
        fn move_down_and_cr(&mut self, row: usize);
        fn move_up_and_cr(&mut self, row: usize);
        fn put_tab(&mut self, count: u16);
        fn backspace(&mut self);
        fn carriage_return(&mut self);
        fn linefeed(&mut self);
        fn bell(&mut self);
        fn substitute(&mut self);
        fn newline(&mut self);
        fn set_horizontal_tabstop(&mut self);
        fn scroll_up(&mut self, arg0: usize);
        fn scroll_down(&mut self, arg0: usize);
        fn insert_blank_lines(&mut self, arg0: usize);
        fn delete_lines(&mut self, arg0: usize);
        fn erase_chars(&mut self, arg0: usize);
        fn delete_chars(&mut self, arg0: usize);
        fn move_backward_tabs(&mut self, count: u16);
        fn move_forward_tabs(&mut self, count: u16);
        fn save_cursor_position(&mut self);
        fn restore_cursor_position(&mut self);
        fn clear_line(&mut self, mode: LineClearMode);
        fn clear_tabs(&mut self, mode: TabulationClearMode);
        fn set_tabs(&mut self, interval: u16);
        fn reset_state(&mut self);
        fn reverse_index(&mut self);
        fn set_mode(&mut self, mode: Mode);
        fn unset_mode(&mut self, mode: Mode);
        fn report_mode(&mut self, mode: Mode);
        fn set_private_mode(&mut self, mode: PrivateMode);
        fn unset_private_mode(&mut self, mode: PrivateMode);
        fn report_private_mode(&mut self, mode: PrivateMode);
        fn set_scrolling_region(&mut self, top: usize, bottom: Option<usize>);
        fn set_keypad_application_mode(&mut self);
        fn unset_keypad_application_mode(&mut self);
        fn set_active_charset(&mut self, arg0: CharsetIndex);
        fn configure_charset(&mut self, arg0: CharsetIndex, arg1: StandardCharset);
        fn set_color(&mut self, arg0: usize, arg1: Rgb);
        fn dynamic_color_sequence(&mut self, arg0: String, arg1: usize, arg2: &str);
        fn reset_color(&mut self, arg0: usize);
        fn clipboard_store(&mut self, arg0: u8, arg1: &[u8]);
        fn clipboard_load(&mut self, arg0: u8, arg1: &str);
        fn decaln(&mut self);
        fn push_title(&mut self);
        fn pop_title(&mut self);
        fn text_area_size_pixels(&mut self);
        fn text_area_size_chars(&mut self);
        fn set_hyperlink(&mut self, arg0: Option<Hyperlink>);
        fn set_mouse_cursor_icon(&mut self, arg0: CursorIcon);
        fn report_keyboard_mode(&mut self);
        fn push_keyboard_mode(&mut self, mode: KeyboardModes);
        fn pop_keyboard_modes(&mut self, to_pop: u16);
        fn set_keyboard_mode(&mut self, mode: KeyboardModes, behavior: KeyboardModesApplyBehavior);
        fn set_modify_other_keys(&mut self, mode: ModifyOtherKeys);
        fn report_modify_other_keys(&mut self);
        fn set_scp(&mut self, char_path: ScpCharPath, update_mode: ScpUpdateMode);
    }
}

#[cfg(test)]
mod tests {
    //! Property check of the wrap-flag fix against an oracle that needs no
    //! knowledge of glyph widths: after every input call, a row's flag must be
    //! what it was before OR what the raw engine newly set. Random walks on
    //! 2 to 5 columns with wide, narrow and zero-width glyphs, INSERT mode,
    //! autowrap on and off, cursor addressing and reverse index.

    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::cell::Cell;
    use alacritty_terminal::term::Config;
    use alacritty_terminal::vte::ansi::{NamedMode, NamedPrivateMode};

    use super::*;

    struct Dim(usize, usize);

    impl Dimensions for Dim {
        fn total_lines(&self) -> usize {
            self.0
        }

        fn screen_lines(&self) -> usize {
            self.0
        }

        fn columns(&self) -> usize {
            self.1
        }
    }

    /// Flag of every row, oldest history row first. A scroll grows history by
    /// one and moves the screen up, so a row keeps its index from the top.
    fn flags(term: &Term<VoidListener>) -> Vec<bool> {
        let top = -(term.history_size() as i32);
        (top..term.screen_lines() as i32)
            .map(|l| {
                term.grid()[Line(l)][Column(term.columns() - 1)]
                    .flags
                    .contains(Flags::WRAPLINE)
            })
            .collect()
    }

    fn masked_cells(term: &Term<VoidListener>) -> Vec<Cell> {
        let top = -(term.history_size() as i32);
        let mut out = Vec::new();
        for l in top..term.screen_lines() as i32 {
            for c in 0..term.columns() {
                let mut cell = term.grid()[Line(l)][Column(c)].clone();
                cell.flags.remove(Flags::WRAPLINE);
                out.push(cell);
            }
        }
        out
    }

    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
    }

    const GLYPHS: [char; 7] = ['a', 'b', '\u{4e16}', '\u{754c}', '\u{301}', 'e', '\u{3042}'];

    /// Apply one handler call to the raw engine and to the wrapped engine.
    fn both(
        raw: &mut Term<VoidListener>,
        fixed: &mut Term<VoidListener>,
        f: impl Fn(&mut dyn Handler),
    ) {
        f(raw);
        f(&mut Guard::new(fixed, Switches::default()));
    }

    #[test]
    fn wrap_flag_is_kept_unless_the_engine_set_it_itself() {
        let mut checked = 0u64;
        for seed in 1..=1500u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            let cols = 2 + rng.below(4);
            let rows = 2 + rng.below(3);
            let cfg = || Config {
                scrolling_history: 10_000,
                ..Config::default()
            };
            let mut raw = Term::new(cfg(), &Dim(rows, cols), VoidListener);
            let mut fixed = Term::new(cfg(), &Dim(rows, cols), VoidListener);
            let wrap = PrivateMode::Named(NamedPrivateMode::LineWrap);
            let insert = Mode::Named(NamedMode::Insert);
            for _ in 0..400 {
                match rng.below(12) {
                    0 => {
                        let (l, c) = (rng.below(rows) as i32, rng.below(cols));
                        both(&mut raw, &mut fixed, |h| h.goto(l, c));
                    }
                    1 => both(&mut raw, &mut fixed, |h| h.set_mode(insert)),
                    2 => both(&mut raw, &mut fixed, |h| h.unset_mode(insert)),
                    3 => both(&mut raw, &mut fixed, |h| h.unset_private_mode(wrap)),
                    4 => both(&mut raw, &mut fixed, |h| h.set_private_mode(wrap)),
                    5 => both(&mut raw, &mut fixed, |h| h.reverse_index()),
                    6 => both(&mut raw, &mut fixed, |h| h.carriage_return()),
                    _ => {
                        let c = GLYPHS[rng.below(GLYPHS.len())];
                        let (raw_pre, fixed_pre) = (flags(&raw), flags(&fixed));
                        let cur = (
                            fixed.grid().cursor.point,
                            fixed.grid().cursor.input_needs_wrap,
                            fixed.mode().contains(TermMode::LINE_WRAP),
                            fixed.mode().contains(TermMode::INSERT),
                        );
                        both(&mut raw, &mut fixed, |h| h.input(c));
                        let (raw_post, fixed_post) = (flags(&raw), flags(&fixed));
                        let expect: Vec<bool> = (0..raw_post.len())
                            .map(|i| {
                                let kept = fixed_pre.get(i).copied().unwrap_or(false);
                                let raw_set =
                                    raw_post[i] && !raw_pre.get(i).copied().unwrap_or(false);
                                kept || raw_set
                            })
                            .collect();
                        assert_eq!(fixed_post, expect, "seed {seed} cols {cols} rows {rows} glyph {c:?} raw_pre {raw_pre:?} raw_post {raw_post:?} fixed_pre {fixed_pre:?} cursor {cur:?}");
                        assert_eq!(
                            masked_cells(&raw),
                            masked_cells(&fixed),
                            "seed {seed}: cells diverged"
                        );
                        checked += 1;
                    }
                }
            }
        }
        assert!(checked > 100_000, "only {checked} inputs checked");
    }
}
