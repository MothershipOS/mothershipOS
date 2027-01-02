//! What the terminal shows: the emulator (alacritty_terminal) with our colours, as cells for the renderer.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use alacritty_terminal::Term;
use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, TermMode};
use alacritty_terminal::vte::ansi::{self, Processor};
use mship_liquid::font::clean;
use mship_liquid::scene::{Cell, Cells, Cursor, CursorShape};
use mship_liquid::theme::Terminal;

use super::colors::Palette;
use super::keys;
use super::pty::Size;
use crate::input::{Key, Mods, Stroke};

pub const HISTORY: usize = 10_000;
/// no program is sent more at once, nor may it keep more for us
const MOST_TEXT: usize = 1 << 20;

/// What the emulator wants said or done; collected after each piece of output.
#[derive(Clone, Default)]
struct Events(Rc<RefCell<Vec<Event>>>);

impl EventListener for Events {
    fn send_event(&self, e: Event) {
        if matches!(e, Event::PtyWrite(_) | Event::ColorRequest(..) | Event::TextAreaSizeRequest(_) | Event::ClipboardStore(..)) {
            self.0.borrow_mut().push(e);
        }
    }
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows as usize
    }
    fn screen_lines(&self) -> usize {
        self.rows as usize
    }
    fn columns(&self) -> usize {
        self.cols as usize
    }
}

/// For the renderer: [`mship_liquid::scene::Grid`]'s part.
#[derive(Debug, Clone, PartialEq)]
pub struct View {
    pub cells: Arc<Cells>,
    pub cursor: Option<Cursor>,
    /// the first row stands this part of a line above the top (a finger scrolls by pixels)
    pub above: f32,
}

pub struct Screen {
    term: Term<Events>,
    parser: Processor,
    events: Events,
    size: Size,
    palette: Palette,
    /// how much of the line at the top is scrolled out
    above: f32,
    view: Option<View>,
    /// what the emulator answers the program
    replies: Vec<u8>,
    /// what a program put on the clipboard (OSC 52)
    copied: Option<String>,
}

/// A place on the screen: cells from its left and lines from its top, with fractions.
pub type Place = (f32, f32);

impl Screen {
    pub fn new(size: Size, theme: &Terminal) -> Screen {
        let size = Size { cols: size.cols.max(2), rows: size.rows.max(1), ..size };
        let events = Events::default();
        let mut term = Term::new(Config { scrolling_history: HISTORY, ..Config::default() }, &size, events.clone());
        term.is_focused = true;
        Screen { term, parser: Processor::new(), events, size, palette: Palette::new(theme), above: 0.0, view: None, replies: vec![], copied: None }
    }

