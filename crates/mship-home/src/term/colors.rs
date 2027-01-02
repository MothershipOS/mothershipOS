//! The colours programs ask for, as the theme has them. A letter in one of the 16 is always legible on what is behind it.

use std::collections::HashMap;

use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color as Ansi, NamedColor, Rgb};
use mship_liquid::geom::Color;
use mship_liquid::theme::Terminal;

/// WCAG AA
pub const LEGIBLE: f32 = 4.5;
/// how many pairs are remembered
const MOST: usize = 4096;

pub struct Palette {
    theme: Terminal,
    /// 0xrrggbbff by their numbers
    table: [u32; 256],
    text: u32,
    back: u32,
    selection: u32,
    known: HashMap<(u32, u32), u32>,
}

impl Palette {
    pub fn new(t: &Terminal) -> Palette {
        let mut table = [0; 256];
        t.sixteen().iter().zip(&mut table).for_each(|(c, to)| *to = solid(*c));
        // xterm's: a cube of 6 x 6 x 6, then 24 greys
        let step = |n: u32| if n == 0 { 0 } else { 55 + 40 * n };
        for i in 0..216 {
            table[16 + i as usize] = join(step(i / 36), step(i / 6 % 6), step(i % 6));
        }
        for i in 0..24 {
            table[232 + i as usize] = join(8 + 10 * i, 8 + 10 * i, 8 + 10 * i);
        }
        Palette { theme: *t, table, text: solid(t.text), back: solid(t.background), selection: solid(t.selection), known: HashMap::new() }
    }

    pub fn is(&self, t: &Terminal) -> bool {
        self.theme == *t
    }

    /// A colour, and whether it is one of the theme's.
    fn find(&self, c: Ansi, set: &Colors) -> (u32, bool) {
        let n = match c {
            Ansi::Spec(c) => return (join(c.r as u32, c.g as u32, c.b as u32), false),
            Ansi::Indexed(i) => i as usize,
            Ansi::Named(NamedColor::Background) => return (self.back, true),
            Ansi::Named(n) if (n as usize) < 16 => n as usize,
            Ansi::Named(NamedColor::Cursor) => return (solid(self.theme.cursor), true),
            // the emulator itself never asks for a dim one: that is a flag
            Ansi::Named(_) => return (self.text, true),
        };
        match set[n] {
            Some(c) => (join(c.r as u32, c.g as u32, c.b as u32), false),
            None => (self.table[n], n < 16),
        }
    }

    /// A cell's two colours: its letter's, and what is behind it (alpha 0: the page).
    pub fn pair(&mut self, c: char, fg: Ansi, bg: Ansi, flags: Flags, set: &Colors, selected: bool) -> (u32, u32) {
        let plain = bg == Ansi::Named(NamedColor::Background);
        let ((mut ink, mut ours), (mut back, _)) = (self.find(fg, set), self.find(bg, set));
        let mut shown = !plain;
        if flags.contains(Flags::INVERSE) {
            (ink, back, shown) = (back, ink, true);
            ours |= plain;
        }
        if selected {
            (back, shown) = (self.selection, true);
        }
        if flags.contains(Flags::DIM) {
            ink = mix(ink, back, 0.35);
        }
        // lines and blocks are pictures; a program's own colour is its own business; what has the colour of its background is meant to
        let picture = ('\u{2500}'..='\u{259f}').contains(&c);
        if ours && c != ' ' && !picture && ink != back {
            ink = self.legible(ink, back);
        }
        (ink, if shown { back } else { 0 })
    }

    /// `ink`, lighter or darker until it is easy to read.
    fn legible(&mut self, ink: u32, back: u32) -> u32 {
        if let Some(i) = self.known.get(&(ink, back)) {
            return *i;
        }
        if self.known.len() >= MOST {
            self.known.clear();
        }
        let (white, black) = (join(255, 255, 255), join(0, 0, 0));
        let to = if contrast(white, back) > contrast(black, back) { white } else { black };
        let good = (0..=20).map(|i| mix(ink, to, i as f32 / 20.0)).find(|c| contrast(*c, back) >= LEGIBLE).unwrap_or(to);
        self.known.insert((ink, back), good);
        good
    }

    /// For a program that asks which colours there are.
    pub fn rgb(&self, n: usize, set: &Colors) -> Rgb {
        let c = match n {
            0..256 => self.find(Ansi::Indexed(n as u8), set).0,
            n if n == NamedColor::Background as usize => self.back,
            n if n == NamedColor::Cursor as usize => solid(self.theme.cursor),
            _ => self.text,
        };
        let [r, g, b, _] = c.to_be_bytes();
        Rgb { r, g, b }
    }
}

