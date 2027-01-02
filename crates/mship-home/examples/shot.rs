//! Pictures and recordings of the UI, without a window: the simulated mothershipd, the real screens, the real renderer.
//!
//! - `shot --scene home-3 --size 1080x2160 [--inset 60] --out x.png`; `--scene all --out folder`: every scene
//!   It measures the texts' contrast too, and fails when one is hard to read.
//!   `--text small|large`: any of them at another size of text and buttons
//! - `shot --record tour --fps 60 --size .. --out folder`: numbered PNGs; `--out -`: raw RGBA for
//!   `ffmpeg -f rawvideo -pix_fmt rgba -s 1080x2160 -r 60 -i - tour.mp4`
//!
//! Time is counted, not measured: the same call makes the same pictures.

use std::io::Write;
use std::path::Path;

use mship_home::input::{Input, Key};
use mship_home::keep::{Keep, Size};
use mship_home::sim::Sim;
use mship_home::ui::kit::Act;
use mship_home::ui::pages;
use mship_home::ui::place::Place;
use mship_home::ui::shots::{Do, Shot};
use mship_home::ui::{App, Screen, Wall};
use mship_liquid::font::measure;
use mship_liquid::geom::{Rect, vec2};
use mship_liquid::offscreen::Offscreen;
use mship_liquid::render::Again;
use mship_liquid::scene::{Item, Layer, Scene};
use mship_liquid::theme::Theme;

const SCENES: &[&str] = &["home-0", "home-1", "home-3", "home-8", "home-long-names", "home-stop-ask", "home-stop-ask-long", "home-stopping", "all-states", "vm-page", "rename", "vm-off", "vm-long", "rename-long", "remove", "add", "power", "toast", "failed", "battery-charging", "battery-low", "battery-full"];

struct Hand {
    plan: Vec<(f64, Do)>,
    /// (when, input), soonest last
    soon: Vec<(f64, Input)>,
}

impl Hand {
    fn new(mut plan: Vec<(f64, Do)>) -> Hand {
        plan.sort_by(|a, b| b.0.total_cmp(&a.0));
        Hand { plan, soon: vec![] }
    }

    fn step(&mut self, app: &mut App, now: f64) {
        while self.plan.last().is_some_and(|(t, _)| *t <= now) {
            let (_, what) = self.plan.pop().unwrap();
            match what {
                Do::Tap(a) => match app.hits().iter().rev().find(|h| h.act == a) {
                    Some(h) => {
                        let p = h.rect.center();
                        let held = a == Act::Page("remove-yes");
                        self.soon.extend([(now, Input::Down(p)), (now + if held { 1.6 } else { 0.09 }, Input::Up(p))]);
                    }
                    None => eprintln!("{now:.2} s: nothing to tap for {a:?}"),
                },
                Do::Act(a) => app.act(a, now),
                Do::Slide(a, k) => match app.hits().iter().rev().find(|h| h.act == a).and_then(|h| Some((h.rect, h.slide?))) {
                    Some((r, t)) => {
                        let (from, to) = (r.center(), vec2(t.x + t.w * k, r.center().y));
                        self.soon.push((now, Input::Down(from)));
                        self.soon.extend((1..=24).map(|i| (now + i as f64 / 60.0, Input::Move(from + (to - from) * (i as f32 / 24.0)))));
                        self.soon.push((now + 0.5, Input::Up(to)));
                    }
                    None => eprintln!("{now:.2} s: no slider {a:?}"),
                },
                Do::Swipe(from, by, s) => {
                    self.soon.push((now, Input::Down(from)));
                    let n = (s * 120.0) as i32;
                    self.soon.extend((1..=n).map(|i| (now + i as f64 / 120.0, Input::Move(from + by * (i as f32 / n as f32)))));
                    self.soon.push((now + s + 0.001, Input::Up(from + by)));
                }
                Do::Key(k) => self.soon.push((now, Input::Key(k))),
                Do::Type(t) => self.soon.extend(t.chars().enumerate().map(|(i, c)| (now + i as f64 * 0.12, Input::Text(c.into())))),
            }
            self.soon.sort_by(|a, b| b.0.total_cmp(&a.0));
        }
        while self.soon.last().is_some_and(|(t, _)| *t <= now) {
            let (t, i) = self.soon.pop().unwrap();
            app.input(i, t);
        }
    }
}

