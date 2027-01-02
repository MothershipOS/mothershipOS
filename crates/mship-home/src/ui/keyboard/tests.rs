use mship_liquid::font::glyph;
use mship_liquid::geom::vec2;
use mship_liquid::scene::{Item, Scene};
use mship_liquid::theme::Theme;

use super::super::Screen;
use super::*;
use crate::input::Typed;
use crate::model::Model;

const KINDS: [Kind; 5] = [Kind::Text, Kind::Password, Kind::Number, Kind::Url, Kind::Terminal];
const LANGS: [Lang; 2] = [Lang::English, Lang::German];
const PAGES: [Pg; 3] = [Pg::Letters, Pg::Signs, Pg::More];
const SCREENS: [Screen; 2] = [Screen { px: (1080, 2160), top_inset_px: 0 }, Screen { px: (1080, 2520), top_inset_px: 60 }];

fn frame(k: &mut Keyboard, s: Screen, now: f64, dt: f32) -> (Out, f32) {
    let (theme, model) = (Theme::default(), Model::default());
    let cx = Cx { model: &model, theme: &theme, m: Metrics::new(s, &theme), now, dt, presses: &[], touch: Default::default() };
    let mut out = Out::default();
    let h = k.draw(&cx, &mut out);
    (out, h)
}

/// A keyboard that has slid up.
fn up(kind: Kind) -> Keyboard {
    let mut k = Keyboard::new();
    k.show(kind);
    for i in 0..30 {
        frame(&mut k, SCREENS[0], i as f64 * 0.1, 0.1);
    }
    k
}

fn place(k: &Keyboard, cap: Cap) -> Vec2 {
    let m = k.m.unwrap();
    k.places(&m).into_iter().find(|p| p.cap == cap).unwrap_or_else(|| panic!("no {cap:?}")).face.center()
}

fn written(v: Vec<Input>) -> String {
    let word = |i: Input| {
        let s = match i {
            Input::Stroke(s) => s,
            Input::Edit(e) => return format!("[{e:?}]"),
            i => panic!("{i:?}"),
        };
        let m = [(s.mods.ctrl, "C-"), (s.mods.alt, "A-")].iter().filter(|m| m.0).map(|m| m.1).collect::<String>();
        match s.typed {
            Typed::Text(t) => m + &t,
            Typed::Key(key) => format!("{m}<{key:?}>"),
        }
    };
    v.into_iter().map(word).collect()
}

fn tap(k: &mut Keyboard, cap: Cap, now: f64) -> String {
    let p = place(k, cap);
    let mut v = k.down(p, now);
    v.extend(k.up(p, now + 0.05));
    written(v)
}

fn caps(kind: Kind, page: Pg, lang: Lang) -> Vec<Cap> {
    rows(kind, page, lang, true).into_iter().flat_map(|r| r.keys).map(|k| k.0).collect()
}

#[test]
fn every_ascii_character_can_be_typed_in_both_languages() {
    for lang in LANGS {
        for kind in [Kind::Text, Kind::Password, Kind::Url, Kind::Terminal] {
            let mut have = vec![];
            let mut pages = vec![];
            for cap in PAGES.iter().flat_map(|p| caps(kind, *p, lang)) {
                match cap {
                    Cap::Char(c) => have.extend([c].into_iter().chain(c.to_uppercase())),
                    Cap::Space => have.push(' '),
                    Cap::To(p) => pages.push(p),
                    _ => {}
                }
            }
            let missing: String = (' '..='~').filter(|c| !have.contains(c)).collect();
            assert_eq!(missing, "", "{lang:?} {kind:?}");
            assert!(PAGES.iter().all(|p| pages.contains(p)), "{kind:?}: a page nobody gets to");
        }
    }
    assert!("qwertzäöüß".chars().all(|c| caps(Kind::Text, Pg::Letters, Lang::German).contains(&Cap::Char(c))));
    let number = caps(Kind::Number, Pg::Letters, Lang::English);
    assert!("0123456789.:/-".chars().all(|c| number.contains(&Cap::Char(c))));
    assert!(number.contains(&Cap::Enter) && number.contains(&Cap::Backspace));
}

