//! The bitmap fonts (Terminus, `fonts/`): each pixel of a letter becomes a drop.

use std::sync::OnceLock;

use crate::geom::{Vec2, vec2};
use crate::scene::Face;

/// A letter: one bit a pixel, a row a number, the leftmost pixel the highest of `w` bits.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Glyph<'a> {
    pub w: u32,
    pub h: u32,
    pub rows: &'a [u32],
}

impl Glyph<'_> {
    pub fn on(&self, x: u32, y: u32) -> bool {
        x < self.w && self.rows.get(y as usize).is_some_and(|r| r >> (self.w - 1 - x) & 1 == 1)
    }
}

/// A letter's cell, in font pixels.
pub fn cell(face: Face) -> (u32, u32) {
    match face {
        Face::Small => (6, 12),
        Face::Regular | Face::Bold => (8, 16),
    }
}

/// The letter; a Latin one without its accent when the font only has that, else a box.
pub fn glyph(face: Face, c: char) -> Glyph<'static> {
    let (w, h) = cell(face);
    let font = font(face);
    let rows = font.rows(c).or_else(|| font.rows(plain(c)?)).unwrap_or(match face {
        Face::Small => &BOX_SMALL,
        Face::Regular | Face::Bold => &BOX,
    });
    Glyph { w, h, rows }
}

/// How many glyphs a [`Sheet`] has in a row.
pub const SHEET_COLS: usize = 64;

/// A face's letters side by side, a byte a font pixel (0 or 255): what a terminal's cells are drawn from. Regular has the bold ones too.
pub struct Sheet {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u8>,
}

/// The letters' places in a [`Sheet`]: those of the font, then these.
enum Extra {
    Box,
    WideLeft,
    WideRight,
}
const EXTRAS: usize = 3;

fn bold_of(face: Face) -> Option<Face> {
    (face != Face::Small).then_some(Face::Bold)
}

pub fn sheet(face: Face) -> Sheet {
    let (w, h) = cell(face);
    let missing = glyph(face, '\u{fffe}').rows;
    // a box over two cells: its left edge with the lines to the right border, and the other way round
    let edge = |right: bool| -> Vec<u32> {
        let all = (1u32 << w) - 1;
        let (side, line) = if right { (2, all & !1) } else { (1 << (w - 2), all >> 1) };
        let ink: Vec<usize> = (0..h as usize).filter(|y| missing[*y] != 0).collect();
        let (top, bottom) = (ink[0], ink[ink.len() - 1]);
        (0..h as usize).map(|y| if y == top || y == bottom { line } else if (top..bottom).contains(&y) { side } else { 0 }).collect()
    };
    let mut rows: Vec<u32> = font(face).rows.clone();
    rows.extend(missing.iter().copied().chain(edge(false)).chain(edge(true)));
    rows.extend(bold_of(face).iter().flat_map(|b| &font(*b).rows));
    let n = rows.len() / h as usize;
    let (sw, sh) = (SHEET_COLS * w as usize, n.div_ceil(SHEET_COLS) * h as usize);
    let mut px = vec![0; sw * sh];
    for (i, bits) in rows.iter().enumerate() {
        let (g, y) = (i / h as usize, i % h as usize);
        let at = (g / SHEET_COLS * h as usize + y) * sw + g % SHEET_COLS * w as usize;
        (0..w as usize).filter(|x| bits >> (w as usize - 1 - x) & 1 == 1).for_each(|x| px[at + x] = 255);
    }
    Sheet { w: sw, h: sh, px }
}

/// A cell's letter in the [`Sheet`].
pub struct Slot {
    pub n: u16,
    /// the sheet has it bold
    pub bold: bool,
    /// it stands in the middle of its cell half a font pixel further right
    pub half: bool,
}

