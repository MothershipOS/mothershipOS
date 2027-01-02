//! Letters for when nobody else can draw: 5x7 dots, capitals only.

/// Each letter's five columns, the lowest bit on top.
const LETTERS: &[(char, [u8; 5])] = &[
    ('A', [0x7e, 0x11, 0x11, 0x11, 0x7e]), ('B', [0x7f, 0x49, 0x49, 0x49, 0x36]), ('C', [0x3e, 0x41, 0x41, 0x41, 0x22]),
    ('D', [0x7f, 0x41, 0x41, 0x41, 0x3e]), ('E', [0x7f, 0x49, 0x49, 0x49, 0x41]), ('F', [0x7f, 0x09, 0x09, 0x09, 0x01]),
    ('G', [0x3e, 0x41, 0x41, 0x51, 0x32]), ('H', [0x7f, 0x08, 0x08, 0x08, 0x7f]), ('I', [0x00, 0x41, 0x7f, 0x41, 0x00]),
    ('J', [0x20, 0x40, 0x41, 0x3f, 0x01]), ('K', [0x7f, 0x08, 0x14, 0x22, 0x41]), ('L', [0x7f, 0x40, 0x40, 0x40, 0x40]),
    ('M', [0x7f, 0x02, 0x1c, 0x02, 0x7f]), ('N', [0x7f, 0x04, 0x08, 0x10, 0x7f]), ('O', [0x3e, 0x41, 0x41, 0x41, 0x3e]),
    ('P', [0x7f, 0x09, 0x09, 0x09, 0x06]), ('Q', [0x3e, 0x41, 0x51, 0x21, 0x5e]), ('R', [0x7f, 0x09, 0x19, 0x29, 0x46]),
    ('S', [0x26, 0x49, 0x49, 0x49, 0x32]), ('T', [0x01, 0x01, 0x7f, 0x01, 0x01]), ('U', [0x3f, 0x40, 0x40, 0x40, 0x3f]),
    ('V', [0x1f, 0x20, 0x40, 0x20, 0x1f]), ('W', [0x3f, 0x40, 0x38, 0x40, 0x3f]), ('X', [0x63, 0x14, 0x08, 0x14, 0x63]),
    ('Y', [0x03, 0x04, 0x78, 0x04, 0x03]), ('Z', [0x61, 0x51, 0x49, 0x45, 0x43]), (':', [0x00, 0x36, 0x36, 0x00, 0x00]),
    (',', [0x00, 0x50, 0x30, 0x00, 0x00]), ('.', [0x00, 0x60, 0x60, 0x00, 0x00]), ('-', [0x08, 0x08, 0x08, 0x08, 0x08]),
    (' ', [0; 5]),
];

/// dots from one letter to the next, and from one line to the next
const STEP: (usize, usize) = (6, 11);

/// `text` in the middle of a w x h picture of 4-byte pixels, whose rows are `pitch` bytes long.
pub fn write(b: &mut [u8], (w, h): (usize, usize), pitch: usize, text: &str) {
    const GREEN: [u8; 4] = [0x60, 0xe0, 0x50, 0xff]; // B, G, R, X
    b.fill(0);
    let lines: Vec<&str> = text.lines().collect();
    let longest = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0).max(1);
    let dot = (w * 9 / 10 / (longest * STEP.0)).min(h * 9 / 10 / (lines.len().max(1) * STEP.1)).max(1);
    let (x0, y0) = (w.saturating_sub(longest * STEP.0 * dot) / 2, h.saturating_sub(lines.len() * STEP.1 * dot) / 2);
    for (row, line) in lines.iter().enumerate() {
        for (col, c) in line.chars().enumerate() {
            let Some((_, cols)) = LETTERS.iter().find(|(l, _)| *l == c) else { continue };
            for (dx, bits) in cols.iter().enumerate() {
                for dy in (0..7).filter(|y| bits >> y & 1 == 1) {
                    let (x, y) = (x0 + (col * STEP.0 + dx) * dot, y0 + (row * STEP.1 + dy) * dot);
                    for y in y..(y + dot).min(h) {
                        for x in x..(x + dot).min(w) {
                            if let Some(p) = b.get_mut(y * pitch + x * 4..y * pitch + x * 4 + 4) {
                                p.copy_from_slice(&GREEN);
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_letter_of_the_note_is_there_and_it_fits() {
        let note = crate::owner::NOTE;
        assert_eq!(note.chars().find(|c| *c != '\n' && !LETTERS.iter().any(|(l, _)| l == c)), None);
        for (w, h) in [(1080, 2160), (1080, 2520), (1920, 1080), (320, 240)] {
            let pitch = w * 4 + 64;
            let mut b = vec![7; pitch * h];
            write(&mut b, (w, h), pitch, note);
            let lit: Vec<(usize, usize)> = (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).filter(|(x, y)| b[y * pitch + x * 4 + 1] != 0).collect();
            let edge = |f: fn(&(usize, usize)) -> usize| (lit.iter().map(f).min().unwrap(), lit.iter().map(f).max().unwrap());
            let (x, y) = (edge(|p| p.0), edge(|p| p.1));
            assert!(x.0 > 0 && x.1 < w - 1 && y.0 > 0 && y.1 < h - 1 && x.1 - x.0 > w / 2, "{w}x{h}: {x:?} {y:?}");
        }
        // smaller than one letter: no panic
        write(&mut [0; 16], (2, 2), 8, note);
    }
}
