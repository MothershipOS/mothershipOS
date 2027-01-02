//! mothershipOS's own shell ([`crate::term`]). The cells fill the page. A finger scrolls through what was, a tap shows the keyboard,
//! a long press selects a word and more as it moves on. Every key is the shell's, also Esc: only the phone's back leaves.

use std::collections::VecDeque;

use mship_liquid::anim::Spring;
use mship_liquid::font;
use mship_liquid::geom::{Rect, Vec2, rect, vec2};
use mship_liquid::scene::{Face, Grid, Item, Layer, Next};

use crate::input::{Edit, Input, Key, Step, Stroke, Typed};
use crate::term::{Handle, pty::Size};
use crate::ui::{Kind, Wish};
use crate::ui::kit::{Act, Cx, Fx, Out, Tone, button, mix, round_button};
use crate::ui::layout::lines;
use crate::ui::page::Page;
use crate::ui::place::Place;
use crate::ui::shots::{Do, Shot};

const LONG_PRESS_S: f64 = 0.5;
/// this far (dp) and a tap is a scroll
const SLOP: f32 = 9.0;
/// beside and above the cells (dp)
const SIDE: f32 = 6.0;
const TOP: f32 = 4.0;
/// a selection that is pulled this close to an end (dp) scrolls, this fast (lines/s)
const END: f32 = 28.0;
const PULL: f32 = 12.0;
/// slower than this (lines/s) it stands
const STILL: f32 = 1.5;
/// the drops over the cells
const DROP: f32 = 48.0;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Touch {
    None,
    /// may become anything; since when
    Down(f64),
    Scroll,
    Select,
}

/// Copy and paste, where the finger left.
struct Drops {
    at: Vec2,
    s: Spring,
}

pub struct Terminal {
    term: Handle,
    touch: Touch,
    start: Vec2,
    last: Vec2,
    /// where the finger was in the last moments: its speed
    track: VecDeque<(f64, f32)>,
    /// lines/s, back into what was
    fly: f32,
    /// of a line, for a program that only knows whole ones
    rest: f32,
    drops: Option<Drops>,
    /// a cell (dp), and where the first one is in the page
    cell: Vec2,
    corner: Vec2,
    /// the page's height in the last frame: while the keyboard moves the shell isn't told each step
    high: Option<f32>,
    greeted: bool,
}

/// A font and how large it is, in px: the nearest to `line` px, and `zoom` sizes more.
fn letters(line: f32, zoom: i32) -> (Face, u32) {
    let high = |f: Face| font::cell(f).1;
    let mut all: Vec<(Face, u32)> = [Face::Small, Face::Regular].into_iter().flat_map(|f| (1..=8).map(move |k| (f, k))).collect();
    all.sort_by_key(|(f, k)| high(*f) * k);
    // of two that are equally high the one with more detail
    all.dedup_by(|a, b| high(a.0) * a.1 == high(b.0) * b.1);
    let off = |(f, k): &(Face, u32)| ((high(*f) * k) as f32 - line).abs();
    let best = (0..all.len()).min_by(|a, b| off(&all[*a]).total_cmp(&off(&all[*b]))).unwrap_or(0);
    all[(best as i32 + zoom).clamp(0, all.len() as i32 - 1) as usize]
}

impl Terminal {
    pub fn new(term: &Handle) -> Terminal {
        term.open();
        Terminal {
            term: term.clone(),
            touch: Touch::None,
            start: Vec2::default(),
            last: Vec2::default(),
            track: VecDeque::new(),
            fly: 0.0,
            rest: 0.0,
            drops: None,
            cell: vec2(1.0, 1.0),
            corner: Vec2::default(),
            high: None,
            greeted: false,
        }
    }

    /// A point of the page in cells and lines.
    fn place(&self, p: Vec2) -> (f32, f32) {
        ((p.x - self.corner.x) / self.cell.x, (p.y - self.corner.y) / self.cell.y)
    }

