//! Where everything is: pure, in dp, and tested for the phones' screens.

use mship_liquid::font::{clean, fit, measure, wrap};
use mship_liquid::geom::{Rect, Vec2, rect, vec2};
use mship_liquid::scene::Face;
use mship_liquid::theme::Theme;

use super::Screen;

/// The screen in dp.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Metrics {
    /// what is seen: it ends where the keyboard begins
    pub size: Vec2,
    /// the whole height
    pub full: f32,
    /// hidden at the top
    pub inset: f32,
    /// device pixels per dp
    pub scale: f32,
}

impl Metrics {
    pub fn new(s: Screen, t: &Theme) -> Metrics {
        let scale = (s.px.0.max(1) as f32 / t.layout.width_dp.max(1.0)).max(0.1);
        let size = vec2(s.px.0 as f32 / scale, s.px.1 as f32 / scale);
        Metrics { size, full: size.y, inset: s.top_inset_px as f32 / scale, scale }
    }

    /// With a keyboard of this height over its lower end.
    pub fn above(&self, foot: f32) -> Metrics {
        Metrics { size: vec2(self.size.x, (self.full - foot).max(0.0)), ..*self }
    }
}

/// A line of text in its place.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub text: String,
    pub pos: Vec2,
    pub face: Face,
    pub dot: f32,
    pub size: Vec2,
}

impl Line {
    pub fn new(m: &Metrics, text: &str, pos: Vec2, face: Face, dot: f32) -> Line {
        let text = clean(text);
        let size = measure(&text, face, dot, m.scale);
        Line { text, pos, face, dot, size }
    }

    pub fn rect(&self) -> Rect {
        rect(self.pos.x, self.pos.y, self.size.x, self.size.y)
    }
}

pub fn height(m: &Metrics, face: Face, dot: f32) -> f32 {
    measure("x", face, dot, m.scale).y
}

/// At most `max` lines of `width`, the last one cut.
pub fn lines(m: &Metrics, text: &str, pos: Vec2, face: Face, dot: f32, width: f32, max: usize) -> Vec<Line> {
    let text = clean(text);
    let mut w = wrap(&text, face, dot, m.scale, width);
    if w.len() > max {
        let rest = w[max - 1..].join(" ");
        w.truncate(max - 1);
        w.push(fit(&rest, face, dot, m.scale, width));
    }
    let h = height(m, face, dot);
    w.iter().enumerate().map(|(i, l)| Line::new(m, l, pos + vec2(0.0, i as f32 * h), face, dot)).collect()
}

#[derive(Debug, Clone, PartialEq)]
pub struct Home {
    /// the line with Wi-Fi, battery and time
    pub status: Rect,
    /// what scrolls, and where it may be seen
    pub view: Rect,
    /// the rest is where it is before anything scrolled
    pub title: Vec2,
    pub subtitle: Vec2,
    pub pills: Vec<Rect>,
    /// the way in when there is no VM
    pub empty: Rect,
    /// how far the list scrolls
    pub scroll: f32,
    pub settings: Rect,
    pub add: Rect,
}

/// from the screen's lower edge to the round buttons
const FOOT: f32 = 22.0;

pub fn home(m: &Metrics, t: &Theme, n: usize) -> Home {
    let l = &t.layout;
    let status = rect(l.margin, m.inset + 6.0, m.size.x - 2.0 * l.margin - 4.0, l.status_height);
    let title = vec2(l.margin + 6.0, status.bottom() + 20.0);
    let subtitle = vec2(title.x, title.y + height(m, Face::Bold, t.text.title_dot) - 2.0);
    let top = subtitle.y + height(m, Face::Regular, t.text.state_dot) + 18.0;
    let pill = |i: usize| rect(l.margin, top + i as f32 * (l.pill_height + l.pill_gap), m.size.x - 2.0 * l.margin, l.pill_height);
    let pills: Vec<Rect> = (0..n).map(pill).collect();
    let d = l.round_button;
    let y = m.size.y - FOOT - d;
    let end = pills.last().map_or(0.0, |p| p.bottom()) + FOOT + d + 44.0;
    Home {
        status,
        view: rect(0.0, m.inset, m.size.x, m.size.y - m.inset),
        title,
        subtitle,
        pills,
        empty: rect(l.margin, top + 10.0, m.size.x - 2.0 * l.margin, l.pill_height),
        scroll: (end - m.size.y).max(0.0),
        settings: rect(l.margin + 6.0, y, d, d),
        add: rect(m.size.x - l.margin - 6.0 - d, y, d, d),
    }
}