/// A scene of the home screen and the sheets, or a page's own (each page's file has its scenes: `shots()`).
fn scene(name: &str) -> Option<Shot> {
    if let Some(s) = pages::shots().into_iter().find(|s| s.name == name) {
        return Some(s);
    }
    let (sim, plan, end) = home(name)?;
    let sim = match name {
        "battery-charging" => Sim::new(sim).battery(48, true),
        "battery-low" => Sim::new(sim).battery(12, false),
        "battery-full" => Sim::new(sim).battery(100, true),
        _ => Sim::new(sim),
    };
    Some(Shot { name: "", sim, plan, end })
}

/// The simulation's scene, what is done in it, and when the picture is taken.
fn home(name: &str) -> Option<(&'static str, Vec<(f64, Do)>, f64)> {
    let edit = || (0.8, Do::Tap(Act::Edit("pixelos".into())));
    Some(match name {
        "home-0" => ("0", vec![], 2.0),
        "home-1" => ("1", vec![], 2.0),
        "home-3" => ("3", vec![], 2.0),
        "home-8" => ("8", vec![(0.8, Do::Swipe(vec2(150.0, 600.0), vec2(0.0, -120.0), 0.3))], 4.0),
        "home-long-names" => ("long", vec![], 2.0),
        "home-stop-ask" => ("3", vec![(0.8, Do::Tap(Act::AskStop("pixelos".into())))], 2.8),
        "home-stop-ask-long" => ("long", vec![(0.8, Do::Tap(Act::AskStop("long".into())))], 2.8),
        "home-stopping" => ("3", stop("pixelos", 0.8), 3.0),
        "all-states" => ("states", vec![], 2.5),
        "vm-page" => ("3", vec![edit()], 6.0),
        "rename" => ("3", vec![edit(), (2.0, Do::Tap(Act::Page("name"))), (2.5, Do::Type(" at home"))], 5.0),
        "vm-off" => ("3", vec![(0.8, Do::Tap(Act::Edit("sailfish".into())))], 3.0),
        "vm-long" => ("long", vec![(0.8, Do::Tap(Act::Edit("long".into())))], 3.0),
        "rename-long" => ("long", vec![(0.8, Do::Tap(Act::Edit("accents".into()))), (2.0, Do::Tap(Act::Page("name"))), (2.5, Do::Type(" à la maison"))], 5.5),
        "remove" => ("3", vec![(0.8, Do::Tap(Act::Edit("sailfish".into()))), (2.0, Do::Tap(Act::Page("remove")))], 4.5),
        "add" => ("3", vec![(0.8, Do::Tap(Act::Add))], 3.0),
        "power" => ("3", vec![(0.8, Do::Tap(Act::Status))], 3.0),
        "battery-charging" | "battery-low" | "battery-full" => ("3", vec![(0.8, Do::Tap(Act::Status))], 3.0),
        // what came of something, once its sheet is closed
        "toast" => ("3", vec![(0.8, Do::Tap(Act::Edit("sailfish".into()))), (2.0, Do::Tap(Act::Page("remove"))), (4.5, Do::Tap(Act::Page("remove-yes")))], 8.0),
        "failed" => ("8", vec![(0.8, Do::Tap(Act::Start("lab".into()))), (6.0, Do::Tap(Act::Edit("lab".into())))], 8.0),
        _ => return None,
    })
}

/// The stop drop, then its question.
fn stop(id: &str, t: f64) -> Vec<(f64, Do)> {
    vec![(t, Do::Tap(Act::AskStop(id.into()))), (t + 0.9, Do::Tap(Act::Stop(id.into())))]
}