    /// By so many lines, back when more than 0: through what was, or in the program that fills the screen.
    fn scroll(&mut self, by: f32) -> bool {
        if !self.term.rolls_program() {
            self.rest = 0.0;
            return self.term.scroll(by);
        }
        self.rest += by;
        let whole = self.rest.trunc();
        self.rest -= whole;
        if whole != 0.0 {
            self.term.roll(whole as i32, self.place(self.last));
        }
        true
    }

    /// Nothing is selected any more, and the drops go. True: there was something.
    fn unselect(&mut self) -> bool {
        self.term.select_none();
        self.drops.take().is_some()
    }

    fn copy(&mut self, fx: &mut Fx) {
        if let Some(s) = self.term.selected() {
            self.term.set_clip(s);
            fx.say("Copied");
        }
        self.unselect();
    }

    fn paste(&mut self, fx: &mut Fx) {
        self.unselect();
        match self.term.clip() {
            s if s.is_empty() => fx.say("Nothing was copied yet"),
            s => self.term.paste(&s),
        }
    }

    /// The terminal's own keys.
    fn own(&mut self, s: &Stroke, fx: &mut Fx) -> bool {
        let (Typed::Text(t), true) = (&s.typed, s.mods.ctrl && !s.mods.alt) else { return false };
        let zoom = self.term.zoom();
        match t.as_str() {
            "c" | "C" if s.mods.shift => self.copy(fx),
            "v" | "V" if s.mods.shift => self.paste(fx),
            "+" | "=" => self.term.set_zoom(zoom + 1),
            "-" => self.term.set_zoom(zoom - 1),
            "0" => self.term.set_zoom(0),
            _ => return false,
        }
        true
    }

    /// What the screen's keyboard asks for beyond keys.
    fn edit(&mut self, e: Edit, fx: &mut Fx) -> bool {
        match e {
            Edit::Move(step, _) => self.term.walk(step),
            Edit::Copy => self.copy(fx),
            Edit::Paste => self.paste(fx),
            _ => return false,
        }
        (self.fly, self.drops) = (0.0, None);
        true
    }

    /// Time goes on: a long press, a flight, a selection that is pulled over an end.
    fn step(&mut self, cx: &Cx, out: &mut Out, at: Rect) {
        match self.touch {
            Touch::Down(since) if cx.now >= since + LONG_PRESS_S => {
                self.touch = Touch::Select;
                self.term.select_word(self.place(self.last));
            }
            Touch::Down(since) => out.due(Next::At(since + LONG_PRESS_S)),
            Touch::Select => {
                let over = (END - self.last.y).max(0.0) - (self.last.y - (at.h - END)).max(0.0);
                if over != 0.0 && self.term.selected().is_some() && !self.term.rolls_program() {
                    if cx.dt == 0.0 || self.term.scroll((over / END).clamp(-2.0, 2.0) * PULL * cx.dt) {
                        out.due(Next::Now);
                    }
                    self.term.select_to(self.place(self.last));
                }
            }
            _ => {}
        }
        if self.fly != 0.0 {
            if !self.scroll(self.fly * cx.dt) && cx.dt > 0.0 {
                self.fly = 0.0;
            }
            self.fly *= (-cx.theme.motion.scroll_friction * cx.dt).exp();
            if self.fly.abs() < STILL {
                self.fly = 0.0;
            } else {
                out.due(Next::Now);
            }
        }
    }

    fn drops(&mut self, cx: &Cx, out: &mut Out, at: Rect) {
        let Some(d) = &mut self.drops else { return };
        let k = out.spring(cx, &mut d.s, cx.theme.motion.spring_time, 1.0).clamp(0.0, 1.0);
        let copy = self.term.selected().is_some();
        let (w, gap) = (112.0, 10.0);
        let wide = if copy { 2.0 * w + gap } else { w };
        // above the finger, or below it where there is no room
        let y = if d.at.y > DROP + 40.0 { d.at.y - DROP - 32.0 } else { d.at.y + 32.0 };
        let y = at.y + y.clamp(8.0, (at.h - DROP - 8.0).max(8.0));
        let x = at.x + (d.at.x - wide / 2.0).clamp(8.0, (at.w - wide - 8.0).max(8.0));
        let all = [("copy", "Copy", "copy"), ("paste", "Paste", "paste")];
        out.push(Layer { opacity: k, offset: vec2(0.0, mix(14.0, 0.0, k)), ..Layer::default() });
        for (i, (symbol, word, act)) in all.into_iter().skip(!copy as usize).enumerate() {
            button(cx, out, rect(x + i as f32 * (w + gap), y, w, DROP), symbol, word, Tone::Plain, Act::Page(act));
        }
        out.pop();
    }