/// `wide`: the left (false) or the right half of a letter two cells wide.
pub fn slot(face: Face, c: char, bold: bool, wide: Option<bool>) -> Slot {
    let f = font(face);
    let n = f.codes.len();
    if let Some(right) = wide {
        return Slot { n: (n + if right { Extra::WideRight } else { Extra::WideLeft } as usize) as u16, bold: false, half: false };
    }
    let h = f.h;
    let half = |f: &Font, i: usize| {
        // lines and blocks meet those of the next cell
        let joins = ('\u{2500}'..='\u{259f}').contains(&c);
        let all = f.rows[i * h..][..h].iter().fold(0, |a, r| a | r);
        !joins && all != 0 && all.trailing_zeros() == all.leading_zeros() + cell(face).0 - 32 + 1
    };
    let find = |f: &Font, c: char| f.codes.binary_search(&c).ok().or_else(|| f.codes.binary_search(&plain(c)?).ok());
    if bold
        && let Some(b) = bold_of(face).map(font)
        && let Some(i) = find(b, c)
    {
        return Slot { n: (n + EXTRAS + i) as u16, bold: true, half: half(b, i) };
    }
    let i = find(f, c);
    Slot { n: i.unwrap_or(n + Extra::Box as usize) as u16, bold: false, half: i.is_some_and(|i| half(f, i)) }
}

const BOX_SMALL: [u32; 12] = [0, 0, 0x1e, 0x12, 0x12, 0x12, 0x12, 0x12, 0x12, 0x1e, 0, 0];
const BOX: [u32; 16] = [0, 0, 0, 0x7e, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x7e, 0, 0, 0];

/// One face, parsed: the code points in order and their rows, a cell's height each.
struct Font {
    codes: Vec<char>,
    rows: Vec<u32>,
    h: usize,
}

impl Font {
    fn rows(&self, c: char) -> Option<&[u32]> {
        let i = self.codes.binary_search(&c).ok()?;
        Some(&self.rows[i * self.h..][..self.h])
    }
}

fn font(face: Face) -> &'static Font {
    static SMALL: OnceLock<Font> = OnceLock::new();
    static REGULAR: OnceLock<Font> = OnceLock::new();
    static BOLD: OnceLock<Font> = OnceLock::new();
    let (once, bdf) = match face {
        Face::Small => (&SMALL, include_str!("../fonts/ter-u12n.bdf")),
        Face::Regular => (&REGULAR, include_str!("../fonts/ter-u16n.bdf")),
        Face::Bold => (&BOLD, include_str!("../fonts/ter-u16b.bdf")),
    };
    once.get_or_init(|| parse(bdf, cell(face)))
}

/// A BDF whose letters all fill the `w` x `h` cell, as Terminus' do (a test looks).
fn parse(bdf: &str, (w, h): (u32, u32)) -> Font {
    let mut glyphs = Vec::new();
    let mut code = None;
    let mut lines = bdf.lines();
    while let Some(line) = lines.next() {
        if let Some(n) = line.strip_prefix("ENCODING ") {
            code = n.parse().ok().and_then(char::from_u32);
        } else if line == "BITMAP"
            && let Some(c) = code.take()
        {
            // a row is padded to whole bytes on the right
            let pad = w.next_multiple_of(8) - w;
            let rows: Vec<u32> = lines.by_ref().take(h as usize).map(|r| u32::from_str_radix(r, 16).unwrap_or(0) >> pad).collect();
            glyphs.push((c, rows));
        }
    }
    glyphs.sort_unstable_by_key(|g| g.0);
    Font { codes: glyphs.iter().map(|g| g.0).collect(), rows: glyphs.into_iter().flat_map(|g| g.1).collect(), h: h as usize }
}

