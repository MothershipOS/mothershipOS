//! Pictures and recordings of the UI, without a window: the simulated mothershipd, the real screens, the real renderer.
//!
//! - `shot --scene home-3 --size 1080x2160 [--inset 60] --out x.png`; `--scene all --out folder`: every scene
//! - `shot --record tour --fps 60 --size .. --out folder`: numbered PNGs; `--out -`: raw RGBA for
//!   `ffmpeg -f rawvideo -pix_fmt rgba -s 1080x2160 -r 60 -i - tour.mp4`
//!
//! Time is counted, not measured: the same call makes the same pictures.

use std::io::Write;
use std::path::Path;

use mship_home::input::{Input, Key};
use mship_home::sim::Sim;
use mship_home::ui::kit::Act;
use mship_home::ui::{App, Screen, Wall};
use mship_liquid::geom::{Vec2, vec2};
use mship_liquid::offscreen::Offscreen;
use mship_liquid::scene::Scene;
use mship_liquid::theme::Theme;

const SCENES: &[&str] = &["home-0", "home-1", "home-3", "home-8", "home-long-names", "all-states", "vm-page", "rename", "vm-off", "vm-long", "rename-long", "remove", "add", "power", "toast"];

/// What the finger and the keyboard do, and when (s).
enum Do {
    Tap(Act),
    /// from, by, how long
    Swipe(Vec2, Vec2, f64),
    Key(Key),
    Type(&'static str),
}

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
                        self.soon.extend([(now, Input::Down(p)), (now + 0.09, Input::Up(p))]);
                    }
                    None => eprintln!("{now:.2} s: nothing to tap for {a:?}"),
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

/// The simulation's scene, what is done in it, and when the picture is taken.
fn scene(name: &str) -> Option<(&'static str, Vec<(f64, Do)>, f64)> {
    let edit = || (0.8, Do::Tap(Act::Edit("pixelos".into())));
    Some(match name {
        "home-0" => ("0", vec![], 2.0),
        "home-1" => ("1", vec![], 2.0),
        "home-3" => ("3", vec![], 2.0),
        "home-8" => ("8", vec![(0.8, Do::Swipe(vec2(150.0, 600.0), vec2(0.0, -120.0), 0.3))], 4.0),
        "home-long-names" => ("long", vec![], 2.0),
        "all-states" => ("states", vec![], 2.5),
        "vm-page" => ("3", vec![edit()], 6.0),
        "rename" => ("3", vec![edit(), (2.0, Do::Tap(Act::Page("name"))), (2.5, Do::Type(" at home"))], 5.0),
        "vm-off" => ("3", vec![(0.8, Do::Tap(Act::Edit("sailfish".into())))], 3.0),
        "vm-long" => ("long", vec![(0.8, Do::Tap(Act::Edit("long".into())))], 3.0),
        "rename-long" => ("long", vec![(0.8, Do::Tap(Act::Edit("accents".into()))), (2.0, Do::Tap(Act::Page("name"))), (2.5, Do::Type(" à la maison"))], 5.5),
        "remove" => ("3", vec![(0.8, Do::Tap(Act::Edit("sailfish".into()))), (2.0, Do::Tap(Act::Page("remove")))], 4.5),
        "add" => ("8", vec![(0.8, Do::Tap(Act::Add))], 3.0),
        "power" => ("3", vec![(0.8, Do::Swipe(vec2(54.0, 0.0), Vec2::default(), 0.8))], 3.0),
        "toast" => ("8", vec![(0.8, Do::Tap(Act::Start("lab".into())))], 6.5),
        _ => return None,
    })
}

fn motion(name: &str) -> Option<(&'static str, Vec<(f64, Do)>, f64)> {
    let up = |y: f32| Do::Swipe(vec2(150.0, 620.0), vec2(0.0, y), 0.16);
    Some(match name {
        "tour" => (
            "8",
            vec![
                (1.0, Do::Tap(Act::Start("sailfish".into()))),
                (3.0, up(-170.0)),
                (4.6, up(-220.0)),
                (6.0, Do::Swipe(vec2(150.0, 300.0), vec2(0.0, 300.0), 0.14)),
                (7.6, Do::Tap(Act::Wake("ubuntu".into()))),
                (9.2, Do::Tap(Act::Edit("pixelos".into()))),
                (11.2, Do::Tap(Act::Page("name"))),
                (11.6, Do::Type(" at home")),
                (13.0, Do::Key(Key::Enter)),
                (14.5, Do::Key(Key::Back)),
                (16.0, Do::Tap(Act::Stop("debian".into()))),
                (17.0, Do::Tap(Act::Add)),
                (19.0, Do::Key(Key::Back)),
            ],
            20.5,
        ),
        "start" => ("3", vec![(0.6, Do::Tap(Act::Start("sailfish".into())))], 7.0),
        "page" => ("3", vec![(0.5, Do::Tap(Act::Edit("ubuntu".into()))), (2.2, Do::Key(Key::Back))], 3.5),
        _ => return None,
    })
}