fn motion(name: &str) -> Option<(&'static str, Vec<(f64, Do)>, f64)> {
    let up = |y: f32| Do::Swipe(vec2(150.0, 620.0), vec2(0.0, y), 0.16);
    Some(match name {
        "tour" => (
            "3",
            vec![
                (1.0, Do::Tap(Act::Start("sailfish".into()))),
                (6.6, Do::Tap(Act::Edit("pixelos".into()))),
                (8.6, Do::Tap(Act::Page("name"))),
                (9.2, Do::Type(" at home")),
                (10.7, Do::Key(Key::Enter)),
                (12.0, Do::Key(Key::Back)),
                (13.4, Do::Tap(Act::Edit("ubuntu".into()))),
                (14.8, Do::Tap(Act::Wake("ubuntu".into()))),
                (16.2, Do::Key(Key::Back)),
            ],
            18.0,
        ),
        "scroll" => ("8", vec![(0.6, up(-170.0)), (2.2, up(-220.0)), (4.0, Do::Swipe(vec2(150.0, 300.0), vec2(0.0, 300.0), 0.14))], 6.5),
        "start" => ("3", vec![(0.6, Do::Tap(Act::Start("sailfish".into())))], 7.0),
        "page" => ("3", vec![(0.5, Do::Tap(Act::Edit("ubuntu".into()))), (2.2, Do::Key(Key::Back))], 3.5),
        // a question taken back, one that is answered
        "sheet" => (
            "3",
            vec![
                (0.4, Do::Tap(Act::Edit("pixelos".into()))),
                (1.5, Do::Key(Key::Back)),
                (2.2, Do::Tap(Act::Edit("sailfish".into()))),
                // slowly down by its handle and let go, then a flick
                (3.3, Do::Swipe(vec2(196.0, 370.0), vec2(0.0, 110.0), 1.0)),
                (5.0, Do::Swipe(vec2(196.0, 370.0), vec2(0.0, 130.0), 0.10)),
                (5.9, Do::Tap(Act::Edit("sailfish".into()))),
                (6.9, Do::Tap(Act::Page("name"))),
                (7.8, Do::Type(" two")),
                (8.8, Do::Key(Key::Enter)),
                (9.9, Do::Tap(Act::Page("remove"))),
                (11.2, Do::Key(Key::Back)),
                // two quick taps
                (12.1, Do::Key(Key::Back)),
                (12.8, Do::Tap(Act::Add)),
                (12.95, Do::Tap(Act::Add)),
                (14.2, Do::Key(Key::Back)),
            ],
            15.0,
        ),
        "stop" => ("3", [vec![(0.4, Do::Tap(Act::AskStop("ubuntu".into())))], stop("pixelos", 1.6)].into_iter().flatten().collect(), 7.5),
        "pages" => (
            "3",
            vec![
                (0.5, Do::Tap(Act::Settings)),
                (1.6, Do::Swipe(vec2(150.0, 620.0), vec2(0.0, -150.0), 0.2)),
                (2.6, Do::Tap(Act::Go(Place::Performance))),
                (3.8, Do::Tap(Act::Back)),
                (5.0, Do::Swipe(vec2(6.0, 400.0), vec2(300.0, 20.0), 0.5)),
            ],
            6.5,
        ),
        _ => return None,
    })
}

fn names() -> Vec<&'static str> {
    SCENES.iter().copied().chain(pages::shots().iter().map(|s| s.name)).collect()
}

struct Args {
    scene: Option<String>,
    record: Option<String>,
    px: (u32, u32),
    inset: u32,
    text: Size,
    fps: u32,
    out: String,
}

fn args() -> Result<Args, String> {
    let mut a = Args { scene: None, record: None, px: (1080, 2160), inset: 0, text: Size::Normal, fps: 60, out: "shot.png".into() };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let v = it.next().ok_or(format!("{k}: a value is missing"))?;
        let n = |v: &str| v.parse::<u32>().map_err(|e| format!("{k} {v}: {e}"));
        match k.as_str() {
            "--scene" => a.scene = Some(v),
            "--record" => a.record = Some(v),
            "--size" => {
                let (w, h) = v.split_once('x').ok_or("--size WxH")?;
                a.px = (n(w)?, n(h)?);
            }
            "--inset" => a.inset = n(&v)?,
            "--text" => a.text = Size::named(&v).ok_or(format!("--text {v}: small, normal or large"))?,
            "--fps" => a.fps = n(&v)?.max(1),
            "--out" => a.out = v,
            _ => return Err(format!("{k}: unknown")),
        }
    }
    Ok(a)
}

