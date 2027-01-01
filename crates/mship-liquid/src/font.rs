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

/// How large a line is (dp), as the renderer draws it at `scale` px per dp.
pub fn measure(text: &str, face: Face, dot: f32, scale: f32) -> Vec2 {
    let (w, h) = cell(face);
    let d = dot_px(dot, scale) / scale;
    vec2(text.chars().count() as f32 * w as f32 * d, h as f32 * d)
}

/// How many letters fit into `width` dp; the little extra keeps a line's own width from losing its last letter to rounding.
fn cells(face: Face, dot: f32, scale: f32, width: f32) -> usize {
    (width / measure("x", face, dot, scale).x + 1e-3).floor().max(0.0) as usize
}

/// The text in at most `width` dp, cut with "…".
pub fn fit(text: &str, face: Face, dot: f32, scale: f32, width: f32) -> String {
    let n = cells(face, dot, scale, width);
    if text.chars().count() <= n {
        return text.into();
    }
    let cut: String = text.chars().take(n.saturating_sub(1)).collect();
    if n == 0 { String::new() } else { format!("{}…", cut.trim_end()) }
}

/// Words into lines of at most `width` dp (a word that is longer is broken).
pub fn wrap(text: &str, face: Face, dot: f32, scale: f32, width: f32) -> Vec<String> {
    let n = cells(face, dot, scale, width).max(1);
    let mut lines = vec![String::new()];
    for word in text.split_whitespace() {
        let mut word: Vec<char> = word.chars().collect();
        loop {
            let line = lines.last_mut().unwrap();
            let used = line.chars().count();
            let gap = usize::from(used > 0);
            if used + gap + word.len() <= n {
                line.extend(std::iter::repeat_n(' ', gap).chain(word));
                break;
            }
            if used == 0 {
                line.extend(word.drain(..n));
            }
            lines.push(String::new());
        }
    }
    if lines.len() > 1 && lines.last().is_some_and(String::is_empty) {
        lines.pop();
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

    #[test]
    fn a_long_text_is_cut_with_an_ellipsis() {
        let one = measure("x", Face::Regular, 2.0, 2.75).x;
        assert_eq!(fit("PixelOS", Face::Regular, 2.0, 2.75, one * 7.0), "PixelOS");
        assert_eq!(fit("PixelOS", Face::Regular, 2.0, 2.75, one * 6.0), "Pixel…");
        assert_eq!(fit("My phone", Face::Regular, 2.0, 2.75, one * 4.0), "My…");
        assert_eq!(fit("PixelOS", Face::Regular, 2.0, 2.75, one * 0.5), "");
        assert_eq!(fit("", Face::Regular, 2.0, 2.75, 0.0), "");
        for n in 1..60 {
            let text = "x".repeat(n);
            assert_eq!(fit(&text, Face::Small, 1.3, 2.75, measure(&text, Face::Small, 1.3, 2.75).x), text);
        }
    }

    #[test]
    fn words_wrap_and_a_long_one_is_broken() {
        let wrap = |t, n: f32| wrap(t, Face::Small, 1.0, 1.0, n * 6.0);
        assert_eq!(wrap("one two three", 7.0), ["one two", "three"]);
        assert_eq!(wrap("a abcdefghij b", 4.0), ["a", "abcd", "efgh", "ij b"]);
        assert_eq!(wrap("abcd", 4.0), ["abcd"]);
        assert_eq!(wrap("", 4.0), [""]);
        assert_eq!(wrap("ab", 0.0), ["a", "b"]);
    }
}