/// between icon and name
const GAP: f32 = 11.0;

/// What a pill has for its name: between the icon and the edit drop's target.
fn name_width(t: &Theme) -> f32 {
    let l = &t.layout;
    let left = (l.pill_height + l.icon_size) / 2.0 + GAP;
    l.width_dp - 2.0 * l.margin - l.launch_size - l.touch_min - 2.0 - left
}

/// A pill: its body, the launch drop that hangs on it, and the drops on it: edit, and below that stop while its VM runs.
#[derive(Debug, Clone, PartialEq)]
pub struct Pill {
    pub body: Rect,
    pub icon: Rect,
    pub launch: Rect,
    pub edit: Rect,
    /// round, like the drops
    pub edit_touch: Rect,
    pub stop: Rect,
    pub stop_touch: Rect,
    /// "Stop?": what the stop drop flows out to
    pub ask: Rect,
    pub name: Vec<Line>,
    pub state: Vec<Line>,
}

/// between the middles of the edit and the stop drop: their targets just apart
const APART: f32 = 54.0;
const ASK: Vec2 = vec2(112.0, 44.0);

/// `split`: 1: stop hangs below edit, 0: they are one drop. `mark`: room for a small symbol before the state. `out`: 1: the launch drop hangs on it, 0: it is one with the body.
pub fn pill(m: &Metrics, t: &Theme, r: Rect, name: &str, (state, mark): (&str, f32), (out, split): (f32, f32)) -> Pill {
    let (l, x) = (&t.layout, &t.text);
    let d = l.launch_size;
    let launch = rect(r.right() - d, r.center().y - d / 2.0, d, d);
    let body = rect(r.x, r.y, r.w - d * 0.86, r.h);
    // in line with the launch drop, their targets just apart; while that one is part of the pill, alone at the end
    let beside = vec2(launch.center().x - (d + l.touch_min) / 2.0 - 1.0, r.center().y);
    let alone = vec2(r.right() - r.h / 2.0 + 14.0, r.center().y);
    let mid = alone + (beside - alone) * out;
    let down = vec2(0.0, APART / 2.0 * split);
    let (edit, stop) = (Rect::round(mid - down, l.edit_size), Rect::round(mid + down, l.edit_size));
    let ask = rect(stop.center().x + ASK.y / 2.0 - ASK.x, stop.center().y - ASK.y / 2.0, ASK.x, ASK.y);
    let pad = (r.h - l.icon_size) / 2.0;
    let icon = rect(r.x + pad, r.y + pad, l.icon_size, l.icon_size);
    let left = icon.right() + GAP;
    let wide = name_width(t);
    // all names in one size; one with a word that would be cut apart gets one as much smaller as that needs, one that two lines
    // still can't hold the small one, so that it can be told from its likes
    let at = vec2(left, 0.0);
    let word = name.split_whitespace().map(|w| measure(w, Face::Bold, x.name_dot, m.scale).x).fold(1.0, f32::max);
    let big = (x.name_dot * (wide / word).min(1.0) * 0.99).max(x.body_dot);
    let big = if word <= wide { x.name_dot } else { big };
    let (dot, max) = if lines(m, name, at, Face::Bold, big, wide, 9).len() <= 2 { (big, 2) } else { (x.body_dot, 3) };
    let name = lines(m, name, at, Face::Bold, dot, wide, max);
    let state = {
        let wide = wide - mark;
        let one = |face, dot| measure(state, face, dot, m.scale).x <= wide;
        match [(Face::Regular, x.state_dot), (Face::Regular, x.body_dot)].into_iter().find(|(f, d)| one(*f, *d)) {
            Some((f, d)) => lines(m, state, vec2(left + mark, 0.0), f, d, wide, 1),
            None => lines(m, state, vec2(left + mark, 0.0), Face::Small, x.small_dot, wide, 2),
        }
    };
    let tall = |v: &[Line]| v.iter().map(|l| l.size.y).sum::<f32>();
    let gap = 3.0;
    let y = r.center().y - (tall(&name) + gap + tall(&state)) / 2.0;
    let down = |v: Vec<Line>, y: f32| v.into_iter().map(|l| Line { pos: l.pos + vec2(0.0, y), ..l }).collect::<Vec<_>>();
    let under = y + tall(&name) + gap;
    let touch = |r: Rect| Rect::round(r.center(), l.touch_min);
    Pill { body, icon, launch, edit, edit_touch: touch(edit), stop, stop_touch: touch(stop), ask, name: down(name, y), state: down(state, under) }
}