/// Run the plan frame by frame; `each` gets every scene.
fn run(a: &Args, sim: Sim, plan: Vec<(f64, Do)>, end: f64, mut each: impl FnMut(&Scene, f64) -> Result<(), String>) -> Result<(), String> {
    let screen = Screen { px: a.px, top_inset_px: a.inset };
    let mut app = App::new(Box::new(sim), Theme::default());
    let mut keep = Keep::default();
    keep.set_size(a.text);
    app.set_keep(keep);
    let mut hand = Hand::new(plan);
    for n in 0..=(end * a.fps as f64) as u64 {
        let now = n as f64 / a.fps as f64;
        hand.step(&mut app, now);
        // the clock's minute turns in the third second
        let s = 57.5 + now;
        let wall = Wall { hour: 9, minute: 40 + (s / 60.0) as u8, day: mship_home::model::Day { weekday: 6, day: 2, month: 1 }, left_s: 60.0 - s % 60.0 };
        each(&app.frame(screen, now, wall).scene.unwrap_or_default(), now)?;
    }
    Ok(())
}

/// `clock`: the renderer's time goes on from scene to scene.
fn shot(a: &Args, name: &str, out: &Path, gpu: &mut Offscreen, clock: &mut f64) -> Result<(), String> {
    let Shot { sim, plan, end, .. } = scene(name).ok_or(format!("no scene {name}: {}", names().join(" ")))?;
    // the letters only flow in frames that are drawn: the last second is enough
    let mut drawn = vec![];
    run(a, sim, plan, end, |s, now| {
        if now >= end - 1.0 {
            drawn.push((s.clone(), now));
        }
        Ok(())
    })?;
    // a curve is where its time is: a renderer of its own, its clock is the scene's
    let mut own = if *clock > 0.0 && drawn.iter().any(|(s, _)| s.items.iter().any(|i| matches!(i, Item::Graph(_)))) { Some((Offscreen::new(a.px)?, 0.0)) } else { None };
    let (gpu, clock) = own.as_mut().map_or((gpu, clock), |(g, c)| (g, c));
    let begin = *clock;
    for (s, now) in &drawn {
        *clock = begin + now;
        gpu.draw(s, &Theme::default(), *clock)?;
    }
    let last = drawn.pop().map(|d| d.0).unwrap_or_default();
    settle(gpu, &last, clock).map_err(|e| format!("{name}: {e}"))?;
    gpu.save(out)?;
    let bad = contrast(a, name, gpu, last, clock)?;
    if bad == 0 { Ok(()) } else { Err(format!("{name}: {bad} lines below {LEGIBLE}:1")) }
}

/// a scene that stands still is drawn for good after this many frames
const REST: u32 = 180;

fn settle(gpu: &mut Offscreen, s: &Scene, now: &mut f64) -> Result<(), String> {
    for _ in 0..REST {
        // curves never rest: where they are is as good as anywhere
        if !gpu.draw(s, &Theme::default(), *now)? || gpu.renderer.stats().again == [Again::Glides] {
            return Ok(());
        }
        *now += 1.0 / 60.0;
    }
    Err(format!("still moving after {REST} frames"))
}

/// The least contrast of text with what is around it (WCAG AA).
const LEGIBLE: f32 = 4.5;