#[test]
fn a_terminal_has_the_keys_a_phone_lacks() {
    let caps = caps(Kind::Terminal, Pg::Letters, Lang::English);
    for key in [Key::Escape, Key::Tab, Key::Left, Key::Down, Key::Up, Key::Right, Key::Home, Key::End, Key::PageUp, Key::PageDown] {
        assert!(caps.iter().any(|c| matches!(c, Cap::Named(k, _) if *k == key)), "{key:?}");
    }
    assert!(caps.contains(&Cap::Ctrl) && caps.contains(&Cap::Alt));
    assert!("|/-~".chars().all(|c| caps.contains(&Cap::Char(c))));
}

#[test]
fn every_letter_on_a_key_is_in_the_font() {
    let none = glyph(Face::Regular, '\u{e000}').rows;
    let mut all = String::from("←↑↓→");
    for lang in LANGS {
        for cap in PAGES.iter().flat_map(|p| caps(Kind::Terminal, *p, lang)) {
            if let Cap::Char(c) = cap {
                all.push(c);
                all.push_str(held(lang, c));
            }
        }
    }
    let both = |c: char| [c].into_iter().chain(c.to_uppercase().filter(move |_| c != 'ß'));
    let missing: String = all.chars().flat_map(both).filter(|c| glyph(Face::Regular, *c).rows == none).collect();
    assert_eq!(missing, "");
}

#[test]
fn keys_keep_apart_and_each_is_at_least_48_dp_high_to_the_finger() {
    for s in SCREENS {
        for kind in KINDS {
            for lang in LANGS {
                for page in PAGES {
                    let mut k = Keyboard::new();
                    k.show(kind);
                    (k.lang, k.page) = (lang, page);
                    for i in 0..30 {
                        frame(&mut k, s, i as f64 * 0.1, 0.1);
                    }
                    let m = k.m.unwrap();
                    let places = k.places(&m);
                    let top = m.size.y - k.height(&m);
                    for (i, a) in places.iter().enumerate() {
                        let f = a.face;
                        assert!(f.x >= 0.0 && f.right() <= m.size.x && f.y >= top && f.bottom() <= m.size.y, "{kind:?} {a:?}");
                        assert!(places[i + 1..].iter().all(|b| !a.face.grown(-0.01).overlaps(b.face)), "{s:?} {kind:?} {lang:?} {a:?}");
                        // what of its column belongs to it: nothing between the keys is dead
                        let x = a.face.center().x;
                        let near = (-240..=240).map(|y| a.face.center().y + y as f32 * 0.25).filter(|y| (top..m.size.y).contains(y));
                        let mine = near.filter(|y| k.at(vec2(x, *y)).is_some_and(|p| p.face == a.face)).count();
                        assert!(mine as f32 * 0.25 >= 47.9, "{s:?} {kind:?} {page:?} {a:?}: {} dp", mine as f32 * 0.25);
                    }
                }
            }
        }
    }
}