struct Args {
    scene: Option<String>,
    record: Option<String>,
    px: (u32, u32),
    inset: u32,
    fps: u32,
    out: String,
}

fn args() -> Result<Args, String> {
    let mut a = Args { scene: None, record: None, px: (1080, 2160), inset: 0, fps: 60, out: "shot.png".into() };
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
            "--fps" => a.fps = n(&v)?.max(1),
            "--out" => a.out = v,
            _ => return Err(format!("{k}: unknown")),
        }
    }
    Ok(a)
}

/// Run the plan frame by frame; `each` gets every scene.
fn run(a: &Args, sim: &str, plan: Vec<(f64, Do)>, end: f64, mut each: impl FnMut(&Scene, f64) -> Result<(), String>) -> Result<(), String> {
    let screen = Screen { px: a.px, top_inset_px: a.inset };
    let mut app = App::new(Box::new(Sim::new(sim)), Theme::default());
    let mut hand = Hand::new(plan);
    for n in 0..=(end * a.fps as f64) as u64 {
        let now = n as f64 / a.fps as f64;
        hand.step(&mut app, now);
        // the clock's minute turns in the third second
        let s = 57.5 + now;
        let wall = Wall { hour: 9, minute: 40 + (s / 60.0) as u8, left_s: 60.0 - s % 60.0 };
        each(&app.frame(screen, now, wall).scene, now)?;
    }
    Ok(())
}

fn shot(a: &Args, name: &str, out: &Path, gpu: &mut Offscreen) -> Result<(), String> {
    let (sim, mut plan, end) = scene(name).ok_or(format!("no scene {name}: {}", SCENES.join(" ")))?;
    // the settings button is where the screen ends
    if name == "power" {
        let y = a.px.1 as f32 * Theme::default().layout.width_dp / a.px.0 as f32 - 54.0;
        plan = vec![(0.8, Do::Swipe(vec2(54.0, y), Vec2::default(), 0.8))];
    }
    let mut last = (Scene::default(), 0.0);
    run(a, sim, plan, end, |s, now| {
        last = (s.clone(), now);
        // the letters only flow in frames that are drawn: the last second is enough
        if now < end - 1.0 { Ok(()) } else { gpu.draw(s, &Theme::default(), now).map(|_| ()) }
    })?;
    while gpu.draw(&last.0, &Theme::default(), last.1)? {
        last.1 += 1.0 / 60.0;
    }
    gpu.save(out)
}

fn record(a: &Args, name: &str, gpu: &mut Offscreen) -> Result<(), String> {
    let (sim, plan, end) = motion(name).ok_or(format!("no motion {name}: tour start page"))?;
    let mut n = 0;
    let mut pipe = std::io::stdout().lock();
    if a.out != "-" {
        std::fs::create_dir_all(&a.out).map_err(|e| e.to_string())?;
    }
    run(a, sim, plan, end, |s, now| {
        gpu.draw(s, &Theme::default(), now)?;
        n += 1;
        if a.out == "-" { pipe.write_all(&gpu.pixels()).map_err(|e| e.to_string()) } else { gpu.save(Path::new(&a.out).join(format!("{n:05}.png"))) }
    })
}

fn main() -> Result<(), String> {
    let a = args()?;
    let mut gpu = Offscreen::new(a.px)?;
    if let Some(m) = &a.record {
        return record(&a, m, &mut gpu);
    }
    match a.scene.as_deref() {
        Some("all") => {
            std::fs::create_dir_all(&a.out).map_err(|e| e.to_string())?;
            SCENES.iter().try_for_each(|n| shot(&a, n, &Path::new(&a.out).join(format!("{n}.png")), &mut gpu))
        }
        Some(s) => shot(&a, s, Path::new(&a.out), &mut gpu),
        None => Err("--scene <name> or --record <motion>".into()),
    }
}
