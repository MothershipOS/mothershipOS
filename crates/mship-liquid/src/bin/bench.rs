//! What a frame costs on this GPU, without a window: `mship-liquid-bench [frames]`. Made for the phone, where it says
//! whether the home screen fits 60 and 90 Hz; on a PC it only says that everything runs.

use std::time::Instant;

use mship_liquid::offscreen::Offscreen;
use mship_liquid::render::Pass;
use mship_liquid::sample;
use mship_liquid::scene::{Item, Scene};
use mship_liquid::theme::Theme;

const SCREENS: [(u32, u32); 2] = [(1080, 2160), (1080, 2520)];
const HZ: f64 = 90.0;

type Film = Box<dyn Fn(&Theme, (u32, u32), usize, usize, f64) -> Scene>;

/// The scenes: a name and the picture of frame `i` of `n`, at a time.
fn films() -> Vec<(&'static str, Film)> {
    let curves = sample::series(4, 0.0);
    vec![
        ("idle, 3 pills", Box::new(|t, px, _, _, _| sample::home(t, px, 3, 0.0, "21:07"))),
        ("idle, 8 pills", Box::new(|t, px, _, _, _| sample::home(t, px, 8, 0.0, "21:07"))),
        ("scrolling", Box::new(|t, px, i, n, _| sample::home(t, px, 8, (i as f32 / n as f32 * 12.0).sin().abs() * 420.0, "21:07"))),
        (
            "text flowing",
            Box::new(|t, px, i, _, _| {
                let mut s = sample::home(t, px, 5, 0.0, "21:07");
                for x in &mut s.items {
                    // every line, another one each half second
                    if let Item::Text(x) = x
                        && i / 45 % 2 == 1
                    {
                        x.text = x.text.chars().rev().collect();
                    }
                }
                s
            }),
        ),
        (
            "sheet opening",
            Box::new(|t, px, i, _, _| {
                // again and again a new one: 0.3 s up, a moment, 0.2 s down, a moment without it
                let (n, x) = (i / 60, (i % 60) as f32);
                let open = 1.0 - (1.0 - (x / 27.0).min(1.0)).powi(3) - ((x - 32.0) / 18.0).clamp(0.0, 1.0).powi(2);
                let home = sample::home(t, px, 5, 0.0, "21:07");
                if open <= 0.0 {
                    return home;
                }
                let below = home.items.len();
                let mut s = sample::sheet(t, home, open);
                for x in &mut s.items[below..] {
                    if let Item::Text(x) = x {
                        x.id = x.id.wrapping_add(n as u64);
                    }
                }
                s
            }),
        ),
        (
            "pill starting",
            Box::new(|t, px, i, n, _| {
                let mut s = sample::home(t, px, 5, 0.0, "21:07");
                for x in &mut s.items {
                    if let Item::Glass(g) = x
                        && let Some(f) = &mut g.fill
                    {
                        (f.level, f.phase) = (i as f32 / n as f32, i as f32 * 0.05);
                    }
                }
                s
            }),
        ),
        // 20 of them, others as soon as the last ones have arrived
        ("numbers", Box::new(|t, px, i, _, _| sample::numbers(t, px, i / 50))),
        (
            "live graphs",
            Box::new(move |t, px, _, _, now| {
                // measured here, which isn't counted as the frame's
                sample::measure(&curves, now);
                sample::graphs(t, px, &curves, now)
            }),
        ),
        // each cell another letter in each frame
        ("terminal", Box::new(|t, px, i, _, _| sample::terminal(t, px, i))),
    ]
}

/// median, 95 %, worst
fn spread(mut v: Vec<f32>) -> [f32; 3] {
    v.sort_by(f32::total_cmp);
    if v.is_empty() { [0.0; 3] } else { [v[v.len() / 2], v[(v.len() - 1) * 95 / 100], v[v.len() - 1]] }
}

fn finish() {
    let p = mship_liquid::offscreen::Context::load("glFinish");
    if !p.is_null() {
        // its type in the GLES headers
        unsafe { std::mem::transmute::<*const std::ffi::c_void, extern "C" fn()>(p)() }
    }
}

fn ms(d: std::time::Duration) -> f32 {
    d.as_secs_f32() * 1e3
}

/// A pass over all frames of a scene: its name, ms and pixels.
struct Sum {
    name: &'static str,
    ms: f32,
    px: u64,
}

/// What is made when a sheet comes for the first time: each picture of it, the slowest three printed.
fn first_opening(theme: &Theme) -> Result<(), String> {
    let px = SCREENS[0];
    let mut o = Offscreen::new(px)?;
    o.renderer.warm_up(theme, px)?;
    let home = sample::home(theme, px, 5, 0.0, "21:07");
    for i in 0..30 {
        o.draw(&home, theme, i as f64 / 60.0)?;
    }
    finish();
    let mut all = vec![];
    for i in 1..=20 {
        let x = i as f32 / 20.0;
        let scene = sample::sheet(theme, home.clone(), x * x * (3.0 - 2.0 * x));
        let t = Instant::now();
        o.draw(&scene, theme, 1.0 + i as f64 / 60.0)?;
        let cpu = ms(t.elapsed());
        finish();
        all.push((cpu, ms(t.elapsed()), i, o.renderer.stats().passes.iter().map(|p| p.name).collect::<Vec<_>>()));
    }
    let median = spread(all.iter().map(|a| a.0).collect())[0];
    all.sort_by(|a, b| b.1.total_cmp(&a.1));
    let worst: Vec<String> = all.iter().take(3).map(|(cpu, whole, i, passes)| format!("no. {i}: {cpu:.1}/{whole:.1} ms ({} passes)", passes.len())).collect();
    println!("  {}; CPU median {median:.2} ms", worst.join(", "));
    Ok(())
}