    /// Why there is no shell.
    fn failed(&self, cx: &Cx, out: &mut Out, at: Rect, why: &str) {
        let t = cx.theme;
        let x = at.x + t.layout.margin + 6.0;
        let ls = lines(&cx.m, why, vec2(x, at.y + 24.0), Face::Regular, t.text.body_dot, at.right() - t.layout.margin - 6.0 - x, 6);
        out.lines("terminal-failed", "", &ls, cx.ink(t.text.normal));
        let y = ls.last().map_or(at.y, |l| l.rect().bottom()) + 20.0;
        button(cx, out, rect(x, y, 150.0, DROP), "refresh", "Try again", Tone::Main, Act::Page("again"));
    }
}

impl Page for Terminal {
    fn title(&self, _cx: &Cx) -> String {
        "Terminal".into()
    }

    fn fixed(&self) -> bool {
        true
    }

    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let (t, px) = (&cx.theme.terminal, cx.m.scale);
        out.solid(at, 0.0, t.background);
        if let Some(Some(why)) = self.term.ended() {
            self.failed(cx, out, at, &why);
            return at.h;
        }
        let (face, k) = letters(t.line * px, self.term.zoom());
        let (w, h) = font::cell(face);
        let (w, h) = ((w * k) as f32, (h * k) as f32);
        let cols = ((at.w - 2.0 * SIDE) * px / w).floor().max(2.0);
        let rows = ((at.h - TOP) * px / h).floor().max(1.0);
        self.cell = vec2(w / px, h / px);
        self.corner = vec2(((at.w * px - cols * w) / 2.0).round() / px, ((at.y + TOP) * px).ceil() / px - at.y);
        // the first time the shell starts with it
        if self.high.is_none_or(|h| h == at.h) {
            self.term.resize(Size { cols: cols as u16, rows: rows as u16, cell: (w as u16, h as u16) });
        } else {
            out.due(Next::Now);
        }
        self.high = Some(at.h);
        self.step(cx, out, at);

