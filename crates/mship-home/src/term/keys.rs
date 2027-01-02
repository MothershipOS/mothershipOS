//! What a key writes to the program in the terminal: xterm's sequences.

use alacritty_terminal::term::TermMode;

use crate::input::{Key, Mods, Stroke, Typed};

/// None: the phone's back is no key of a terminal.
pub fn bytes(s: &Stroke, mode: TermMode) -> Option<Vec<u8>> {
    let m = s.mods;
    let key = match &s.typed {
        Typed::Text(t) => return Some(text(t, m)),
        Typed::Key(k) => *k,
    };
    // 1, and what is held
    let held = 1 + m.shift as u8 + 2 * m.alt as u8 + 4 * m.ctrl as u8;
    let alt = |b: &str| if m.alt { format!("\x1b{b}") } else { b.into() };
    let letter = |c: char, application: bool| match held {
        1 if application => format!("\x1bO{c}"),
        1 => format!("\x1b[{c}"),
        n => format!("\x1b[1;{n}{c}"),
    };
    let number = |k: u8| if held == 1 { format!("\x1b[{k}~") } else { format!("\x1b[{k};{held}~") };
    let cursor = mode.contains(TermMode::APP_CURSOR);
    let s = match key {
        Key::Enter => alt("\r"),
        Key::Backspace => alt(if m.ctrl { "\x08" } else { "\x7f" }),
        Key::Tab if m.shift => "\x1b[Z".into(),
        Key::Tab => alt("\t"),
        Key::Escape => alt("\x1b"),
        Key::Up => letter('A', cursor),
        Key::Down => letter('B', cursor),
        Key::Right => letter('C', cursor),
        Key::Left => letter('D', cursor),
        Key::Home => letter('H', cursor),
        Key::End => letter('F', cursor),
        Key::Insert => number(2),
        Key::Delete => number(3),
        Key::PageUp => number(5),
        Key::PageDown => number(6),
        Key::F(n @ 1..=4) => letter(char::from(b'P' + n - 1), true),
        Key::F(n @ 5..=12) => number([15, 17, 18, 19, 20, 21, 23, 24][n as usize - 5]),
        Key::F(_) | Key::Back => return None,
    };
    Some(s.into_bytes())
}

fn text(t: &str, m: Mods) -> Vec<u8> {
    let mut out = vec![];
    if m.alt {
        out.push(0x1b);
    }
    let mut letters = t.chars();
    match (letters.next().filter(|_| m.ctrl).and_then(control), letters.next()) {
        (Some(c), None) => out.push(c),
        _ => out.extend(t.bytes()),
    }
    out
}

/// The control character of a key, as xterm has them: Ctrl and the digits are those without a letter.
fn control(c: char) -> Option<u8> {
    Some(match c {
        'a'..='z' | 'A'..='Z' => c as u8 & 0x1f,
        '@' | ' ' | '2' => 0,
        '[' | '{' | '3' => 0x1b,
        '\\' | '|' | '4' => 0x1c,
        ']' | '}' | '5' => 0x1d,
        '^' | '~' | '6' => 0x1e,
        '_' | '/' | '7' => 0x1f,
        '?' | '8' => 0x7f,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_write_what_xterm_writes() {
        let none = Mods::default();
        let (shift, alt, ctrl) = (Mods { shift: true, ..none }, Mods { alt: true, ..none }, Mods { ctrl: true, ..none });
        let all = Mods { shift: true, alt: true, ctrl: true, logo: false };
        let key = |k, m| Stroke::key(k, m);
        let text = Stroke::text;
        let table: &[(Stroke, &str)] = &[
            (text("a", none), "a"),
            (text("Ž", none), "Ž"),
            (text("a", alt), "\x1ba"),
            (text("c", ctrl), "\x03"),
            (text("C", Mods { shift: true, ..ctrl }), "\x03"),
            (text("c", Mods { alt: true, ..ctrl }), "\x1b\x03"),
            (text(" ", ctrl), "\0"),
            (text("[", ctrl), "\x1b"),
            (text("/", ctrl), "\x1f"),
            (text("é", ctrl), "é"),
            (key(Key::Enter, none), "\r"),
            (key(Key::Enter, alt), "\x1b\r"),
            (key(Key::Backspace, none), "\x7f"),
            (key(Key::Backspace, ctrl), "\x08"),
            (key(Key::Backspace, alt), "\x1b\x7f"),
            (key(Key::Tab, none), "\t"),
            (key(Key::Tab, shift), "\x1b[Z"),
            (key(Key::Escape, none), "\x1b"),
            (key(Key::Up, none), "\x1b[A"),
            (key(Key::Down, shift), "\x1b[1;2B"),
            (key(Key::Right, ctrl), "\x1b[1;5C"),
            (key(Key::Left, alt), "\x1b[1;3D"),
            (key(Key::Home, none), "\x1b[H"),
            (key(Key::End, all), "\x1b[1;8F"),
            (key(Key::Insert, none), "\x1b[2~"),
            (key(Key::Delete, ctrl), "\x1b[3;5~"),
            (key(Key::PageUp, none), "\x1b[5~"),
            (key(Key::PageDown, alt), "\x1b[6;3~"),
            (key(Key::F(1), none), "\x1bOP"),
            (key(Key::F(4), shift), "\x1b[1;2S"),
            (key(Key::F(5), none), "\x1b[15~"),
            (key(Key::F(6), none), "\x1b[17~"),
            (key(Key::F(10), none), "\x1b[21~"),
            (key(Key::F(12), ctrl), "\x1b[24;5~"),
        ];
        for (s, want) in table {
            assert_eq!(String::from_utf8(bytes(s, TermMode::default()).unwrap()).unwrap(), *want, "{s:?}");
        }
        assert_eq!((bytes(&key(Key::Back, none), TermMode::default()), bytes(&key(Key::F(13), none), TermMode::default())), (None, None));
    }

    #[test]
    fn a_program_may_want_other_arrows() {
        let app = TermMode::APP_CURSOR;
        let b = |k, mods| String::from_utf8(bytes(&Stroke::key(k, mods), app).unwrap()).unwrap();
        assert_eq!((b(Key::Up, Mods::default()), b(Key::Home, Mods::default())), ("\x1bOA".into(), "\x1bOH".into()));
        // with something held they are the usual ones
        assert_eq!(b(Key::Up, Mods { ctrl: true, ..Mods::default() }), "\x1b[1;5A");
    }
}