#[test]
fn shift_is_for_one_letter_and_twice_for_all() {
    let mut k = up(Kind::Terminal);
    tap(&mut k, Cap::Shift, 1.0);
    assert_eq!(tap(&mut k, Cap::Char('a'), 2.0) + &tap(&mut k, Cap::Char('b'), 3.0), "Ab");
    // two taps apart in time are on and off
    tap(&mut k, Cap::Shift, 4.0);
    tap(&mut k, Cap::Shift, 5.0);
    assert_eq!(tap(&mut k, Cap::Char('c'), 6.0), "c");
    tap(&mut k, Cap::Shift, 7.0);
    tap(&mut k, Cap::Shift, 7.2);
    assert_eq!(tap(&mut k, Cap::Char('d'), 8.0) + &tap(&mut k, Cap::Char('e'), 9.0), "DE");
    tap(&mut k, Cap::Shift, 10.0);
    assert_eq!(tap(&mut k, Cap::Char('f'), 11.0), "f");
    // held with one thumb while the other types
    let shift = place(&k, Cap::Shift);
    k.down(shift, 12.0);
    let g = place(&k, Cap::Char('g'));
    let mut v = k.extra(7, Touch::Down, g, 12.1);
    v.extend(k.extra(7, Touch::Up, g, 12.2));
    v.extend(k.up(shift, 13.0));
    assert_eq!(written(v) + &tap(&mut k, Cap::Char('h'), 14.0), "Gh");
    // shift lifted before the letter is: it was held when the letter was touched
    let m = place(&k, Cap::Char('m'));
    k.down(shift, 14.3);
    k.extra(7, Touch::Down, m, 14.35);
    let mut v = k.up(shift, 14.4);
    v.extend(k.extra(7, Touch::Up, m, 14.45));
    assert_eq!(written(v) + &tap(&mut k, Cap::Char('n'), 14.6), "Mn");
    // from shift slid to a letter
    let (a, b) = (place(&k, Cap::Shift), place(&k, Cap::Char('i')));
    k.down(a, 15.0);
    k.moved(b, 15.1);
    assert_eq!(written(k.up(b, 15.2)) + &tap(&mut k, Cap::Char('j'), 16.0), "Ij");
}

#[test]
fn a_text_begins_with_a_capital_and_so_does_the_next_sentence() {
    let mut k = up(Kind::Text);
    k.context("");
    assert_eq!(tap(&mut k, Cap::Char('a'), 1.0) + &tap(&mut k, Cap::Char('b'), 2.0), "Ab");
    let s = tap(&mut k, Cap::Char('.'), 3.0) + &tap(&mut k, Cap::Space, 4.0) + &tap(&mut k, Cap::Char('c'), 5.0);
    assert_eq!(s, ". C");
    for (before, capital) in [("Hello", false), ("Hello ", false), ("One. ", true), ("v2.", false)] {
        k.context(before);
        assert_eq!(k.mods[SHIFT].on(), capital, "{before:?}");
    }
    // a double tap locks also where the capital was already there
    k.context("");
    tap(&mut k, Cap::Shift, 10.0);
    tap(&mut k, Cap::Shift, 10.2);
    assert_eq!(tap(&mut k, Cap::Char('d'), 11.0) + &tap(&mut k, Cap::Char('e'), 12.0), "DE");
    // nothing of the kind where what is typed isn't prose
    for kind in [Kind::Password, Kind::Url, Kind::Terminal] {
        let mut k = up(kind);
        k.context("");
        assert_eq!(tap(&mut k, Cap::Char('q'), 1.0), "q", "{kind:?}");
    }
}

#[test]
fn ctrl_and_alt_stick_for_one_key_or_until_tapped_again() {
    let mut k = up(Kind::Terminal);
    tap(&mut k, Cap::Ctrl, 1.0);
    assert_eq!(tap(&mut k, Cap::Char('c'), 2.0) + &tap(&mut k, Cap::Char('c'), 3.0), "C-cc");
    tap(&mut k, Cap::Alt, 4.0);
    tap(&mut k, Cap::Alt, 4.2);
    let left = Cap::Named(Key::Left, "←");
    assert_eq!(tap(&mut k, left, 5.0) + &tap(&mut k, Cap::Char('b'), 6.0), "A-<Left>A-b");
    tap(&mut k, Cap::Alt, 7.0);
    assert_eq!(tap(&mut k, Cap::Named(Key::Tab, "Tab"), 8.0) + &tap(&mut k, Cap::Named(Key::Escape, "Esc"), 9.0), "<Tab><Escape>");
}