/// What this thread has computed so far, ms: what else runs on the machine counts less than in the time that passed.
fn computed() -> f32 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) };
    (t.tv_sec as f64 * 1e3 + t.tv_nsec as f64 / 1e6) as f32
}

fn main() -> Result<(), String> {
    let n: usize = std::env::args().nth(1).map_or(Ok(180), |s| s.parse().map_err(|_| "how many frames?"))?;
    if n == 0 {
        return Err("no frames".into());
    }
    let theme = Theme::default();
    for (i, px) in SCREENS.into_iter().enumerate() {
        let t = Instant::now();
        let mut o = Offscreen::new(px)?;
        let made = ms(t.elapsed());
        if i == 0 {
            let (renderer, version) = o.renderer.gl_name();
            println!("GPU      {renderer}\nGL       {version}\nmachine  {}\nformats  {}", std::env::consts::ARCH, o.renderer.formats());
            if !["FD", "Adreno"].iter().any(|s| renderer.contains(s)) {
                println!("         not the phone's GPU: these numbers say nothing about the phone");
            }
            if cfg!(debug_assertions) {
                println!("build    not optimized: the CPU's times are much too long");
            }
            println!("clocks   as the GPU's governor sets them under this load; they can differ from those in real use");
        }
        let t = Instant::now();
        o.renderer.warm_up(&theme, px)?;
        finish();
        let warm = ms(t.elapsed());
        let t = Instant::now();
        o.draw(&sample::home(&theme, px, 5, 0.0, "21:07"), &theme, 0.0)?;
        finish();
        let (first, late) = (ms(t.elapsed()), o.renderer.stats().programs);
        println!("\n{} x {}: context {made:.0} ms, warm-up with all shaders {warm:.0} ms, first frame {first:.1} ms, {late} shaders made in it", px.0, px.1);
        println!("{:<15}|{:^26}|{:^26}|{:>9}{:>7}{:>7}{:>9}{:>7}{:>7}", "", "GPU ms", "CPU ms", "computed", "", "", "shaders", "fits", "fits");
        let head = ["median", "95 %", "worst"].map(|h| format!("{h:>8}")).concat();
        println!("{:<15}|{head}  |{head}  |{:>9}{:>7}{:>7}{:>9}{:>7}{:>7}", "scene", "ms", "passes", "draws", "made", "60 Hz", "90 Hz");
        let mut clock = 10.0;
        let mut parts = vec![];
        for (name, film) in films() {
            // what appears at the start isn't what is measured
            for i in 0..60 {
                let now = clock + i as f64 / 30.0;
                o.draw(&film(&theme, px, 0, n, now), &theme, now)?;
            }
            clock += 3.0;
            let mut own = vec![];
            let (mut cpu, mut gpu, mut whole, mut passes, mut draws, mut late) = (vec![], vec![], vec![], 0, 0, 0);
            let mut sums: Vec<Sum> = vec![];
            // first as in real use, for the CPU's part; then with each pass timed by the GPU
            for timed in [false, true] {
                let can = o.renderer.time_passes(timed);
                for i in 0..n {
                    clock += 1.0 / HZ;
                    let scene = film(&theme, px, i, n, clock);
                    let (t, c) = (Instant::now(), computed());
                    o.draw(&scene, &theme, clock)?;
                    let s = o.renderer.stats();
                    if !timed {
                        cpu.push(ms(t.elapsed()));
                        own.push(computed() - c);
                        finish();
                        whole.push(ms(t.elapsed()));
                        (draws, late) = (draws + s.draws, late + s.programs);
                        continue;
                    }
                    passes = passes.max(s.passes.len());
                    for Pass { name, px, gpu_ms } in &s.passes {
                        let at = sums.iter().position(|p| p.name == *name).unwrap_or(sums.len());
                        if at == sums.len() {
                            sums.push(Sum { name, ms: 0.0, px: 0 });
                        }
                        sums[at].ms += gpu_ms.unwrap_or(0.0);
                        sums[at].px += px;
                    }
                    if can {
                        gpu.push(s.passes.iter().filter_map(|p| p.gpu_ms).sum());
                    }
                }
            }
            o.renderer.time_passes(false);
            // without the GPU's own clock: what the frame took until the GPU was done
            let (g, c) = (spread(if gpu.is_empty() { whole } else { gpu }), spread(cpu));
            let row = |v: [f32; 3]| v.map(|v| format!("{v:>8.2}")).concat();
            let fits = |hz: f32| if g[1] + c[1] < 1000.0 / hz * 0.85 { "yes" } else { "NO" };
            println!("{name:<15}|{}  |{}  |{:>9.3}{passes:>7}{:>7}{late:>9}{:>7}{:>7}", row(g), row(c), spread(own)[0], draws / n as u64, fits(60.0), fits(90.0));
            parts.push((name, sums));
        }
        println!("\nmean GPU ms of each pass a frame (million pixels of its target)");
        for (name, sums) in parts {
            let p: Vec<String> = sums.iter().map(|s| format!("{} {:.2} ({:.2})", s.name, s.ms / n as f32, s.px as f32 / n as f32 / 1e6)).collect();
            println!("{name:<15}{}", p.join(", "));
        }
    }
    println!("\na sheet's first opening after the start, 1080 x 2160: the slowest pictures, CPU and GPU until done");
    for _ in 0..3 {
        first_opening(&theme)?;
    }
    println!("\nfits: 95 % of the frames need less than 85 % of a refresh, GPU and CPU one after the other");
    Ok(())
}
