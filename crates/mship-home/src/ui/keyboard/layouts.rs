//! Which keys there are, row by row, and what a held key offers.

use super::{Kind, Lang, Pg};
use crate::input::Key;

/// What a key is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Cap {
    /// writes this; with shift its capital
    Char(char),
    /// a key that writes nothing, with the word on it
    Named(Key, &'static str),
    Space,
    Enter,
    Backspace,
    Shift,
    Ctrl,
    Alt,
    To(Pg),
    /// the next language
    Globe,
}

/// A row: its keys and how wide each is, in the row's own units; `inset` units stay free at both ends.
pub struct Row {
    pub keys: Vec<(Cap, f32)>,
    pub inset: f32,
    /// one of the terminal's two rows of keys a phone's keyboard doesn't have: lower than the others
    pub low: bool,
}

fn row(keys: Vec<(Cap, f32)>) -> Row {
    Row { keys, inset: 0.0, low: false }
}

fn chars(s: &str) -> Vec<(Cap, f32)> {
    s.chars().map(|c| (Cap::Char(c), 1.0)).collect()
}

/// `first`, the letters or signs of `s`, and backspace.
fn framed(first: Cap, s: &str) -> Row {
    let mut k = vec![(first, 1.5)];
    k.extend(chars(s));
    k.push((Cap::Backspace, 1.5));
    row(k)
}

pub fn rows(kind: Kind, page: Pg, lang: Lang, globe: bool) -> Vec<Row> {
    if kind == Kind::Number {
        return number();
    }
    let mut v = vec![];
    if kind == Kind::Terminal {
        v.extend(terminal());
    }
    match page {
        Pg::Letters => match lang {
            Lang::English => v.extend([
                row(chars("qwertyuiop")),
                Row { inset: 0.5, ..row(chars("asdfghjkl")) },
                framed(Cap::Shift, "zxcvbnm"),
            ]),
            Lang::German => v.extend([row(chars("qwertzuiopü")), row(chars("asdfghjklöä")), framed(Cap::Shift, "yxcvbnmß")]),
        },
        Pg::Signs => v.extend([row(chars("1234567890")), row(chars("@#$_&-+()/")), framed(Cap::To(Pg::More), "*\"':;!?")]),
        Pg::More => v.extend([row(chars("~`|\\^°{}[]")), row(chars("<>%=€£¥§µ×")), framed(Cap::To(Pg::Signs), "•÷±¿¡«»")]),
    }
    // as many units as the rows above, so that the keys line up
    let units = if page == Pg::Letters && lang == Lang::German { 11.0 } else { 10.0 };
    v.push(bottom(kind, page, globe, units));
    v
}

fn bottom(kind: Kind, page: Pg, globe: bool, units: f32) -> Row {
    let to = if page == Pg::Letters { Pg::Signs } else { Pg::Letters };
    let mut k = vec![(Cap::To(to), 1.5)];
    if globe {
        k.push((Cap::Globe, 1.0));
    }
    let (before, after): (&str, &str) = if kind == Kind::Url && page == Pg::Letters { (":/", "-.") } else { (",", ".") };
    k.extend(chars(before));
    let taken = 1.5 * 2.0 + if globe { 1.0 } else { 0.0 } + (before.len() + after.len()) as f32;
    k.push((Cap::Space, units - taken));
    k.extend(chars(after));
    k.push((Cap::Enter, 1.5));
    row(k)
}

/// The keys a terminal needs besides: as in Termux, the arrows where a keyboard has them.
fn terminal() -> [Row; 2] {
    let named = |k, w| (Cap::Named(k, w), 1.0);
    let c = |c| (Cap::Char(c), 1.0);
    let (home, up, end) = (named(Key::Home, "Home"), named(Key::Up, "↑"), named(Key::End, "End"));
    let a = vec![named(Key::Escape, "Esc"), c('|'), c('/'), c('-'), c('~'), home, up, end];
    let b = vec![
        named(Key::Tab, "Tab"),
        (Cap::Ctrl, 1.0),
        (Cap::Alt, 1.0),
        named(Key::PageUp, "PgUp"),
        named(Key::PageDown, "PgDn"),
        named(Key::Left, "←"),
        named(Key::Down, "↓"),
        named(Key::Right, "→"),
    ];
    [Row { low: true, ..row(a) }, Row { low: true, ..row(b) }]
}

/// Digits, and what an address or a decimal number is written with.
fn number() -> Vec<Row> {
    let c = |c| (Cap::Char(c), 1.0);
    vec![
        row(vec![c('1'), c('2'), c('3'), (Cap::Backspace, 1.0)]),
        row(vec![c('4'), c('5'), c('6'), c('-')]),
        row(vec![c('7'), c('8'), c('9'), c(':')]),
        row(vec![c('.'), c('0'), c('/'), (Cap::Enter, 1.0)]),
    ]
}

/// What a held key offers, the likeliest first.
pub fn held(lang: Lang, c: char) -> &'static str {
    let german = lang == Lang::German;
    // the top row's digits, where there is no row of them
    match c {
        'q' => "1",
        'w' => "2",
        'e' => "3éèêëęė€",
        'r' => "4ř",
        't' => "5ťþ",
        'y' if !german => "6ýÿ",
        'z' if german => "6žźż",
        'u' if german => "7ùúûūů",
        'u' => "7üùúûūů",
        'i' => "8íìîïī",
        'o' if german => "9óòôõøœ",
        'o' => "9öóòôõøœ",
        'p' => "0",
        'a' if german => "@àáâãåæą",
        'a' => "àáâäãåæą",
        's' if german => "ßśšş",
        's' => "ßśšş$",
        'd' => "ďð",
        'g' => "ğ",
        'l' => "łľ",
        'z' => "žźż",
        'y' => "ýÿ",
        'c' => "çćč",
        'n' => "ñńň",
        'ü' => "ùúû",
        'ö' => "óòôø",
        'ä' => "àáâå",
        '.' => "?!,:;'\"-…",
        ',' => ";:'\"",
        '-' => "_–—·",
        '/' => "\\|",
        '$' => "€£¥¢",
        '"' => "„“”«»",
        '\'' => "‘’‚´",
        '0' => "°",
        '?' => "¿",
        '!' => "¡",
        _ => "",
    }
}