/// A combining accent, the letters it goes on and, in the same order, what they become.
const ACCENTS: [(char, &str, &str); 14] = [
    ('\u{300}', "AEIOUaeiou", "ÀÈÌÒÙàèìòù"),
    ('\u{301}', "ACEILNORSUYZacegilnorsuyzΑΕΗΙΟΥΩαεηιουωГКгк", "ÁĆÉÍĹŃÓŔŚÚÝŹáćéǵíĺńóŕśúýźΆΈΉΊΌΎΏάέήίόύώЃЌѓќ"),
    ('\u{302}', "ACEGHIJOSUWYaceghijosuwy", "ÂĈÊĜĤÎĴÔŜÛŴŶâĉêĝĥîĵôŝûŵŷ"),
    ('\u{303}', "AINOUainou", "ÃĨÑÕŨãĩñõũ"),
    ('\u{304}', "AEIOUaeiou", "ĀĒĪŌŪāēīōū"),
    ('\u{306}', "AEGIOUaegiouУИуи", "ĂĔĞĬŎŬăĕğĭŏŭЎЙўй"),
    ('\u{307}', "CEGIZcegz", "ĊĖĠİŻċėġż"),
    ('\u{308}', "AEIOUYaeiouyΙΥιυЕІеі", "ÄËÏÖÜŸäëïöüÿΪΫϊϋЁЇёї"),
    ('\u{30a}', "AUau", "ÅŮåů"),
    ('\u{30b}', "OUou", "ŐŰőű"),
    ('\u{30c}', "CDELNRSTZcdelnrstz", "ČĎĚĽŇŘŠŤŽčďěľňřšťž"),
    ('\u{326}', "STst", "ȘȚșț"),
    ('\u{327}', "CGKLNRSTcgklnrst", "ÇĢĶĻŅŖŞŢçģķļņŗşţ"),
    ('\u{328}', "AEIUaeiu", "ĄĘĮŲąęįų"),
];

fn compose(letter: char, accent: char) -> Option<char> {
    let (_, from, to) = ACCENTS.iter().find(|a| a.0 == accent)?;
    to.chars().nth(from.chars().position(|c| c == letter)?)
}

/// What to show for a letter the font lacks.
fn plain(c: char) -> Option<char> {
    if c.is_whitespace() {
        return Some(' ');
    }
    // Vietnamese: runs of one letter, capital and small in turn
    let n = u32::from(c);
    if (0x1ea0..=0x1ef9).contains(&n) {
        let (capital, small) = match n {
            ..0x1eb8 => ('A', 'a'),
            ..0x1ec8 => ('E', 'e'),
            ..0x1ecc => ('I', 'i'),
            ..0x1ee4 => ('O', 'o'),
            ..0x1ef2 => ('U', 'u'),
            _ => ('Y', 'y'),
        };
        return Some(if n % 2 == 0 { capital } else { small });
    }
    ACCENTS.iter().find_map(|(_, from, to)| from.chars().nth(to.chars().position(|t| t == c)?)).filter(char::is_ascii)
}

/// Text as the letters can show it: one character a cell. Accents typed after their letter are put on it (or left out), tabs and
/// line ends become spaces, what has no width is dropped.
pub fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\t' | '\n' | '\u{2028}' | '\u{2029}' => out.push(' '),
            '\u{300}'..='\u{36f}' => {
                if let Some(both) = out.chars().next_back().and_then(|last| compose(last, c)) {
                    out.pop();
                    out.push(both);
                }
            }
            // soft hyphen, zero width, direction marks, emoji variants
            '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' => {}
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// A font pixel in whole device pixels (at least one).
pub fn dot_px(dot: f32, scale: f32) -> f32 {
    (dot * scale).round().max(1.0)
}

/// Empty columns between one letter's ink and the next one's, and what a space adds (font pixels).
fn spacing(face: Face) -> (i32, i32) {
    match face {
        Face::Small => (2, 4),
        Face::Regular | Face::Bold => (2, 5),
    }
}

/// The columns with ink: the first one and how many; none for a blank letter.
fn ink(g: Glyph) -> Option<(i32, i32)> {
    let all = g.rows.iter().fold(0u32, |a, r| a | r);
    let left = all.leading_zeros() + g.w - 32;
    (all != 0).then(|| (left as i32, (32 - all.leading_zeros() - all.trailing_zeros()) as i32))
}

/// Letters whose left side bends away from an r or f before them: with the usual gap a hole would be seen there.
const ROUND: &str = "acdegoqs";