/// How many lines of the picture are hard to read: the strokes' colour against the same place without text, as drawn. Lines
/// that are blurred below a sheet, or fading at a list's edge, don't count.
fn contrast(a: &Args, name: &str, gpu: &mut Offscreen, s: Scene, now: &mut f64) -> Result<usize, String> {
    let with = gpu.pixels();
    let from = s.items.iter().rposition(|i| matches!(i, Item::Backdrop { .. })).unwrap_or(0);
    let mut layers: Vec<Layer> = vec![];
    let mut texts = vec![];
    for (n, i) in s.items.iter().enumerate() {
        match i {
            Item::Push(l) => layers.push(*l),
            Item::Pop => {
                layers.pop();
            }
            Item::Text(t) if n >= from => {
                let size = measure(&t.text, t.face, t.dot, a.px.0 as f32 / s.size.x);
                let r = Rect { x: t.pos.x, y: t.pos.y, w: size.x, h: size.y };
                let whole = |l: &Layer| l.opacity > 0.99 && l.clip.is_none_or(|c| r.y >= c.y + l.feather && r.bottom() <= c.bottom() - l.feather);
                if layers.iter().all(whole) && !t.text.trim().is_empty() {
                    texts.push((t.text.clone(), r));
                }
            }
            _ => {}
        }
    }
    let bare = Scene { items: s.items.iter().filter(|i| !matches!(i, Item::Text(_))).cloned().collect(), ..s };
    settle(gpu, &bare, now)?;
    let without = gpu.pixels();
    let k = a.px.0 as f32 / bare.size.x;
    let light = |p: &[u8], at: usize| {
        let c = |v: u8| if v <= 10 { v as f32 / 3294.6 } else { ((v as f32 / 255.0 + 0.055) / 1.055).powf(2.4) };
        0.2126 * c(p[at]) + 0.7152 * c(p[at + 1]) + 0.0722 * c(p[at + 2])
    };
    let mut bad = 0;
    for (text, r) in texts {
        let mut px = vec![];
        for y in (r.y * k).max(0.0) as u32..((r.bottom() * k) as u32).min(a.px.1) {
            for x in (r.x * k).max(0.0) as u32..((r.right() * k) as u32).min(a.px.0) {
                let at = ((y * a.px.0 + x) * 4) as usize;
                px.push((light(&with, at), light(&without, at)));
            }
        }
        let most = px.iter().map(|(w, o)| (w - o).abs()).fold(0.0, f32::max);
        // the strokes' middle: where the text changed the picture most
        let mut ratio: Vec<f32> = px.iter().filter(|(w, o)| (w - o).abs() > most * 0.6).map(|(w, o)| (w.max(*o) + 0.05) / (w.min(*o) + 0.05)).collect();
        ratio.sort_by(f32::total_cmp);
        // most of a line, not its average
        let r = ratio.get(ratio.len() / 5).copied().unwrap_or(0.0);
        if r < LEGIBLE {
            eprintln!("{name}: {r:.1}:1 {text:?}");
            bad += 1;
        }
    }
    Ok(bad)
}

fn record(a: &Args, name: &str, gpu: &mut Offscreen) -> Result<(), String> {
    let (sim, plan, end) = motion(name).ok_or(format!("no motion {name}: tour scroll start stop sheet page pages"))?;
    let mut n = 0;
    let mut pipe = std::io::stdout().lock();
    if a.out != "-" {
        std::fs::create_dir_all(&a.out).map_err(|e| e.to_string())?;
    }
    run(a, Sim::new(sim), plan, end, |s, now| {
        gpu.draw(s, &Theme::default(), now)?;
        n += 1;
        if a.out == "-" { pipe.write_all(&gpu.pixels()).map_err(|e| e.to_string()) } else { gpu.save(Path::new(&a.out).join(format!("{n:05}.png"))) }
    })
}

fn main() -> Result<(), String> {
    let a = args()?;
    let (mut gpu, mut clock) = (Offscreen::new(a.px)?, 0.0);
    if let Some(m) = &a.record {
        return record(&a, m, &mut gpu);
    }
    match a.scene.as_deref() {
        Some("all") => {
            std::fs::create_dir_all(&a.out).map_err(|e| e.to_string())?;
            let bad: Vec<String> = names().iter().filter_map(|n| shot(&a, n, &Path::new(&a.out).join(format!("{n}.png")), &mut gpu, &mut clock).err()).collect();
            if bad.is_empty() { Ok(()) } else { Err(bad.join("\n")) }
        }
        Some(s) => shot(&a, s, Path::new(&a.out), &mut gpu, &mut clock),
        None => Err("--scene <name> or --record <motion>".into()),
    }
}