#[test]
fn a_held_key_offers_accents_and_the_finger_chooses_from_left_to_right() {
    let mut k = up(Kind::Terminal);
    let e = place(&k, Cap::Char('e'));
    k.down(e, 1.0);
    let (v, next) = k.tick(1.1);
    assert!(v.is_empty() && next == Some(1.0 + HOLD_S));
    assert_eq!(k.tick(1.0 + HOLD_S).1, None);
    let c = k.fingers[0].choices.clone().unwrap();
    assert_eq!((c.of[0], c.of[1]), ('3', 'é'));
    // the likeliest is right above the finger, all on the screen and above the key
    assert!((c.at[0].center().x - e.x).abs() < 1.0, "{c:?}");
    assert!(c.at.iter().all(|r| r.x >= 0.0 && r.right() <= k.m.unwrap().size.x && r.bottom() < e.y - 20.0), "{c:?}");
    k.moved(vec2(c.at[1].center().x, e.y), 1.5);
    assert_eq!(written(k.up(vec2(c.at[1].center().x, e.y), 1.6)), "é");
    // at the right edge they go leftwards
    let p = place(&k, Cap::Char('p'));
    k.down(p, 2.0);
    k.tick(2.5);
    assert_eq!(written(k.up(p, 2.6)), "0");
    let o = place(&k, Cap::Char('o'));
    k.down(o, 3.0);
    k.tick(3.5);
    let c = k.fingers[0].choices.clone().unwrap();
    assert!(c.at[1].x < c.at[0].x && c.at.iter().all(|r| r.x >= 0.0), "{c:?}");
    k.cancel();
}

#[test]
fn backspace_arrows_and_pages_repeat_while_held() {
    let mut k = up(Kind::Terminal);
    let b = place(&k, Cap::Backspace);
    assert_eq!(written(k.down(b, 1.0)), "<Backspace>");
    assert_eq!(k.tick(1.2), (vec![], Some(1.0 + REPEAT_AFTER_S)));
    let (v, next) = k.tick(1.5);
    assert_eq!((written(v).as_str(), next), ("<Backspace>", Some(1.5 + REPEAT_S)));
    assert_eq!(written(k.tick(9.0).0), "<Backspace>", "one after a pause, not hundreds");
    assert!(k.up(b, 9.1).is_empty());
    assert_eq!(k.tick(10.0), (vec![], None));

    let s = place(&k, Cap::Space);
    // a space is written when the finger leaves, however long it was there: until then it may take the cursor along
    assert!(k.down(s, 11.0).is_empty() && k.tick(19.0) == (vec![], None));
    assert_eq!(written(k.up(s, 19.1)), " ");

    for (i, (key, label)) in [(Key::Right, "→"), (Key::Left, "←"), (Key::PageDown, "PgDn")].into_iter().enumerate() {
        let (p, now) = (place(&k, Cap::Named(key, label)), 30.0 + i as f64);
        assert_eq!(written(k.down(p, now)), format!("<{key:?}>"));
        assert_eq!(written(k.tick(now + 0.5).0), format!("<{key:?}>"));
        k.up(p, now + 0.6);
    }
}

/// A keyboard of this kind and language that has slid up, on this screen with an interface this wide (dp).
fn sized(kind: Kind, lang: Lang, s: Screen, wide: f32) -> Keyboard {
    let mut theme = Theme::default();
    theme.layout.width_dp = wide;
    let model = Model::default();
    let mut k = Keyboard::new();
    k.show(kind);
    k.lang = lang;
    for i in 0..30 {
        let cx = Cx { model: &model, theme: &theme, m: Metrics::new(s, &theme), now: i as f64 * 0.1, dt: 0.1, presses: &[], touch: Default::default() };
        k.draw(&cx, &mut Out::default());
    }
    k
}

/// Every kind and language, both screens, the three sizes of the interface.
fn everywhere(mut f: impl FnMut(&mut Keyboard, &str)) {
    for s in SCREENS {
        for wide in [crate::keep::Size::Small, crate::keep::Size::Normal, crate::keep::Size::Large].map(|s| s.width_dp(393.0)) {
            for kind in KINDS {
                // the numbers' has no space bar
                for lang in LANGS.into_iter().filter(|_| kind != Kind::Number) {
                    f(&mut sized(kind, lang, s, wide), &format!("{kind:?} {lang:?} {s:?} {wide}"));
                }
            }
        }
    }
}