/// A full page: below the status line a bar with the way back and its title, then what it shows.
#[derive(Debug, Clone, PartialEq)]
pub struct Page {
    pub back: Rect,
    /// a round button at the right, if it has one
    pub action: Rect,
    pub title: Line,
    /// what scrolls is seen from here on
    pub top: f32,
    /// the content's top before anything scrolled
    pub content: f32,
}

/// The way back, and a page's own button.
const BAR: f32 = 48.0;

/// `fade`: how long what scrolls fades below the bar.
pub fn page(m: &Metrics, t: &Theme, title: &str, action: bool, fade: f32) -> Page {
    let (l, x) = (&t.layout, &t.text);
    let back = rect(l.margin - 2.0, m.inset + 6.0 + l.status_height + 4.0, BAR, BAR);
    let left = back.right() + 12.0;
    let wide = m.size.x - left - l.margin - if action { BAR + 8.0 } else { 0.0 };
    // a long one is smaller, a very long one cut
    let title = clean(title);
    let fits = |dot: &f32| measure(&title, Face::Bold, *dot, m.scale).x <= wide;
    let dot = [x.title_dot * 0.72, x.title_dot * 0.64, x.name_dot * 1.15, x.name_dot * 0.9].into_iter().find(fits).unwrap_or(x.name_dot * 0.9);
    let line = Line::new(m, &fit(&title, Face::Bold, dot, m.scale, wide), vec2(left, 0.0), Face::Bold, dot);
    let title = Line { pos: vec2(left, back.center().y - line.size.y / 2.0), ..line };
    let top = back.bottom() - 4.0;
    Page { back, action: rect(m.size.x - l.margin + 2.0 - BAR, back.y, BAR, BAR), title, top, content: top + fade }
}