/// Where the next letter goes, one letter after another. Letters are as wide as their ink; digits all as wide as the widest, so
/// that a clock or a percentage stays still.
struct Pen {
    face: Face,
    digit: i32,
    /// where the next ink starts
    x: i32,
    /// where the line ends: after the last ink or space
    end: i32,
    /// the last letter has nothing but an arm at its right (r, f): a round one may come closer
    arm: bool,
}

impl Pen {
    fn new(face: Face) -> Pen {
        let digit = ('0'..='9').filter_map(|c| ink(glyph(face, c))).map(|i| i.1).max().unwrap_or(0);
        Pen { face, digit, x: 0, end: 0, arm: false }
    }

    /// The x of the letter's cell.
    fn put(&mut self, c: char) -> i32 {
        let (gap, space) = spacing(self.face);
        let Some((left, mut w)) = ink(glyph(self.face, c)) else {
            let at = self.x;
            self.arm = false;
            self.x += space;
            self.end = self.x;
            return at;
        };
        if self.arm && ROUND.contains(c) {
            self.x -= 1;
        }
        self.arm = self.face != Face::Small && matches!(c, 'r' | 'f');
        let mut at = self.x - left;
        if c.is_ascii_digit() {
            at += (self.digit - w) / 2;
            w = self.digit;
        }
        self.end = self.x + w;
        self.x = self.end + gap;
        at
    }
}

/// Each letter with the x of its cell (font pixels, may be negative: the first letter's ink begins at 0), and the line's width.
pub fn place(text: &str, face: Face) -> (Vec<(char, i32)>, i32) {
    let mut pen = Pen::new(face);
    let letters = text.chars().map(|c| (c, pen.put(c))).collect();
    (letters, pen.end)
}

/// The width of `place`, without the list.
fn width_of(text: impl Iterator<Item = char>, face: Face) -> i32 {
    let mut pen = Pen::new(face);
    text.for_each(|c| {
        pen.put(c);
    });
    pen.end
}

/// The x (font pixels) for a caret one pixel wide before letter `index`: the blank column left of it, -1 at the start.
pub fn caret(text: &str, face: Face, index: usize) -> i32 {
    let mut pen = Pen::new(face);
    text.chars().take(index).for_each(|c| {
        pen.put(c);
    });
    pen.x - 1
}

/// How large a line is (dp), as the renderer draws it at `scale` px per dp.
pub fn measure(text: &str, face: Face, dot: f32, scale: f32) -> Vec2 {
    let d = dot_px(dot, scale) / scale;
    vec2(width_of(text.chars(), face) as f32 * d, cell(face).1 as f32 * d)
}

/// How many font pixels fit into `width` dp; the little extra keeps a line's own width from losing its last letter to rounding.
fn room(dot: f32, scale: f32, width: f32) -> i32 {
    (width * scale / dot_px(dot, scale) + 1e-3).floor() as i32
}

/// The text in at most `width` dp, cut with "…".
pub fn fit(text: &str, face: Face, dot: f32, scale: f32, width: f32) -> String {
    let room = room(dot, scale, width);
    if width_of(text.chars(), face) <= room {
        return text.into();
    }
    let mut best = String::new();
    for (end, _) in text.char_indices() {
        let head = text[..end].trim_end();
        if width_of(head.chars().chain(['…']), face) > room {
            break;
        }
        best = format!("{head}…");
    }
    best
}