        let v = self.term.view(t);
        let corner = vec2(at.x, at.y) + self.corner;
        out.push(Layer { clip: Some(Rect { y: corner.y, h: rows * self.cell.y, ..at }), ..Layer::default() });
        let pos = corner - vec2(0.0, (v.above * h).round() / px);
        out.items.push(Item::Grid(Grid { pos, face, dot: k as f32 / px, cells: v.cells, cursor: v.cursor }));
        out.pop();
        // where one is in what was, and the way to its end
        if let Some(p) = self.term.position().filter(|p| *p > 0.0) {
            let (long, room) = (36.0, at.h - 8.0);
            out.solid(rect(at.right() - 4.0, at.y + 4.0 + (1.0 - p) * (room - long), 3.0, long), 1.5, cx.theme.text.dim.alpha(0.7));
            if self.drops.is_none() {
                round_button(cx, out, rect(at.right() - DROP - 12.0, at.bottom() - DROP - 12.0, DROP, DROP), "chevron-down", Act::Page("end"));
            }
        }
        self.drops(cx, out, at);
        at.h
    }

    fn tick(&mut self, _cx: &Cx, fx: &mut Fx) -> Option<f64> {
        if !std::mem::replace(&mut self.greeted, true) {
            fx.wish(Wish::Keyboard(Some(Kind::Terminal)));
        }
        // "exit"
        fx.close |= self.term.ended() == Some(None);
        None
    }

    fn finger(&mut self, cx: &Cx, i: &Input, fx: &mut Fx) {
        match *i {
            Input::Down(p) => {
                // one that flies is only stopped
                self.touch = if self.fly != 0.0 { Touch::Scroll } else { Touch::Down(cx.now) };
                (self.start, self.last, self.fly) = (p, p, 0.0);
                self.track = [(cx.now, p.y)].into();
            }
            Input::Move(p) => {
                let from = std::mem::replace(&mut self.last, p);
                self.track.push_back((cx.now, p.y));
                while self.track.len() > 2 && cx.now - self.track[0].0 > 0.08 {
                    self.track.pop_front();
                }
                if matches!(self.touch, Touch::Down(_)) && (p - self.start).len() > SLOP {
                    self.touch = Touch::Scroll;
                }
                match self.touch {
                    Touch::Scroll => _ = self.scroll((p.y - from.y) / self.cell.y),
                    Touch::Select => self.term.select_to(self.place(p)),
                    _ => {}
                }
            }
            Input::Up(p) => match std::mem::replace(&mut self.touch, Touch::None) {
                Touch::Down(_) => {
                    if !self.unselect() {
                        self.term.click(self.place(p));
                        fx.wish(Wish::Keyboard(Some(Kind::Terminal)));
                    }
                }
                Touch::Scroll => {
                    let (a, b) = (self.track[0], self.track[self.track.len() - 1]);
                    let dt = (b.0 - a.0) as f32;
                    // it rested before it left; a program gets no more than the finger did
                    if dt > 0.004 && cx.now - b.0 < 0.06 && !self.term.rolls_program() {
                        self.fly = (b.1 - a.1) / dt / self.cell.y;
                    }
                }
                Touch::Select => self.drops = Some(Drops { at: p, s: Spring { value: 0.0, velocity: 0.0, target: 1.0 } }),
                Touch::None => {}
            },
            Input::Cancel => {
                self.touch = Touch::None;
                if self.drops.is_none() {
                    self.term.select_none();
                }
            }
            Input::Wheel(p, d) => {
                (self.last, self.fly) = (p, 0.0);
                self.scroll(-d / self.cell.y);
            }
            _ => {}
        }
    }

    fn stroke(&mut self, _cx: &Cx, s: &Stroke, fx: &mut Fx) -> bool {
        // the desktop's keys, and the phone's back
        if s.mods.logo || s.typed == Typed::Key(Key::Back) {
            return false;
        }
        if !self.own(s, fx) {
            (self.fly, self.drops) = (0.0, None);
            self.term.stroke(s);
        }
        true
    }

    fn typed(&mut self, cx: &Cx, i: &Input, fx: &mut Fx) -> bool {
        match i {
            Input::Text(t) => self.stroke(cx, &Stroke::text(t.as_str(), Default::default()), fx),
            Input::Key(k) => self.stroke(cx, &Stroke::key(*k, Default::default()), fx),
            Input::Edit(e) => self.edit(*e, fx),
            _ => false,
        }
    }

    fn act(&mut self, _cx: &Cx, a: &Act, fx: &mut Fx) {
        match a {
            Act::Page("copy") => self.copy(fx),
            Act::Page("paste") => self.paste(fx),
            Act::Page("end") => {
                self.fly = 0.0;
                self.term.scroll(f32::MIN);
            }
            Act::Page("again") => {
                self.term.open();
                self.high = None;
            }
            _ => {}
        }
    }

    fn back(&mut self, _cx: &Cx, _fx: &mut Fx) -> bool {
        self.unselect()
    }

    fn closed(&mut self, fx: &mut Fx) {
        self.unselect();
        fx.wish(Wish::Keyboard(None));
    }
}