/// A sheet of this height on the lower edge of what is seen, as wide as the screen.
pub fn sheet(m: &Metrics, content: f32) -> Rect {
    let top = m.inset + 44.0;
    let h = content.min(m.size.y - top).max(80.0);
    rect(0.0, m.size.y - h, m.size.x, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREENS: [Screen; 4] = [
        Screen { px: (1080, 2160), top_inset_px: 0 },
        Screen { px: (1080, 2520), top_inset_px: 60 },
        Screen { px: (480, 800), top_inset_px: 0 },
        Screen { px: (1080, 1300), top_inset_px: 60 },
    ];
    const NAMES: [&str; 6] = [
        "X",
        "PixelOS 17",
        "Ubuntu Desktop 26.04",
        "Příliš žluťoučký kůň úpěl ďábelské ódy!!",
        "Sailfish with a really long name here ok",
        "Wwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwww",
    ];

    fn inside(a: Rect, b: Rect) -> bool {
        a.x >= b.x - 0.01 && a.right() <= b.right() + 0.01 && a.y >= b.y - 0.01 && a.bottom() <= b.bottom() + 0.01
    }

    /// Two circles.
    fn apart(a: Rect, b: Rect) -> bool {
        (a.center() - b.center()).len() >= (a.w + b.w) / 2.0
    }

    /// A rectangle and a circle.
    fn clear(r: Rect, c: Rect) -> bool {
        let p = vec2(c.center().x.clamp(r.x, r.right()), c.center().y.clamp(r.y, r.bottom()));
        (p - c.center()).len() >= c.w / 2.0
    }

    #[test]
    fn a_name_is_not_cut_inside_a_word_at_large_text() {
        let mut t = Theme::default();
        t.layout.width_dp = crate::keep::Size::Large.width_dp(t.layout.width_dp);
        let m = Metrics::new(SCREENS[0], &t);
        for name in ["PixelOS", "Sailfish OS", "Ubuntu"] {
            let r = rect(t.layout.margin, 0.0, m.size.x - 2.0 * t.layout.margin, t.layout.pill_height);
            let p = pill(&m, &t, r, name, ("running", 0.0), (1.0, 1.0));
            let shown: Vec<&str> = p.name.iter().flat_map(|l| l.text.split_whitespace()).collect();
            assert_eq!(shown, name.split_whitespace().collect::<Vec<_>>(), "{name}");
        }
    }

    #[test]
    fn nothing_overlaps_in_a_pill_whatever_its_name() {
        let t = Theme::default();
        for s in SCREENS {
            let m = Metrics::new(s, &t);
            for name in NAMES {
                for (state, mark) in [("off", 0.0), ("asleep", 20.0), ("on the screen", 0.0), ("the image is damaged: repair it, then try again please", 0.0)] {
                    let r = home(&m, &t, 1).pills[0];
                    let p = pill(&m, &t, r, name, (state, mark), (1.0, 1.0));
                    let off = pill(&m, &t, r, name, (state, mark), (1.0, 0.0));
                    assert!(off.edit == off.stop && off.name == p.name && off.state == p.state, "a stop button moves no text");
                    let text: Vec<Rect> = p.name.iter().chain(&p.state).map(Line::rect).collect();
                    assert!(!p.name.is_empty() && p.name.len() <= 3 && p.state.len() <= 2);
                    for (i, a) in text.iter().enumerate() {
                        assert!(inside(*a, r) && !a.overlaps(p.icon) && clear(*a, p.launch) && clear(*a, p.edit_touch) && clear(*a, p.stop_touch) && clear(*a, off.edit_touch), "{s:?} {name} {state} {a:?} {p:?}");
                        assert!(text[i + 1..].iter().all(|b| !a.grown(-0.01).overlaps(*b)), "{s:?} {name} {state}");
                    }
                    for (a, b) in [(p.launch, p.edit_touch), (p.launch, p.stop_touch), (p.edit_touch, p.stop_touch), (p.launch, off.edit_touch)] {
                        assert!(apart(a, b), "{a:?} {b:?}");
                    }
                    // the drops lie on the pill, and the question beside what else can be touched
                    assert!([p.edit, p.stop].iter().all(|d| (d.center() - vec2(p.body.right() - 58.0, r.center().y)).len() + d.w / 2.0 <= 58.0));
                    assert!(inside(p.ask, r) && clear(p.ask, p.launch) && clear(p.ask, p.edit_touch) && !p.ask.overlaps(p.icon));
                    assert!([p.launch, p.edit_touch, p.stop_touch].iter().all(|r| r.w >= t.layout.touch_min));
                }
            }
        }
    }

    #[test]
    fn every_pill_can_be_scrolled_clear_of_the_buttons() {
        let t = Theme::default();
        for s in SCREENS {
            let m = Metrics::new(s, &t);
            let all = rect(0.0, m.inset, m.size.x, m.size.y - m.inset);
            for n in [0, 1, 3, 8] {
                let h = home(&m, &t, n);
                for r in [h.status, h.settings, h.add, h.empty] {
                    assert!(inside(r, all), "{s:?} {n} {r:?}");
                }
                assert!(!h.settings.overlaps(h.add) && h.add.w >= t.layout.touch_min);
                assert!(h.title.y >= h.status.bottom());
                assert!(h.pills.windows(2).all(|w| w[0].bottom() + 6.0 <= w[1].y), "an edit button's target reaches 6 dp below its pill");
                if let Some(p) = h.pills.last() {
                    assert!(p.bottom() - h.scroll <= h.add.y, "{s:?} {n}");
                }
            }
        }
    }

    #[test]
    fn three_vms_need_no_scrolling_on_the_phones() {
        let t = Theme::default();
        for s in &SCREENS[..2] {
            assert_eq!(home(&Metrics::new(*s, &t), &t, 3).scroll, 0.0);
        }
    }

    #[test]
    fn a_pages_title_fits_between_its_buttons() {
        let t = Theme::default();
        for s in SCREENS {
            let m = Metrics::new(s, &t);
            let all = rect(0.0, m.inset, m.size.x, m.size.y - m.inset);
            for name in NAMES {
                for action in [false, true] {
                    let p = page(&m, &t, name, action, 16.0);
                    let r = p.title.rect();
                    assert!(inside(r, all) && !r.overlaps(p.back) && (!action || !r.overlaps(p.action)), "{s:?} {name} {p:?}");
                    assert!(p.content > r.bottom() && p.content > p.back.bottom() && p.back.w >= t.layout.touch_min);
                }
            }
            assert_eq!(page(&m, &t, "Performance", false, 16.0).title.dot, t.text.title_dot * 0.72);
        }
    }

    #[test]
    fn a_sheet_stays_on_the_screen() {
        let t = Theme::default();
        for s in SCREENS {
            let m = Metrics::new(s, &t);
            for h in [10.0, 300.0, 5000.0] {
                assert!(inside(sheet(&m, h), rect(0.0, m.inset, m.size.x, m.size.y - m.inset)));
            }
        }
    }
}