/// Words into lines of at most `width` dp (a word that is longer is broken; a line has one letter at least).
pub fn wrap(text: &str, face: Face, dot: f32, scale: f32, width: f32) -> Vec<String> {
    let room = room(dot, scale, width);
    let fits = |s: &str| width_of(s.chars(), face) <= room;
    let mut lines = vec![String::new()];
    for word in text.split_whitespace() {
        let line = lines.last_mut().unwrap();
        let longer = if line.is_empty() { word.into() } else { format!("{line} {word}") };
        if fits(&longer) {
            *line = longer;
            continue;
        }
        if !line.is_empty() {
            lines.push(String::new());
        }
        for c in word.chars() {
            let line = lines.last_mut().unwrap();
            line.push(c);
            if !fits(line) && line.chars().count() > 1 {
                line.pop();
                lines.push(c.into());
            }
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    const FACES: [Face; 3] = [Face::Small, Face::Regular, Face::Bold];

    fn art(face: Face, c: char) -> Vec<String> {
        let g = glyph(face, c);
        (0..g.h).map(|y| (0..g.w).map(|x| if g.on(x, y) { '#' } else { '.' }).collect()).collect()
    }

    /// Empty areas of a letter that don't reach the cell's edge.
    fn holes(face: Face, c: char) -> usize {
        let g = glyph(face, c);
        let (w, h) = (g.w as i32 + 2, g.h as i32 + 2);
        let mut seen: Vec<bool> = (0..w * h).map(|i| i % w > 0 && i / w > 0 && g.on((i % w - 1) as u32, (i / w - 1) as u32)).collect();
        let mut areas = 0;
        for start in 0..w * h {
            let mut next = vec![start];
            areas += usize::from(!seen[start as usize]);
            while let Some(i) = next.pop() {
                if !std::mem::replace(&mut seen[i as usize], true) {
                    let (x, y) = (i % w, i / w);
                    for (x, y) in [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)] {
                        if (0..w).contains(&x) && (0..h).contains(&y) {
                            next.push(y * w + x);
                        }
                    }
                }
            }
        }
        areas - 1
    }

    #[test]
    fn a_known_letter_has_its_pixels() {
        let rows = [0, 0, 0x3c, 0x42, 0x42, 0x42, 0x42, 0x7e, 0x42, 0x42, 0x42, 0x42, 0, 0, 0, 0];
        assert_eq!(glyph(Face::Regular, 'A').rows, rows);
        assert_eq!(art(Face::Regular, 'A')[7], ".######.");
    }

    #[test]
    fn every_glyph_fills_its_cell() {
        for face in FACES {
            let (w, h) = cell(face);
            let font = font(face);
            assert!(font.codes.len() > 1300);
            assert_eq!(font.rows.len(), font.codes.len() * h as usize);
            assert!(font.rows.iter().all(|r| r >> w == 0));
            for c in ['x', 'Ž', '…', '\u{4e00}'] {
                let g = glyph(face, c);
                assert_eq!((g.w, g.h, g.rows.len()), (w, h, h as usize));
            }
        }
        for bdf in [include_str!("../fonts/ter-u12n.bdf"), include_str!("../fonts/ter-u16n.bdf"), include_str!("../fonts/ter-u16b.bdf")] {
            let mut boxes = bdf.lines().filter(|l| l.starts_with("BBX "));
            let first = boxes.next().unwrap();
            assert!(boxes.all(|b| b == first));
        }
    }

    #[test]
    fn letters_keep_their_holes() {
        for face in FACES {
            assert_eq!([holes(face, 'e'), holes(face, 'a'), holes(face, '8'), holes(face, 'l')], [1, 1, 2, 0], "{face:?}");
        }
    }

    #[test]
    fn names_of_many_languages_have_their_letters() {
        for face in FACES {
            for c in "ĚŠČŘŽÝÁÍÉŮÚĎŤŇěščřžýáíéůúďťňĽĹÔŔľĺôŕĄĆĘŁŃÓŚŹŻąćęłńóśźżÄÖÜßäöüЖЩЮЯжщюяёїєΑΒΓΔΩαβγδωά…–—„“”’•°%€→─│".chars() {
                assert!(font(face).rows(c).is_some(), "{face:?} {c}");
            }
            assert_ne!(art(face, 'š'), art(face, 's'));
        }
    }

    #[test]
    fn a_cells_letter_is_found_in_the_sheet_and_stands_in_the_middle() {
        for face in [Face::Small, Face::Regular] {
            let (w, h) = cell(face);
            let s = sheet(face);
            let ink = |n: u16| -> Vec<u32> {
                let (x0, y0) = (n as usize % SHEET_COLS * w as usize, n as usize / SHEET_COLS * h as usize);
                (0..h as usize).map(|y| (0..w as usize).fold(0, |r, x| r << 1 | (s.px[(y0 + y) * s.w + x0 + x] != 0) as u32)).collect()
            };
            for c in ('!'..='~').chain("éŽ█│".chars()) {
                let p = slot(face, c, false, None);
                assert_eq!(ink(p.n), glyph(face, c).rows, "{face:?} {c}");
                // half pixels at its left and right
                let (left, wide) = super::ink(glyph(face, c)).unwrap();
                let (left, right) = (left * 2 + p.half as i32, (w as i32 - left - wide) * 2 - p.half as i32);
                assert!(!c.is_ascii_alphanumeric() || (left - right).abs() <= 2, "{face:?} {c}: {left} {right}");
                let b = slot(face, c, true, None);
                assert_eq!((b.bold, ink(b.n)), if face == Face::Small { (false, glyph(face, c).rows.to_vec()) } else { (true, glyph(Face::Bold, c).rows.to_vec()) });
            }
            assert!(!slot(face, '│', false, None).half);
            // a letter it lacks is a box, over both cells of a wide one
            assert_eq!(ink(slot(face, '\u{4e00}', false, None).n), glyph(face, '\u{4e00}').rows);
            let (left, right) = (ink(slot(face, '\u{4e00}', false, Some(false)).n), ink(slot(face, '\u{4e00}', false, Some(true)).n));
            let top = left.iter().position(|r| *r != 0).unwrap();
            assert!(left[top] & 1 == 1 && right[top] >> (w - 1) == 1 && left[top + 1].count_ones() == 1 && right[top + 1].count_ones() == 1);
        }
    }

    #[test]
    fn a_missing_letter_is_plain_or_a_box() {
        for face in FACES {
            assert_eq!(glyph(face, 'ạ'), glyph(face, 'a'));
            assert_eq!(glyph(face, 'Ự'), glyph(face, 'U'));
            assert_eq!(glyph(face, '\u{202f}'), glyph(face, ' '));
            let missing = glyph(face, '\u{4e00}');
            assert_eq!(missing, glyph(face, '\u{1f600}'));
            assert!(missing.rows.iter().any(|r| *r != 0));
            assert!(glyph(face, ' ').rows.iter().all(|r| *r == 0));
        }
    }

    #[test]
    fn the_accent_table_lines_up() {
        for (_, from, to) in ACCENTS {
            assert_eq!(from.chars().count(), to.chars().count(), "{from} {to}");
        }
    }

    #[test]
    fn cleaning_makes_one_character_a_cell() {
        assert_eq!(clean("Z\u{30c}ofie\tMu\u{308}ller\n"), "Žofie Müller ");
        assert_eq!(clean("и\u{306}"), "й");
        assert_eq!(clean("q\u{301}\u{7}a\r\u{200b}b\u{fe0f}"), "qab");
        assert_eq!(clean("\u{301}x"), "x");
        assert_eq!(clean(""), "");
    }

    /// The pixels of a placed line.
    fn ink_of(text: &str, face: Face) -> Vec<Vec<(i32, i32)>> {
        let on = |(c, at): (char, i32)| {
            let g = glyph(face, c);
            (0..g.h).flat_map(|y| (0..g.w).filter(move |x| g.on(*x, y)).map(move |x| (at + x as i32, y as i32))).collect()
        };
        place(text, face).0.into_iter().map(on).collect()
    }

    fn printable() -> impl Iterator<Item = char> {
        (' '..='~').chain(['…', 'Ž', 'ł', 'W', 'ш'])
    }

    #[test]
    fn no_two_letters_touch_and_the_first_starts_at_the_left() {
        for face in FACES {
            for a in printable() {
                for b in printable() {
                    let text = String::from_iter([a, b]);
                    let ink = ink_of(&text, face);
                    let close = face != Face::Small && matches!(a, 'r' | 'f') && ROUND.contains(b);
                    let gap = if close { 1 } else { 2 };
                    let apart = ink[0].iter().all(|p| ink[1].iter().all(|q| q.0 - p.0 > gap));
                    assert!(apart, "{face:?} {text}");
                }
                if let Some(left) = ink_of(&a.to_string(), face)[0].iter().map(|p| p.0).min() {
                    // a narrow digit stands in the middle of a digit's width
                    assert!(left == 0 || a.is_ascii_digit() && left == 1, "{face:?} {a} {left}");
                }
                let (letters, width) = place(&a.to_string(), face);
                assert_eq!((letters.len(), width > 0), (1, true));
            }
        }
    }

    #[test]
    fn digits_are_equally_wide_and_so_is_every_colon() {
        for face in FACES {
            let w = |t: &str| place(t, face).1;
            for d in '0'..='9' {
                assert_eq!(w(&format!("1{d}:{d}0%")), w("10:00%"), "{face:?} {d}");
                assert_eq!(caret(&format!("{d}{d}"), face, 1), caret("00", face, 1));
            }
            assert!(w("i:") < w("m0"));
            assert_eq!(w(""), 0);
        }
    }

    #[test]
    fn the_caret_stands_before_its_letter() {
        for face in FACES {
            let text = "Lift 1 tb.";
            assert_eq!(caret(text, face, 0), -1);
            for (i, ink) in ink_of(text, face).iter().enumerate() {
                if let Some(left) = ink.iter().map(|p| p.0).min().filter(|_| !text.as_bytes()[i].is_ascii_digit()) {
                    assert_eq!(caret(text, face, i), left - 1);
                }
            }
            assert_eq!(caret(text, face, 99), place(text, face).1 + 1);
        }
    }

    #[test]
    fn a_long_text_is_cut_with_an_ellipsis() {
        let (face, dot, scale) = (Face::Regular, 2.0, 2.75);
        let w = |t: &str| measure(t, face, dot, scale).x;
        assert_eq!(fit("PixelOS", face, dot, scale, w("PixelOS")), "PixelOS");
        assert_eq!(fit("PixelOS", face, dot, scale, w("Pixel…")), "Pixel…");
        assert_eq!(fit("My phone", face, dot, scale, w("My p…") - 0.1), "My…");
        assert_eq!(fit("PixelOS", face, dot, scale, w("…") - 0.1), "");
        assert_eq!(fit("", face, dot, scale, 0.0), "");
    }

    #[test]
    fn fitted_and_wrapped_lines_are_never_too_wide() {
        let text = "Žofie's ubuntu 26.04 — WWW.mmmmmmmmmm iiiiiiiiiii 1111 :)";
        for face in FACES {
            for width in 20..300 {
                let width = width as f32;
                let fits = |s: &str| measure(s, face, 1.3, 2.75).x <= width + 0.01;
                assert!(fits(&fit(text, face, 1.3, 2.75, width)));
                let lines = wrap(text, face, 1.3, 2.75, width);
                assert!(lines.iter().all(|l| fits(l)), "{face:?} {width} {lines:?}");
                assert_eq!(lines.concat().replace(' ', ""), text.replace(' ', ""));
            }
        }
    }

    #[test]
    fn words_wrap_and_a_long_one_is_broken() {
        let wrap = |t, w: &str| wrap(t, Face::Small, 1.0, 1.0, measure(w, Face::Small, 1.0, 1.0).x);
        assert_eq!(wrap("one two three", "one two"), ["one two", "three"]);
        assert_eq!(wrap("a abcdefgh b", "abcd"), ["a", "abcd", "efgh", "b"]);
        assert_eq!(wrap("abcd", "abcd"), ["abcd"]);
        assert_eq!(wrap("", "abcd"), [""]);
        assert_eq!(wrap("ab", ""), ["a", "b"]);
    }

    /// `cargo test -p mship-liquid --lib print_some_words -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn print_some_words() {
        for face in FACES {
            let text = "mothershipOS PixelOS rtfl LT AV 1.,'";
            let ink: Vec<(i32, i32)> = ink_of(text, face).concat();
            for y in 0..cell(face).1 as i32 {
                let row: String = (0..place(text, face).1).map(|x| if ink.contains(&(x, y)) { '#' } else { ' ' }).collect();
                println!("{row}");
            }
        }
    }
}