    /// The program's output.
    pub fn feed(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.term, bytes);
        self.changed();
    }

    fn changed(&mut self) {
        self.view = None;
        let events = std::mem::take(&mut *self.events.0.borrow_mut());
        for e in events {
            // one that asks without end and never reads gets no more answers
            let room = self.replies.len() < MOST_TEXT;
            match e {
                Event::PtyWrite(s) if room => self.replies.extend(s.bytes()),
                Event::ColorRequest(n, answer) if room => self.replies.extend(answer(self.palette.rgb(n, self.term.colors())).bytes()),
                Event::TextAreaSizeRequest(answer) if room => {
                    let s = self.size;
                    self.replies.extend(answer(WindowSize { num_lines: s.rows, num_cols: s.cols, cell_width: s.cell.0, cell_height: s.cell.1 }).bytes());
                }
                Event::ClipboardStore(_, s) if s.len() <= MOST_TEXT => self.copied = Some(s),
                _ => {}
            }
        }
    }

    pub fn replies(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.replies)
    }

    pub fn copied(&mut self) -> Option<String> {
        self.copied.take()
    }

    /// When a program that wanted its changes shown together has to be done with them.
    pub fn due(&self) -> Option<Instant> {
        self.parser.sync_timeout().sync_timeout()
    }

    /// It took too long: show what there is.
    pub fn overdue(&mut self) {
        self.parser.stop_sync(&mut self.term);
        self.changed();
    }

    pub fn resize(&mut self, size: Size) {
        self.size = Size { cols: size.cols.max(2), rows: size.rows.max(1), ..size };
        self.term.resize(self.size);
        self.view = None;
    }

    pub fn size(&self) -> Size {
        self.size
    }

    fn back(&self) -> usize {
        self.term.grid().display_offset()
    }

    fn mode(&self, m: TermMode) -> bool {
        self.term.mode().intersects(m)
    }

    // ------------------------------------------------ what is seen
    pub fn view(&mut self, theme: &Terminal) -> View {
        if !self.palette.is(theme) {
            self.palette = Palette::new(theme);
            self.view = None;
        }
        if self.back() == 0 {
            self.above = 0.0;
        }
        if self.view.is_none() {
            self.view = Some(self.draw(theme));
        }
        self.view.clone().unwrap()
    }

    fn draw(&mut self, theme: &Terminal) -> View {
        let content = self.term.renderable_content();
        let (back, cols) = (content.display_offset as i32, self.term.columns());
        let rows = self.term.screen_lines() + (self.above > 0.0) as usize;
        let mut cells = Vec::with_capacity(rows * cols);
        for line in (0..rows as i32).map(|r| Line(r - back)) {
            let row = &self.term.grid()[line];
            for col in (0..cols).map(Column) {
                let x = &row[col];
                let selected = content.selection.is_some_and(|s| s.contains(Point::new(line, col)));
                let c = match x.zerowidth() {
                    Some(more) => clean(&[x.c].iter().chain(more).collect::<String>()).chars().next().unwrap_or(' '),
                    None => x.c,
                };
                let c = if c.is_control() || x.flags.intersects(Flags::HIDDEN | Flags::LEADING_WIDE_CHAR_SPACER) { ' ' } else { c };
                let (fg, bg) = self.palette.pair(c, x.fg, x.bg, x.flags, content.colors, selected);
                let has = |f: Flags, ours: u8| if x.flags.intersects(f) { ours } else { 0 };
                let flags = has(Flags::BOLD, Cell::BOLD)
                    | has(Flags::ALL_UNDERLINES, Cell::UNDERLINE)
                    | has(Flags::STRIKEOUT, Cell::STRIKE)
                    | has(Flags::WIDE_CHAR, Cell::WIDE)
                    | has(Flags::WIDE_CHAR_SPACER, Cell::WIDE_END);
                cells.push(Cell { c, fg, bg, flags });
            }
        }
        let shape = match content.cursor.shape {
            ansi::CursorShape::Block => Some(CursorShape::Block),
            ansi::CursorShape::HollowBlock => Some(CursorShape::Hollow),
            ansi::CursorShape::Beam => Some(CursorShape::Beam),
            ansi::CursorShape::Underline => Some(CursorShape::Underline),
            ansi::CursorShape::Hidden => None,
        };
        let at = content.cursor.point;
        let row = (at.line.0 + back) as usize;
        let wide = self.term.grid()[at].flags.contains(Flags::WIDE_CHAR);
        let cursor = shape.filter(|_| row < rows).map(|shape| Cursor { col: at.column.0, row, wide, shape, color: theme.cursor, ink: theme.background });
        View { cells: Arc::new(Cells { cols, cells }), cursor, above: self.above }
    }

    // ------------------------------------------------ scrolling
    /// By lines, back into what was (more than 0) or forth. False: it is at its end.
    pub fn scroll(&mut self, lines: f32) -> bool {
        let most = self.term.history_size() as f32;
        let old = self.back() as f32 - self.above;
        let new = (old + lines).clamp(0.0, most);
        if new == old {
            return false;
        }
        let back = new.ceil();
        self.above = back - new;
        self.term.scroll_display(Scroll::Delta(back as i32 - self.back() as i32));
        self.changed();
        true
    }

    /// How far it is scrolled back: 0 at the newest line, 1 at the oldest; None: nothing to scroll.
    pub fn position(&self) -> Option<f32> {
        let most = self.term.history_size();
        (most > 0).then(|| (self.back() as f32 - self.above) / most as f32)
    }

    pub fn to_end(&mut self) {
        self.scroll(f32::MIN);
    }

    /// Whole lines rolled by a wheel or a finger, up when more than 0: to the program if it wants them (`less`, a mouse in `htop`),
    /// else through what was. What to write.
    pub fn roll(&mut self, lines: i32, at: Place) -> Vec<u8> {
        if self.mode(TermMode::MOUSE_MODE) {
            let button = if lines > 0 { 64 } else { 65 };
            return (0..lines.abs()).flat_map(|_| self.mouse(button, at, true)).collect();
        }
        if self.mode(TermMode::ALT_SCREEN) {
            if !self.mode(TermMode::ALTERNATE_SCROLL) {
                return vec![];
            }
            let key = Stroke::key(if lines > 0 { Key::Up } else { Key::Down }, Mods::default());
            return keys::bytes(&key, *self.term.mode()).unwrap_or_default().repeat(lines.unsigned_abs() as usize);
        }
        self.scroll(lines as f32);
        vec![]
    }

    /// Rolling goes to the program: in whole lines, without flying on.
    pub fn rolls_program(&self) -> bool {
        self.mode(TermMode::MOUSE_MODE | TermMode::ALT_SCREEN)
    }

    /// A tap for a program that wants the mouse.
    pub fn click(&self, at: Place) -> Vec<u8> {
        if !self.mode(TermMode::MOUSE_MODE) { vec![] } else { [self.mouse(0, at, true), self.mouse(0, at, false)].concat() }
    }

    fn mouse(&self, button: u8, at: Place, down: bool) -> Vec<u8> {
        let col = (at.0.max(0.0) as usize).min(self.size.cols as usize - 1) + 1;
        let row = (at.1.max(0.0) as usize).min(self.size.rows as usize - 1) + 1;
        if self.mode(TermMode::SGR_MOUSE) {
            return format!("\x1b[<{button};{col};{row}{}", if down { 'M' } else { 'm' }).into_bytes();
        }
        // the old way ends at column 223, and doesn't say which button went up
        let n = |v: usize| (v + 32).min(255) as u8;
        vec![0x1b, b'[', b'M', if down { button } else { 3 } + 32, n(col), n(row)]
    }

    // ------------------------------------------------ the cursor of what is typed
    /// Arrow keys move a cursor here: a program that has the whole screen or reads the mouse itself has to have asked for them
    /// (application cursor keys), as editors do, and tmux.
    pub fn takes_arrows(&self) -> bool {
        !self.mode(TermMode::ALT_SCREEN | TermMode::MOUSE_MODE) || self.mode(TermMode::APP_CURSOR)
    }

    /// The arrows that take the cursor to a tapped cell of the line that is being typed; none unless that line is known for
    /// sure: a line editor is reading (it asks for pastes in brackets), and the cell is in the line the cursor is in, with
    /// its wrapped rows.
    pub fn walk_to(&self, at: Place) -> Vec<u8> {
        let mode = *self.term.mode();
        let elsewhere = mode.intersects(TermMode::ALT_SCREEN | TermMode::MOUSE_MODE) || !mode.contains(TermMode::SHOW_CURSOR);
        if !mode.contains(TermMode::BRACKETED_PASTE) || elsewhere || self.back() != 0 || at.0 < 0.0 || at.1 < 0.0 {
            return vec![];
        }
        let (grid, cols) = (self.term.grid(), self.term.columns() as i32);
        let cursor = grid.cursor.point;
        let (top, bottom) = (-(self.term.history_size() as i32), self.term.screen_lines() as i32 - 1);
        let wraps = |l: i32| grid[Line(l)][Column(cols as usize - 1)].flags.contains(Flags::WRAPLINE);
        let (mut first, mut last) = (cursor.line.0, cursor.line.0);
        while first > top && wraps(first - 1) {
            first -= 1;
        }
        while last < bottom && wraps(last) {
            last += 1;
        }
        let row = at.1 as i32;
        if row < first || row > last {
            return vec![];
        }
        // cells counted from the start of the cursor's row
        let cell = |n: i32| &grid[Line(cursor.line.0 + n.div_euclid(cols))][Column(n.rem_euclid(cols) as usize)];
        let from = cursor.column.0 as i32;
        // not past what is written: there an arrow may take what a shell proposes
        let end = (from..(last - cursor.line.0 + 1) * cols).rev().find(|n| cell(*n).c != ' ').map_or(from, |n| n + 1);
        let to = ((row - cursor.line.0) * cols + (at.0 as i32).min(cols - 1)).min(end);
        let spacer = Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER;
        let letters = (from.min(to)..from.max(to)).filter(|n| !cell(*n).flags.intersects(spacer)).count();
        let key = Stroke::key(if to < from { Key::Left } else { Key::Right }, Mods::default());
        keys::bytes(&key, mode).unwrap_or_default().repeat(letters)
    }

    // ------------------------------------------------ typing
    /// What a key writes.
    pub fn stroke(&self, s: &Stroke) -> Option<Vec<u8>> {
        keys::bytes(s, *self.term.mode())
    }

    /// What a paste writes: a program that asked for it can tell it from typing.
    pub fn paste(&self, text: &str) -> Vec<u8> {
        // no control characters: the text could end the brackets itself and go on as typed commands
        let text = text.replace("\r\n", "\n");
        let text: String = text.chars().filter(|c| matches!(c, '\n' | '\t') || !c.is_control()).map(|c| if c == '\n' { '\r' } else { c }).collect();
        let text = text[..text.floor_char_boundary(MOST_TEXT)].to_string();
        if self.mode(TermMode::BRACKETED_PASTE) { format!("\x1b[200~{text}\x1b[201~") } else { text }.into_bytes()
    }

    // ------------------------------------------------ selecting
    fn point(&self, at: Place) -> (Point, Side) {
        let (last_col, last_row) = (self.size.cols as f32 - 1.0, self.size.rows as f32 - 1.0 + (self.above > 0.0) as u8 as f32);
        let (x, y) = (at.0.clamp(0.0, last_col + 0.99), (at.1 + self.above).clamp(0.0, last_row));
        let side = if x.fract() < 0.5 { Side::Left } else { Side::Right };
        (Point::new(Line(y as i32 - self.back() as i32), Column(x as usize)), side)
    }

    /// The word there; false: there is none.
    pub fn select_word(&mut self, at: Place) -> bool {
        let (p, side) = self.point(at);
        self.term.selection = Some(Selection::new(SelectionType::Semantic, p, side));
        self.view = None;
        let word = self.selected().is_some();
        if !word {
            self.term.selection = None;
        }
        word
    }

    /// From the word to there, in whole words.
    pub fn select_to(&mut self, at: Place) {
        let (p, side) = self.point(at);
        if let Some(s) = &mut self.term.selection {
            s.update(p, side);
            self.view = None;
        }
    }

    pub fn select_none(&mut self) {
        if self.term.selection.take().is_some() {
            self.view = None;
        }
    }

    pub fn selected(&self) -> Option<String> {
        self.term.selection_to_string().filter(|s| !s.trim().is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::colors::{LEGIBLE, contrast};
    use mship_liquid::theme::Theme;

    fn screen(cols: u16, rows: u16) -> Screen {
        Screen::new(Size { cols, rows, cell: (12, 24) }, &Theme::default().terminal)
    }

    fn view(s: &mut Screen) -> View {
        s.view(&Theme::default().terminal)
    }

    fn rows(s: &mut Screen) -> Vec<String> {
        let v = view(s);
        v.cells.cells.chunks(v.cells.cols).map(|r| r.iter().map(|c| c.c).collect::<String>().trim_end().to_string()).collect()
    }

    fn cell(s: &mut Screen, col: usize, row: usize) -> Cell {
        let v = view(s);
        v.cells.cells[row * v.cells.cols + col]
    }

    #[test]
    fn output_becomes_cells_with_colours_and_flags() {
        let mut s = screen(20, 3);
        s.feed("\x1b[1;31mred\x1b[0m \x1b[4;38;2;1;2;3mown\x1b[0m \x1b[7mback\x1b[0m e\u{301}\r\n\x1b[9;48;5;196mx\x1b[0;8mhid".as_bytes());
        assert_eq!(rows(&mut s), ["red own back é", "x", ""]);
        let t = Theme::default().terminal;
        let red = cell(&mut s, 0, 0);
        assert_eq!((red.fg, red.bg, red.flags), (t.red.rgba(), 0, Cell::BOLD));
        assert_eq!((cell(&mut s, 4, 0).fg, cell(&mut s, 4, 0).flags), (0x010203ff, Cell::UNDERLINE));
        assert_eq!((cell(&mut s, 8, 0).fg, cell(&mut s, 8, 0).bg), (t.background.rgba() | 255, t.text.rgba()));
        let x = cell(&mut s, 0, 1);
        assert_eq!((x.bg, x.flags), (0xff0000ff, Cell::STRIKE));
        assert!(contrast(x.fg, x.bg) >= LEGIBLE);
    }

    #[test]
    fn a_wide_letter_takes_two_cells_and_wraps_whole() {
        let mut s = screen(5, 3);
        s.feed("ab\u{6f22}c\u{5b57}".as_bytes());
        assert_eq!((cell(&mut s, 2, 0).flags, cell(&mut s, 3, 0).flags), (Cell::WIDE, Cell::WIDE_END));
        // the second one doesn't fit any more
        assert_eq!((cell(&mut s, 4, 0).c, cell(&mut s, 0, 1).c, cell(&mut s, 0, 1).flags), ('c', '\u{5b57}', Cell::WIDE));
        s.feed(b"\x1b[1;3H");
        let c = view(&mut s).cursor.unwrap();
        assert!(c.wide && (c.col, c.row) == (2, 0));
    }

    #[test]
    fn the_cursor_has_its_shapes_and_can_be_hidden() {
        let mut s = screen(10, 2);
        let mut shape = |b: &[u8]| {
            s.feed(b);
            view(&mut s).cursor.map(|c| c.shape)
        };
        assert_eq!(shape(b"ab"), Some(CursorShape::Block));
        assert_eq!(shape(b"\x1b[4 q"), Some(CursorShape::Underline));
        assert_eq!(shape(b"\x1b[6 q"), Some(CursorShape::Beam));
        assert_eq!(shape(b"\x1b[?25l"), None);
        assert_eq!(shape(b"\x1b[?25h\x1b[0 q"), Some(CursorShape::Block));
    }

    /// (arrows, to the left) that a tap on this cell writes
    fn walked(s: &Screen, col: f32, row: f32) -> (usize, bool) {
        let b = String::from_utf8(s.walk_to((col + 0.5, row + 0.5))).unwrap();
        let n = b.len() / 3;
        assert!(b.is_empty() || b == "\x1b[D".repeat(n) || b == "\x1b[C".repeat(n), "{b:?}");
        (n, b.ends_with('D'))
    }

    #[test]
    fn a_tap_takes_the_cursor_only_along_the_line_that_is_typed() {
        let mut s = screen(10, 6);
        s.feed(b"old out\r\n$ hello world");
        // nothing says that a line editor reads
        assert_eq!(walked(&s, 4.0, 1.0).0, 0);
        s.feed(b"\x1b[?2004h");
        // "$ hello wo" / "rld", the cursor behind it
        assert_eq!(walked(&s, 4.0, 1.0), (9, true));
        assert_eq!(walked(&s, 1.0, 2.0), (2, true));
        // not past what is written, and not in other lines
        assert_eq!(walked(&s, 9.0, 2.0).0, 0);
        assert_eq!(walked(&s, 2.0, 0.0).0, 0);
        assert_eq!(walked(&s, 2.0, 4.0).0, 0);
        s.feed(b"\x1b[1A\x1b[4G");
        assert_eq!(walked(&s, 9.0, 2.0), (10, false));
        for mode in ["\x1b[?1049h", "\x1b[?1000h", "\x1b[?25l"] {
            let mut s = screen(10, 6);
            s.feed(format!("\x1b[?2004h{mode}$ hello").as_bytes());
            assert_eq!(walked(&s, 2.0, 0.0).0, 0, "{mode:?}");
        }
        // a letter that is two cells wide takes one arrow
        let mut s = screen(10, 2);
        s.feed("\x1b[?2004h$ a\u{6f22}b".as_bytes());
        assert_eq!(walked(&s, 2.0, 0.0), (3, true));
    }

    #[test]
    fn another_width_wraps_the_lines_anew() {
        let mut s = screen(10, 4);
        s.feed(b"0123456789abc\r\n$ ");
        assert_eq!(rows(&mut s), ["0123456789", "abc", "$", ""]);
        s.resize(Size { cols: 20, rows: 3, cell: (12, 24) });
        assert_eq!(rows(&mut s), ["0123456789abc", "$", ""]);
        // never nothing, whatever the keyboard leaves
        s.resize(Size { cols: 0, rows: 0, cell: (12, 24) });
        assert_eq!(s.size(), Size { cols: 2, rows: 1, cell: (12, 24) });
    }

    #[test]
    fn ten_thousand_lines_are_kept_and_scrolled_by_parts() {
        let mut s = screen(10, 3);
        for i in 0..12_000 {
            s.feed(format!("{i}\r\n").as_bytes());
        }
        assert_eq!(rows(&mut s), ["11998", "11999", ""]);
        assert!(!s.scroll(-1.0) && s.scroll(1.5));
        // one and a half lines back: half of the topmost is out of the picture, and one more row is needed below
        let v = view(&mut s);
        assert_eq!((v.above, rows(&mut s)), (0.5, vec!["11996".into(), "11997".into(), "11998".into(), "11999".into()]));
        // new output doesn't move what is being read
        s.feed(b"new\r\n");
        assert_eq!(rows(&mut s)[0], "11996");
        s.scroll(f32::MAX);
        assert_eq!((rows(&mut s)[0].as_str(), s.position()), ("1999", Some(1.0)));
        s.to_end();
        assert_eq!((rows(&mut s)[1].as_str(), s.position()), ("new", Some(0.0)));
    }

    #[test]
    fn a_full_screen_program_gives_the_screen_back() {
        let mut s = screen(10, 3);
        s.feed(b"1\r\n2\r\n3\r\n4");
        s.scroll(1.0);
        s.feed(b"\x1b[?1049h\x1b[Hmenu");
        assert_eq!(rows(&mut s), ["menu", "", ""]);
        // a wheel is its arrows
        assert!(s.rolls_program());
        assert_eq!((s.roll(2, (0.0, 0.0)), s.roll(-1, (0.0, 0.0))), (b"\x1b[A\x1b[A".to_vec(), b"\x1b[B".to_vec()));
        s.feed(b"\x1b[?1049l");
        s.to_end();
        assert_eq!(rows(&mut s), ["2", "3", "4"]);
        assert_eq!((s.roll(1, (0.0, 0.0)), rows(&mut s)[0].as_str()), (vec![], "1"));
    }

    #[test]
    fn a_program_with_a_mouse_gets_taps_and_wheels() {
        let mut s = screen(10, 3);
        assert!(s.click((3.0, 1.0)).is_empty());
        s.feed(b"\x1b[?1000h");
        assert_eq!(s.click((3.4, 1.9)), b"\x1b[M $\"\x1b[M#$\"");
        s.feed(b"\x1b[?1006h");
        assert_eq!(s.click((3.4, 99.0)), b"\x1b[<0;4;3M\x1b[<0;4;3m");
        assert_eq!(s.roll(-1, (0.0, 0.0)), b"\x1b[<65;1;1M");
    }

    #[test]
    fn a_word_is_selected_and_grows_with_the_finger() {
        let mut s = screen(30, 3);
        s.feed("ls /srv/a-b.txt (two words)\r\nnext".as_bytes());
        assert!(s.select_word((5.2, 0.5)));
        assert_eq!(s.selected().as_deref(), Some("/srv/a-b.txt"));
        assert_eq!((cell(&mut s, 3, 0).bg != 0, cell(&mut s, 2, 0).bg), (true, 0));
        s.select_to((1.0, 1.5));
        assert_eq!(s.selected().as_deref(), Some("/srv/a-b.txt (two words)\nnext"));
        // back over its start
        s.select_to((0.0, 0.0));
        assert_eq!(s.selected().as_deref(), Some("ls /srv/a-b.txt"));
        s.select_none();
        assert!(s.selected().is_none() && !s.select_word((20.0, 2.0)) && cell(&mut s, 3, 0).bg == 0);
    }

    #[test]
    fn what_is_scrolled_back_is_selected_where_the_finger_is() {
        let mut s = screen(10, 2);
        s.feed(b"one\r\ntwo\r\nthree\r\nfour");
        s.scroll(1.5);
        // the upper half of "one" is out
        assert_eq!(rows(&mut s), ["one", "two", "three"]);
        assert!(s.select_word((0.5, 0.2)));
        assert_eq!(s.selected().as_deref(), Some("one"));
        assert!(s.select_word((0.5, 0.7)));
        assert_eq!(s.selected().as_deref(), Some("two"));
    }

    #[test]
    fn a_paste_can_not_pretend_to_be_typed() {
        let mut s = screen(10, 2);
        assert_eq!(s.paste("a\r\nb\tc\x1b[201~\x03"), b"a\rb\tc[201~");
        s.feed(b"\x1b[?2004h");
        assert_eq!(s.paste("rm\x1b[201~\nx"), b"\x1b[200~rm[201~\rx\x1b[201~");
    }

    #[test]
    fn a_programs_questions_are_answered() {
        let mut s = screen(10, 2);
        s.feed(b"ab\x1b[6n");
        assert_eq!(s.replies(), b"\x1b[1;3R");
        s.feed(b"\x1b]11;?\x07");
        let b = Theme::default().terminal.background.rgba().to_be_bytes();
        assert_eq!(s.replies(), format!("\x1b]11;rgb:{0:02x}{0:02x}/{1:02x}{1:02x}/{2:02x}{2:02x}\x07", b[0], b[1], b[2]).into_bytes());
        s.feed(b"\x1b]52;c;aGk=\x07");
        assert_eq!((s.copied().as_deref(), s.copied()), (Some("hi"), None));
        // it may not read the clipboard
        s.feed(b"\x1b]52;c;?\x07");
        assert!(s.replies().is_empty());
    }

    #[test]
    fn changes_that_belong_together_are_shown_together_or_late() {
        let mut s = screen(10, 2);
        s.feed(b"\x1b[?2026hhalf");
        assert!(s.due().is_some() && rows(&mut s)[0].is_empty());
        s.overdue();
        assert!(s.due().is_none() && rows(&mut s)[0] == "half");
    }

    #[test]
    fn what_did_not_change_is_not_made_again() {
        let mut s = screen(10, 2);
        s.feed(b"x");
        assert!(Arc::ptr_eq(&view(&mut s).cells, &view(&mut s).cells));
    }

    #[test]
    fn garbage_never_panics() {
        let bits: [&[u8]; 14] = [b"\x1b[", b"\x1b]", b"\x1bP", b";", b"9999999999", b"m", b"H", b"\x1b[?1049h", b"\xff\xfe", "漢".as_bytes(), b"\x07", b"r", b"\x1b[S", b"\n"];
        let (mut s, mut seed) = (screen(7, 4), 1u64);
        let mut next = move |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        for _ in 0..20_000 {
            match next(12) {
                0 => s.resize(Size { cols: next(12) as u16, rows: next(6) as u16, cell: (1, 1) }),
                1 => _ = s.scroll(next(9) as f32 * 0.7 - 2.5),
                2 => _ = s.select_word((next(9) as f32, next(9) as f32)),
                3 => s.select_to((next(9) as f32, next(9) as f32)),
                4 => _ = (view(&mut s), s.selected()),
                _ => s.feed(bits[next(bits.len())]),
            }
        }
    }
}