pub fn shots() -> Vec<Shot> {
    let new = |name| Shot::new(name, Place::Terminal);
    // held, and hardly moved
    let hold = |at| Do::Swipe(at, vec2(1.0, 0.0), 0.8);
    vec![
        new("page-terminal"),
        new("page-terminal-select").then(1.8, hold(vec2(290.0, 204.0))),
        new("page-terminal-back").then(1.8, Do::Swipe(vec2(150.0, 300.0), vec2(0.0, 130.0), 0.8)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::Mods;
    use crate::term::Source;
    use crate::ui::tests::{Run, targets};
    use mship_liquid::geom::Color;
    use std::process::Command;
    use std::time::{Duration, Instant};

    fn open() -> Run {
        Run::open(Place::Terminal)
    }

    fn grid(r: &mut Run) -> Grid {
        let s = r.frame().scene.unwrap();
        s.items.iter().find_map(|i| if let Item::Grid(g) = i { Some(g.clone()) } else { None }).expect("no cells")
    }

    fn rows(r: &mut Run) -> Vec<String> {
        grid(r).cells.cells.chunks(grid(r).cells.cols).map(|r| r.iter().map(|c| c.c).collect::<String>().trim_end().to_string()).collect()
    }

    /// The middle of the first cell that begins this text.
    fn find(r: &mut Run, s: &str) -> Vec2 {
        let (row, col) = rows(r).iter().enumerate().find_map(|(i, t)| Some((i, t.find(s).map(|b| t[..b].chars().count())?))).unwrap_or_else(|| panic!("no {s}"));
        let (g, (w, h)) = (grid(r), font::cell(Face::Small));
        g.pos + vec2((col as f32 + 0.5) * w as f32, (row as f32 + 0.5) * h as f32) * g.dot
    }

    fn hold(r: &mut Run, p: Vec2, by: Vec2) {
        r.app.input(Input::Down(p), r.now);
        r.pass(0.7);
        r.app.input(Input::Move(p + by), r.now);
        r.pass(0.1);
        r.app.input(Input::Up(p + by), r.now);
        r.pass(0.6);
    }

    /// With this at a real terminal device.
    fn run(script: &'static str) -> Run {
        let mut r = Run::new("3");
        r.app.terminal().set_source(Source::Command(Box::new(move || {
            let mut c = Command::new("/bin/sh");
            c.args(["-c", script]);
            c
        })));
        r.go(Place::Terminal);
        r
    }

    fn until(r: &mut Run, f: impl Fn(&mut Run) -> bool) {
        let start = Instant::now();
        while !f(r) {
            assert!(start.elapsed() < Duration::from_secs(10), "{:?}", r.texts());
            std::thread::sleep(Duration::from_millis(5));
            r.app.terminal().ready();
            r.pass(0.02);
        }
    }

    #[test]
    fn it_fills_the_page_with_whole_cells_and_then_rests() {
        for screen in [crate::ui::tests::NIO, crate::ui::tests::SHORT] {
            let mut r = Run::on("3", screen);
            r.go(Place::Terminal);
            assert!(r.says("Terminal"));
            let g = grid(&mut r);
            let scale = screen.px.0 as f32 / r.frame().scene.unwrap().size.x;
            for v in [g.pos.x, g.pos.y, g.dot] {
                assert!((v * scale - (v * scale).round()).abs() < 0.01, "{v}");
            }
            assert!((55..=65).contains(&g.cells.cols), "{}", g.cells.cols);
            let f = r.pass(3.0);
            assert!(matches!(f.next, Next::At(t) if t - r.now > 9.0), "{:?}", f.next);
            assert!(r.frame().scene == r.frame().scene);
            targets(&r, "terminal");
        }
    }

    #[test]
    fn the_keyboard_comes_with_it_and_goes_with_it() {
        let mut r = open();
        assert_eq!(r.app.keyboard(), Some(Kind::Terminal));
        // put away by hand: a tap brings it back
        let p = find(&mut r, "~");
        r.touch_at(p);
        assert_eq!(r.app.keyboard(), Some(Kind::Terminal));
        r.key(Key::Back);
        assert_eq!((r.app.keyboard(), r.place()), (None, None));
    }

    #[test]
    fn a_long_press_selects_a_word_and_copy_and_paste_come_as_drops() {
        let mut r = open();
        let p = find(&mut r, "notes.txt");
        hold(&mut r, p, vec2(0.5, 0.0));
        targets(&r, "drops");
        assert!(r.says("Copy") && r.says("Paste") && r.app.wishes().is_empty());
        r.tap(Act::Page("copy"));
        assert!(r.says("Copied") && !r.says("Paste"));
        assert_eq!(r.app.terminal().clip(), "notes.txt");
        // in an empty place there is only something to paste
        let p = find(&mut r, "disk") + vec2(200.0, 0.0);
        hold(&mut r, p, vec2(0.0, 0.0));
        assert!(!r.has(Act::Page("copy")) && r.has(Act::Page("paste")));
        // back takes the drops first
        r.key(Key::Back);
        assert!(!r.has(Act::Page("paste")) && r.place() == Some(Place::Terminal));
    }

    #[test]
    fn a_finger_scrolls_flies_on_and_comes_back_by_the_drop() {
        let mut r = open();
        let end = rows(&mut r);
        r.touch(vec2(150.0, 300.0), vec2(0.0, 200.0));
        let left = rows(&mut r);
        assert!(left != end && r.has(Act::Page("end")));
        r.pass(3.0);
        assert!(rows(&mut r) != left, "it doesn't fly");
        let f = r.frame();
        assert!(matches!(f.next, Next::At(t) if t - r.now > 5.0), "{:?}", f.next);
        r.tap(Act::Page("end"));
        assert!(rows(&mut r) == end && !r.has(Act::Page("end")));
    }

    #[test]
    fn a_swipe_from_the_left_edge_leaves() {
        let mut r = open();
        r.touch(vec2(5.0, 300.0), vec2(250.0, 0.0));
        r.pass(1.0);
        assert_eq!(r.place(), None);
    }

    #[test]
    fn larger_and_smaller_by_the_keys() {
        let mut r = open();
        let ctrl = Mods { ctrl: true, ..Mods::default() };
        let cols = grid(&mut r).cells.cols;
        r.input(Input::Stroke(Stroke::text("+", ctrl)));
        assert!(grid(&mut r).cells.cols < cols);
        // it stays when the page comes again
        r.key(Key::Back);
        r.pass(1.0);
        r.go(Place::Terminal);
        assert!(grid(&mut r).cells.cols < cols);
        r.input(Input::Stroke(Stroke::text("0", ctrl)));
        assert_eq!(grid(&mut r).cells.cols, cols);
        let sizes: Vec<u32> = (-9..=20).map(|z| letters(39.0, z)).map(|(f, k)| font::cell(f).1 * k).collect();
        assert!(sizes.is_sorted() && sizes[9] == 36, "{sizes:?}");
    }

    #[test]
    fn every_key_is_the_shells_but_back_and_it_runs_on_when_left() {
        let mut r = run("stty -echo -icanon; echo ready; while :; do dd bs=8 count=1 2>/dev/null | od -An -c; done");
        until(&mut r, |r| rows(r)[0] == "ready");
        r.input(Input::Stroke(Stroke::key(Key::Escape, Mods::default())));
        until(&mut r, |r| rows(r)[1].contains("033"));
        assert_eq!(r.place(), Some(Place::Terminal));
        r.input(Input::Stroke(Stroke::key(Key::Back, Mods::default())));
        r.pass(1.0);
        assert_eq!(r.place(), None);
        r.go(Place::Terminal);
        assert!(rows(&mut r)[0] == "ready" && rows(&mut r)[1].contains("033"));
        r.write("q");
        until(&mut r, |r| rows(r)[2].contains('q'));
    }

    fn slide(r: &mut Run, steps: i32) {
        r.input(Input::Edit(Edit::Move(Step::Chars(steps), false)));
    }

    /// What arrives at a program that reads key by key, on a screen set up like this, for a move of two to the left and "q".
    fn arrives(setup: &'static str, bytes: usize) -> String {
        let script = format!("stty -echo -icanon; printf '{setup}'; echo ready; head -c {bytes} | od -An -c; read x");
        let mut r = run(script.leak());
        until(&mut r, |r| rows(r).iter().any(|l| l == "ready"));
        slide(&mut r, -2);
        r.write("qrstuv");
        until(&mut r, |r| rows(r).iter().any(|l| l.contains(['0', 'q'])));
        rows(&mut r).into_iter().find(|l| l.contains(['0', 'q'])).unwrap().split_whitespace().collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn the_cursor_keys_go_as_the_program_expects_them_and_only_where_it_reads_them() {
        assert_eq!(arrives("", 6), "033 [ D 033 [ D");
        assert_eq!(arrives("\\033[?1h", 6), "033 O D 033 O D");
        // a program that has the screen or reads the mouse, and didn't ask for cursor keys: nothing of the move
        assert_eq!(arrives("\\033[?1049h", 6), "q r s t u v");
        assert_eq!(arrives("\\033[?1000h", 6), "q r s t u v");
        // an editor, also one that takes the mouse
        assert_eq!(arrives("\\033[?1049h\\033[?1000h\\033[?1h", 6), "033 O D 033 O D");
    }

    #[test]
    fn no_arrows_into_a_line_the_kernel_edits() {
        let mut r = run("echo ready; cat -v");
        until(&mut r, |r| rows(r)[0] == "ready");
        slide(&mut r, -3);
        let p = find(&mut r, "ready");
        r.touch_at(p);
        r.write("q");
        r.key(Key::Enter);
        until(&mut r, |r| rows(r)[2] == "q");
        assert_eq!(rows(&mut r)[1], "q");
    }

    /// A real shell: the finger on the space bar, and a tap on the line.
    #[test]
    fn the_cursor_moves_in_bashs_line_by_the_space_bar_and_by_a_tap() {
        let mut r = run("INPUTRC=/dev/null HISTFILE=/dev/null exec bash --norc --noprofile -i");
        until(&mut r, |r| rows(r).iter().any(|l| l.ends_with('$')));
        r.write("echo ac");
        until(&mut r, |r| rows(r).iter().any(|l| l.ends_with("echo ac")));
        // a finger along the space bar of the keyboard that is shown, as far as one step
        r.pass(1.0);
        let p = r.app.keyboard.space();
        r.app.input(Input::Down(p), r.now);
        r.pass(0.3);
        r.app.input(Input::Move(p - vec2(18.0, 0.0)), r.now);
        r.pass(0.1);
        r.app.input(Input::Up(p - vec2(18.0, 0.0)), r.now);
        r.write("b");
        until(&mut r, |r| rows(r).iter().any(|l| l.ends_with("echo abc")));
        let at = find(&mut r, "abc");
        r.touch_at(at);
        r.write("x");
        until(&mut r, |r| rows(r).iter().any(|l| l.ends_with("echo xabc")));
        r.key(Key::Enter);
        until(&mut r, |r| rows(r).iter().any(|l| l == "xabc"));
    }

    #[test]
    fn exit_goes_back_and_a_failure_is_told() {
        let mut r = run("read x; exit 0");
        r.key(Key::Enter);
        until(&mut r, |r| r.place().is_none());
        let mut r = run("exit 7");
        until(&mut r, |r| r.says("with the error 7"));
        targets(&r, "failed");
        assert_eq!(r.place(), Some(Place::Terminal));
        r.app.terminal().set_source(Source::picture());
        r.tap(Act::Page("again"));
        assert!(!rows(&mut r).is_empty());
    }

    #[test]
    fn a_selection_is_seen() {
        let mut r = open();
        let p = find(&mut r, "notes.txt");
        hold(&mut r, p, vec2(0.0, 0.0));
        let back = Color::rgba(mship_liquid::theme::Theme::default().terminal.selection) | 255;
        assert_eq!(grid(&mut r).cells.cells.iter().filter(|c| c.bg == back).count(), 9);
    }
}