/// A finger on the space bar that goes these ways (dp from where it came down), slowly, and leaves.
fn along(k: &mut Keyboard, ways: &[f32], now: f64) -> String {
    let p = place(k, Cap::Space);
    let mut v = k.down(p, now);
    for (i, x) in ways.iter().enumerate() {
        v.extend(k.moved(p + vec2(*x, 0.0), now + 0.2 * (i + 1) as f64));
    }
    v.extend(k.up(p + vec2(*ways.last().unwrap_or(&0.0), 0.0), now + 0.2 * (ways.len() + 1) as f64));
    written(v)
}

const LEFT: &str = "[Move(Chars(-1), false)]";

#[test]
fn a_finger_along_the_space_bar_takes_the_cursor_and_writes_no_space() {
    let by = |n: i32| format!("[Move(Chars({n}), false)]");
    everywhere(|k, at| {
        // a step as it sets off, then one for each nine dp, both ways and back
        assert_eq!(along(k, &[10.0], 1.0), " ", "{at}");
        assert_eq!(along(k, &[15.9], 2.0), " ", "{at}");
        assert_eq!(along(k, &[16.0], 3.0), by(1), "{at}");
        assert_eq!(along(k, &[-16.0], 4.0), by(-1), "{at}");
        assert_eq!(along(k, &[16.5, 24.0, 25.9, 44.0], 5.0), by(1) + &by(1) + &by(2), "{at}");
        assert_eq!(along(k, &[-52.0], 7.0), by(-5), "{at}");
        assert_eq!(along(k, &[25.0, 7.0, -11.0], 9.0), by(2) + &by(-2) + &by(-2), "{at}");
        // off the keyboard's edge and over other keys it goes on, and nothing else is written
        let (p, top) = (place(k, Cap::Space), k.m.unwrap().size.y - k.height(&k.m.unwrap()));
        let mut v = k.down(p, 12.0);
        v.extend(k.moved(p + vec2(34.0, 0.0), 12.2));
        v.extend(k.moved(vec2(p.x + 34.0, top - 40.0), 12.4));
        v.extend(k.up(vec2(p.x + 34.0, top - 40.0), 12.6));
        assert_eq!((written(v), k.holds()), (by(3), false), "{at}");
        assert_eq!(along(k, &[], 13.0), " ", "{at}");
    });
}

#[test]
fn a_fast_tap_that_rolls_a_little_is_still_a_space() {
    everywhere(|k, at| {
        let p = place(k, Cap::Space);
        for (i, by) in [vec2(0.0, 0.0), vec2(20.0, 3.0), vec2(-31.0, -4.0), vec2(2.0, -40.0), vec2(12.0, 14.0)].into_iter().enumerate() {
            let now = i as f64 + 1.0;
            let mut v = k.down(p, now);
            v.extend(k.moved(p + by, now + 0.06));
            v.extend(k.up(p + by, now + 0.08));
            assert_eq!(written(v), " ", "{at} {by:?}");
        }
        // lifted elsewhere without having been seen on the way: still a space, no cursor at the last moment
        let mut v = k.down(p, 10.0);
        v.extend(k.up(p + vec2(60.0, 0.0), 10.5));
        assert_eq!(written(v), " ", "{at}");
        // far and fast is meant
        let mut v = k.down(p, 11.0);
        v.extend(k.moved(p + vec2(-33.0, 0.0), 11.05));
        v.extend(k.up(p + vec2(-33.0, 0.0), 11.1));
        assert_eq!(written(v), "[Move(Chars(-2), false)]", "{at}");
    });
}