fn join(r: u32, g: u32, b: u32) -> u32 {
    r << 24 | g << 16 | b << 8 | 255
}

fn solid(c: Color) -> u32 {
    c.rgba() | 255
}

fn mix(a: u32, b: u32, t: f32) -> u32 {
    Color::hex(a).mix(Color::hex(b), t).rgba()
}

/// WCAG's ratio, 1 to 21.
pub fn contrast(a: u32, b: u32) -> f32 {
    let light = |c: u32| {
        let c = Color::hex(c);
        let l = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
        0.2126 * l(c.r) + 0.7152 * l(c.g) + 0.0722 * l(c.b)
    };
    let (a, b) = (light(a), light(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mship_liquid::theme::Theme;

    fn pair(p: &mut Palette, fg: u8, bg: Option<u8>, flags: Flags) -> (u32, u32) {
        let bg = bg.map_or(Ansi::Named(NamedColor::Background), Ansi::Indexed);
        p.pair('x', Ansi::Indexed(fg), bg, flags, &Colors::default(), false)
    }

    #[test]
    fn the_16_colours_are_legible_on_everything_of_the_themes() {
        let t = Theme::default();
        let mut p = Palette::new(&t.terminal);
        // the page shines through a little: at its brightest
        let b = t.background;
        let behind = [b.top, b.bottom, b.light_a, b.light_b, b.light_c].map(|c| contrast_over(&t.terminal, c));
        assert!(behind.iter().all(|c| *c >= LEGIBLE), "{behind:?}");
        for fg in 0..16 {
            let (ink, back) = pair(&mut p, fg, None, Flags::empty());
            assert!(back == 0 && contrast(ink, solid(t.terminal.background)) >= LEGIBLE, "{fg}");
            // only black is no colour for a letter as it is
            assert_eq!(ink == p.table[fg as usize], fg != 0, "{fg}");
            for bg in (0..16).filter(|bg| *bg != fg) {
                for flags in [Flags::empty(), Flags::INVERSE, Flags::DIM, Flags::DIM | Flags::INVERSE] {
                    let (ink, back) = pair(&mut p, fg, Some(bg), flags);
                    assert!(contrast(ink, back) >= LEGIBLE, "{fg} on {bg} {flags:?}");
                }
            }
            let (ink, back) = p.pair('x', Ansi::Indexed(fg), Ansi::Indexed(1), Flags::empty(), &Colors::default(), true);
            assert!(back == p.selection && contrast(ink, back) >= LEGIBLE, "{fg} selected");
        }
    }

    /// The least contrast of the 15 colours on the terminal's background over `c`.
    fn contrast_over(t: &Terminal, c: Color) -> f32 {
        let b = t.background;
        let over = solid(Color { a: 1.0, ..c.mix(Color { a: 1.0, ..b }, b.a) });
        t.sixteen()[1..].iter().chain([&t.text]).map(|c| contrast(solid(*c), over)).fold(f32::MAX, f32::min)
    }

    #[test]
    fn numbers_and_true_colours_are_what_programs_expect() {
        let mut p = Palette::new(&Theme::default().terminal);
        assert_eq!([p.table[16], p.table[21], p.table[196], p.table[231], p.table[232], p.table[255]], [0xff, 0x0000ffff, 0xff0000ff, 0xffffffff, 0x080808ff, 0xeeeeeeff]);
        let own = Ansi::Spec(Rgb { r: 1, g: 2, b: 3 });
        let mut set = Colors::default();
        assert_eq!(p.pair('x', own, own, Flags::empty(), &set, false), (0x010203ff, 0x010203ff));
        // one that a program changed
        set[1] = Some(Rgb { r: 9, g: 8, b: 7 });
        assert_eq!(p.pair('x', Ansi::Named(NamedColor::Red), Ansi::Named(NamedColor::Background), Flags::empty(), &set, false), (0x090807ff, 0));
        assert_eq!(p.rgb(1, &set), Rgb { r: 9, g: 8, b: 7 });
    }

    #[test]
    fn inverse_takes_the_pages_colour_for_the_letter() {
        let mut p = Palette::new(&Theme::default().terminal);
        let (ink, back) = p.pair('x', Ansi::Named(NamedColor::Foreground), Ansi::Named(NamedColor::Background), Flags::INVERSE, &Colors::default(), false);
        assert_eq!((ink, back), (p.back, p.text));
    }
}
