//! Where everything is: pure, in dp, and tested for the phones' screens.

use mship_liquid::font::{clean, fit, measure, wrap};
use mship_liquid::geom::{Rect, Vec2, rect, vec2};
use mship_liquid::scene::Face;
use mship_liquid::theme::Theme;

use super::Screen;

/// The screen in dp.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Metrics {
    pub size: Vec2,
    /// hidden at the top
    pub inset: f32,
    /// device pixels per dp
    pub scale: f32,
}

impl Metrics {
    pub fn new(s: Screen, t: &Theme) -> Metrics {
        let scale = (s.px.0.max(1) as f32 / t.layout.width_dp.max(1.0)).max(0.1);
        Metrics { size: vec2(s.px.0 as f32 / scale, s.px.1 as f32 / scale), inset: s.top_inset_px as f32 / scale, scale }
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

/// A pill: its body, and the two drops that hang on it.
#[derive(Debug, Clone, PartialEq)]
pub struct Pill {
    pub body: Rect,
    pub icon: Rect,
    pub launch: Rect,
    pub edit: Rect,
    /// round, like the drops
    pub edit_touch: Rect,
    pub name: Vec<Line>,
    pub state: Vec<Line>,
}

/// `mark`: room for a small symbol before the state. `out`: 1: the launch drop hangs on it, 0: it is one with the body.
pub fn pill(m: &Metrics, t: &Theme, r: Rect, name: &str, (state, mark): (&str, f32), out: f32) -> Pill {
    let (l, x) = (&t.layout, &t.text);
    let d = l.launch_size;
    let launch = rect(r.right() - d, r.center().y - d / 2.0, d, d);
    let body = rect(r.x, r.y, r.w - d * 0.86, r.h);
    // in line with the launch drop, their targets just apart; while that one is part of the pill, alone at the end
    let beside = vec2(launch.center().x - (d + l.touch_min) / 2.0 - 1.0, r.center().y);
    let alone = vec2(r.right() - r.h / 2.0 + 14.0, r.center().y);
    let edit = Rect::round(alone + (beside - alone) * out, l.edit_size);
    let pad = (r.h - l.icon_size) / 2.0;
    let icon = rect(r.x + pad, r.y + pad, l.icon_size, l.icon_size);
    let left = icon.right() + GAP;
    let wide = name_width(t);
    // all names in one size; one that two lines can't hold gets a smaller one, so that it can be told from its likes
    let at = vec2(left, 0.0);
    let (dot, max) = if lines(m, name, at, Face::Bold, x.name_dot, wide, 9).len() <= 2 { (x.name_dot, 2) } else { (x.body_dot, 3) };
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
    Pill { body, icon, launch, edit, edit_touch: Rect::round(edit.center(), l.touch_min), name: down(name, y), state: down(state, under) }
}

/// A full page: below the status line a bar with the way back, then its title, then what it shows.
#[derive(Debug, Clone, PartialEq)]
pub struct Page {
    pub back: Rect,
    /// a round button at the right, if it has one
    pub action: Rect,
    /// large, before anything scrolled
    pub title: Line,
    /// in the bar: its corner, and how much smaller it is there
    pub small: Vec2,
    pub shrink: f32,
    /// the content's top before anything scrolled
    pub content: f32,
}

/// The way back, and a page's own button.
const BAR: f32 = 48.0;

pub fn page(m: &Metrics, t: &Theme, title: &str, action: bool) -> Page {
    let (l, x) = (&t.layout, &t.text);
    let status = m.inset + 6.0 + l.status_height;
    let back = rect(l.margin - 2.0, status + 4.0, BAR, BAR);
    let wide = m.size.x - 2.0 * (l.margin + 6.0);
    let at = vec2(l.margin + 6.0, back.bottom() + 8.0);
    // a long one is smaller, a very long one cut
    let fits = |dot: f32| measure(&clean(title), Face::Bold, dot, m.scale).x <= wide;
    let dot = [x.title_dot, x.title_dot * 0.72].into_iter().find(|d| fits(*d)).unwrap_or(x.name_dot);
    let title = Line::new(m, &fit(&clean(title), Face::Bold, dot, m.scale, wide), at, Face::Bold, dot);
    let left = back.right() + 12.0;
    let room = m.size.x - left - l.margin - if action { BAR + 8.0 } else { 0.0 };
    let shrink = (x.name_dot * 1.15 / dot).min(room / title.size.x.max(1.0)).min(1.0);
    let small = vec2(left, back.center().y - title.size.y * shrink / 2.0);
    Page { back, action: rect(m.size.x - l.margin + 2.0 - BAR, back.y, BAR, BAR), content: title.rect().bottom() + 16.0, title, small, shrink }
}

/// A sheet of this content height, standing on the screen's lower edge.
pub fn sheet(m: &Metrics, content: f32) -> Rect {
    let top = m.inset + 44.0;
    let h = content.min(m.size.y - top - 8.0).max(80.0);
    rect(8.0, m.size.y - 8.0 - h, m.size.x - 16.0, h)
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
    fn nothing_overlaps_in_a_pill_whatever_its_name() {
        let t = Theme::default();
        for s in SCREENS {
            let m = Metrics::new(s, &t);
            for name in NAMES {
                for (state, mark) in [("off", 0.0), ("asleep", 20.0), ("on the screen", 0.0), ("the image is damaged: repair it, then try again please", 0.0)] {
                    let r = home(&m, &t, 1).pills[0];
                    let p = pill(&m, &t, r, name, (state, mark), 1.0);
                    let text: Vec<Rect> = p.name.iter().chain(&p.state).map(Line::rect).collect();
                    assert!(!p.name.is_empty() && p.name.len() <= 3 && p.state.len() <= 2);
                    for (i, a) in text.iter().enumerate() {
                        assert!(inside(*a, r) && !a.overlaps(p.icon) && clear(*a, p.launch) && clear(*a, p.edit_touch), "{s:?} {name} {state} {a:?} {p:?}");
                        assert!(text[i + 1..].iter().all(|b| !a.grown(-0.01).overlaps(*b)), "{s:?} {name} {state}");
                    }
                    assert!(apart(p.launch, p.edit_touch), "{p:?}");
                    assert!(p.launch.w >= t.layout.touch_min && p.edit_touch.w >= t.layout.touch_min);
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
    fn a_pages_title_fits_large_and_in_the_bar() {
        let t = Theme::default();
        for s in SCREENS {
            let m = Metrics::new(s, &t);
            let all = rect(0.0, m.inset, m.size.x, m.size.y - m.inset);
            for name in NAMES {
                for action in [false, true] {
                    let p = page(&m, &t, name, action);
                    let small = rect(p.small.x, p.small.y, p.title.size.x * p.shrink, p.title.size.y * p.shrink);
                    assert!(inside(p.title.rect(), all) && inside(small, all), "{s:?} {name} {p:?}");
                    assert!(!small.overlaps(p.back) && (!action || !small.overlaps(p.action)), "{s:?} {name} {p:?}");
                    assert!(p.title.pos.y >= p.back.bottom() && p.content > p.title.rect().bottom() && p.back.w >= t.layout.touch_min);
                }
            }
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