#[test]
fn two_thumbs_and_the_space_bar_lose_nothing() {
    everywhere(|k, at| {
        let (a, space) = (place(k, Cap::Char('a')), place(k, Cap::Space));
        let c = "a";
        // the next letter writes the space that is still held, and what it does afterwards is nothing
        let mut v = k.down(space, 1.0);
        v.extend(k.extra(1, Touch::Down, a, 1.02));
        v.extend(k.moved(space + vec2(40.0, 0.0), 1.2));
        v.extend(k.up(space + vec2(40.0, 0.0), 1.3));
        v.extend(k.extra(1, Touch::Up, a, 1.4));
        assert_eq!(written(v), format!(" {c}"), "{at}");
        // a letter held while the space bar is tapped, and while it takes the cursor
        let mut v = k.down(a, 2.0);
        v.extend(k.extra(1, Touch::Down, space, 2.02));
        v.extend(k.up(a, 2.04));
        v.extend(k.extra(1, Touch::Up, space, 2.06));
        assert_eq!(written(v).replace('A', "a"), format!("{c} "), "{at}");
        let mut v = k.down(a, 3.0);
        v.extend(k.extra(1, Touch::Down, space, 3.02));
        v.extend(k.up(a, 3.04));
        v.extend(k.extra(1, Touch::Move, space + vec2(-17.0, 0.0), 3.3));
        v.extend(k.extra(1, Touch::Up, space + vec2(-17.0, 0.0), 3.4));
        assert_eq!(written(v).replace('A', "a"), format!("{c}{LEFT}"), "{at}");
        // a letter typed while the other thumb moves the cursor: both happen, no space
        let mut v = k.down(space, 4.0);
        v.extend(k.moved(space + vec2(-17.0, 0.0), 4.3));
        v.extend(k.extra(1, Touch::Down, a, 4.4));
        v.extend(k.extra(1, Touch::Up, a, 4.5));
        v.extend(k.moved(space + vec2(-26.0, 0.0), 4.6));
        v.extend(k.up(space + vec2(-26.0, 0.0), 4.7));
        assert_eq!(written(v).replace('A', "a"), format!("{LEFT}{c}{LEFT}"), "{at}");
        assert!(!k.holds(), "{at}");
    });
}

#[test]
fn shift_marks_along_the_way_and_ctrl_goes_by_words() {
    let mut k = up(Kind::Text);
    // the capital a sentence begins with marks nothing, and is gone where the cursor is then
    k.context("");
    assert_eq!(along(&mut k, &[-16.0], 1.0), LEFT);
    assert!(!k.mods[SHIFT].on());
    tap(&mut k, Cap::Shift, 2.0);
    assert_eq!(along(&mut k, &[-16.0], 3.0), "[Move(Chars(-1), true)]");
    assert!(!k.mods[SHIFT].on(), "latched for one");
    // held with the other thumb
    let shift = place(&k, Cap::Shift);
    let space = place(&k, Cap::Space);
    k.down(shift, 4.0);
    k.extra(1, Touch::Down, space, 4.1);
    let v = k.extra(1, Touch::Move, space + vec2(16.0, 0.0), 4.5);
    assert_eq!(written(v), "[Move(Chars(1), true)]");
    k.extra(1, Touch::Up, space + vec2(16.0, 0.0), 4.6);
    k.up(shift, 4.7);
    let mut k = up(Kind::Terminal);
    tap(&mut k, Cap::Ctrl, 1.0);
    assert_eq!(along(&mut k, &[-25.0], 2.0), "[Move(Words(-2), false)]");
    assert_eq!(along(&mut k, &[-16.0], 3.0), LEFT);
}

#[test]
fn the_key_under_the_finger_when_it_leaves_is_typed() {
    let mut k = up(Kind::Terminal);
    let (q, w) = (place(&k, Cap::Char('q')), place(&k, Cap::Char('w')));
    assert!(k.down(q, 1.0).is_empty());
    k.moved(w, 1.1);
    assert_eq!(written(k.up(w, 1.2)), "w");
    // off the keyboard: nothing
    k.down(q, 2.0);
    k.moved(vec2(q.x, 40.0), 2.1);
    assert!(k.up(vec2(q.x, 40.0), 2.2).is_empty());
    // below the last row it is still the key above
    let low = vec2(place(&k, Cap::Space).x, k.m.unwrap().size.y - 1.0);
    let mut v = k.down(low, 3.0);
    v.extend(k.up(low, 3.05));
    assert_eq!(written(v), " ");
}

#[test]
fn two_thumbs_lose_no_letter_and_keep_their_order() {
    let mut k = up(Kind::Terminal);
    let (a, b, c) = (place(&k, Cap::Char('a')), place(&k, Cap::Char('k')), place(&k, Cap::Char('s')));
    let mut v = k.down(a, 1.0);
    assert!(v.is_empty());
    v.extend(k.extra(1, Touch::Down, b, 1.03));
    assert_eq!(k.pressed.iter().filter(|p| p.1.target > 0.0).count(), 1, "the first is written, its key comes up");
    v.extend(k.up(a, 1.06));
    v.extend(k.down(c, 1.09));
    v.extend(k.extra(1, Touch::Up, b, 1.12));
    v.extend(k.up(c, 1.15));
    assert_eq!(written(v), "aks");
    assert!(!k.holds());
}

#[test]
fn a_password_shows_no_key_above_the_finger() {
    let glass = |kind| {
        let mut k = up(kind);
        let p = place(&k, Cap::Char('a'));
        k.down(p, 5.0);
        let (out, _) = frame(&mut k, SCREENS[0], 5.0, 0.0);
        out.items.iter().filter(|i| matches!(i, Item::Glass(_))).count()
    };
    assert_eq!((glass(Kind::Text), glass(Kind::Password)), (2, 1));
}

#[test]
fn it_slides_in_says_its_height_and_rests() {
    let mut k = Keyboard::new();
    assert_eq!(frame(&mut k, SCREENS[0], 0.0, 0.0).1, 0.0);
    k.show(Kind::Text);
    let (out, h) = frame(&mut k, SCREENS[0], 1.0, 0.0);
    assert!(h < 1.0 && out.next == Some(Next::Now));
    let m = k.m.unwrap();
    let full = k.height(&m);
    assert!(full > 200.0 && full < m.size.y * 0.5);
    let (mut now, mut last) = (1.0, (out, h));
    for _ in 0..180 {
        now += 1.0 / 60.0;
        last = frame(&mut k, SCREENS[0], now, 1.0 / 60.0);
    }
    assert_eq!((last.1, last.0.next), (full, None));
    let scene = |o: Out| Scene { size: m.size, items: o.items, ..Scene::default() };
    assert_eq!(scene(last.0), scene(frame(&mut k, SCREENS[0], now + 5.0, 0.0).0));
    k.hide();
    let low = vec2(100.0, m.size.y - 20.0);
    assert!(!k.covers(low) && k.down(low, now).is_empty());
    for _ in 0..180 {
        now += 1.0 / 60.0;
        frame(&mut k, SCREENS[0], now, 1.0 / 60.0);
    }
    let (out, h) = frame(&mut k, SCREENS[0], now, 0.0);
    assert!(h == 0.0 && out.items.is_empty() && out.next.is_none());
}

#[test]
fn the_globe_changes_the_language_and_is_there_only_for_more_than_one() {
    let mut k = up(Kind::Text);
    tap(&mut k, Cap::Globe, 1.0);
    assert_eq!(k.lang(), Lang::German);
    assert_eq!(tap(&mut k, Cap::Char('ü'), 2.0), "ü");
    tap(&mut k, Cap::Globe, 3.0);
    assert_eq!(k.lang(), Lang::English);
    k.set_langs(&[Lang::German]);
    assert_eq!(k.lang(), Lang::German);
    let m = k.m.unwrap();
    assert!(k.places(&m).iter().all(|p| p.cap != Cap::Globe));
}

/// Pictures of every kind and page, to look at: `MSHIP_SHOTS=<folder> cargo test -p mship-home keyboard_pictures -- --ignored`
#[test]
#[ignore = "writes pictures, needs a GPU: MSHIP_SHOTS"]
fn keyboard_pictures() {
    let dir = std::path::PathBuf::from(std::env::var("MSHIP_SHOTS").unwrap());
    std::fs::create_dir_all(&dir).unwrap();
    let theme = Theme::default();
    // what is done before the picture
    type Steps = fn(&mut Keyboard, &dyn Fn(&Keyboard, Cap) -> Vec2);
    let scenes: &[(&str, Kind, Steps)] = &[
        ("text", Kind::Text, |_, _| {}),
        ("text-shift-pressed", Kind::Text, |k, at| {
            k.context("");
            k.down(at(k, Cap::Char('g')), 10.0);
        }),
        ("text-german", Kind::Text, |k, _| k.set_lang(Lang::German)),
        ("text-held-e", Kind::Text, |k, at| {
            k.down(at(k, Cap::Char('e')), 10.0);
            k.tick(11.0);
        }),
        ("text-held-o-german", Kind::Text, |k, at| {
            k.set_lang(Lang::German);
            let p = at(k, Cap::Char('o'));
            k.down(p, 10.0);
            k.tick(11.0);
            k.moved(p - vec2(50.0, 0.0), 11.1);
        }),
        ("signs", Kind::Text, |k, _| k.page = Pg::Signs),
        ("more", Kind::Text, |k, _| k.page = Pg::More),
        ("password-pressed", Kind::Password, |k, at| {
            tap(k, Cap::Shift, 10.0);
            tap(k, Cap::Shift, 10.1);
            k.down(at(k, Cap::Char('s')), 11.0);
        }),
        ("number", Kind::Number, |_, _| {}),
        ("url", Kind::Url, |_, _| {}),
        ("terminal", Kind::Terminal, |k, _| {
            tap(k, Cap::Ctrl, 10.0);
            tap(k, Cap::Alt, 11.0);
            tap(k, Cap::Alt, 11.1);
        }),
        ("terminal-german", Kind::Terminal, |k, _| k.set_lang(Lang::German)),
        ("terminal-signs", Kind::Terminal, |k, _| k.page = Pg::Signs),
    ];
    for s in SCREENS {
        let mut o = mship_liquid::offscreen::Offscreen::new(s.px).unwrap();
        o.renderer.warm_up(&theme, s.px).unwrap();
        let mut now = 0.0;
        for (name, kind, steps) in scenes {
            let mut k = Keyboard::new();
            k.show(*kind);
            for i in 0..30 {
                frame(&mut k, s, i as f64 * 0.1, 0.1);
            }
            steps(&mut k, &|k, cap| place(k, cap));
            let (mut out, h) = frame(&mut k, s, 20.0, 0.0);
            // a line typed in above it, to judge it beside the rest of a page
            let model = Model::default();
            let cx = Cx { model: &model, theme: &theme, m: Metrics::new(s, &theme), now: 20.0, dt: 0.0, presses: &[], touch: Default::default() };
            let field = crate::ui::field::Field::new(name, 40);
            let mut page = Out::default();
            let at = rect(16.0, cx.m.size.y - h - 130.0, cx.m.size.x - 32.0, 0.0);
            crate::ui::cards::entry(&cx, &mut page, at, "search", &field, "field", "", true, super::super::kit::Act::Nothing);
            page.items.append(&mut out.items);
            let scene = Scene { size: cx.m.size, items: page.items, ..Scene::default() };
            for _ in 0..200 {
                now += 0.05;
                if !o.draw(&scene, &theme, now).unwrap() {
                    break;
                }
            }
            o.save(dir.join(format!("{name}-{}x{}.png", s.px.0, s.px.1))).unwrap();
        }
    }
}
