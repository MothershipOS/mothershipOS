//! Pictures of made-up screens: `cargo run -p mship-liquid --example gallery -- <folder> [theme.toml]`

use mship_liquid::geom::vec2;
use mship_liquid::offscreen::Offscreen;
use mship_liquid::sample;
use mship_liquid::scene::{Face, Scene};
use mship_liquid::theme::Theme;

fn main() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let folder = args.next().ok_or("which folder?")?;
    let theme = match args.next() {
        Some(p) => Theme::parse(&std::fs::read_to_string(&p).map_err(|e| format!("{p}: {e}"))?)?.0,
        None => Theme::default(),
    };
    let px = (1080, 2160);
    let mut o = Offscreen::new(px)?;
    println!("{} ({})", o.renderer.gl_name().0, o.renderer.gl_name().1);
    let mut t = 0.0;
    let mut settle = |o: &mut Offscreen, s: &Scene| -> Result<(), String> {
        t += 5.0;
        (0..40).try_for_each(|i| o.draw(s, &theme, t + i as f64 * 0.05).map(|_| ()))?;
        t += 5.0;
        Ok(())
    };
    let home = sample::home(&theme, px, 5, 0.0, "21:07");
    settle(&mut o, &home)?;
    o.save(format!("{folder}/home.png"))?;
    settle(&mut o, &sample::sheet(&theme, home.clone(), 1.0))?;
    o.save(format!("{folder}/sheet.png"))?;

    // all sizes and faces
    let x = &theme.text;
    let mut s = Scene { size: home.size, ..Default::default() };
    let words = "Settings 0689 aeg@%&$ gjpqy Wlan";
    for (i, (face, dot, c)) in [
        (Face::Small, 1.1, x.normal),
        (Face::Regular, 1.1, x.normal),
        (Face::Bold, 1.1, x.bright),
        (Face::Small, 1.45, x.normal),
        (Face::Regular, 1.45, x.bright),
        (Face::Bold, 1.45, x.bright),
        (Face::Regular, 2.0, x.bright),
        (Face::Bold, 2.0, x.warn),
        (Face::Regular, 3.0, x.bright),
        (Face::Bold, 3.0, x.bright),
        (Face::Bold, 5.0, x.bright),
    ]
    .into_iter()
    .enumerate()
    {
        s.items.push(sample::text(&["t", &i.to_string()], words, vec2(16.0, 40.0 + (i * i) as f32 * 5.0 + i as f32 * 12.0), face, dot, c, &theme));
    }
    settle(&mut o, &s)?;
    o.save(format!("{folder}/text.png"))?;

    // curves, as they stand after 20 s
    let curves = sample::series(4, 0.0);
    sample::measure(&curves, 20.0);
    o.draw(&sample::graphs(&theme, px, &curves, 20.0), &theme, 20.0)?;
    o.save(format!("{folder}/graphs.png"))?;

    // words on their way to others, frame by frame (60 a second)
    let words = |step: usize| {
        let mut s = Scene { size: home.size, ..Default::default() };
        let all = [
            (["09:59", "10:00", "10:01"], 8.0, Face::Regular, x.body_dot, x.bright),
            (["off", "starting\u{2026}", "running"], 26.0, Face::Small, x.state_dot, x.dim),
            (["Ubuntu 26.04", "Work laptop", "Work"], 48.0, Face::Bold, x.name_dot, x.bright),
            (["mothership", "settings", "store"], 76.0, Face::Regular, x.title_dot, x.bright),
        ];
        for (i, (w, y, face, dot, c)) in all.into_iter().enumerate() {
            s.items.push(sample::text(&["w", &i.to_string()], w[step], vec2(16.0, y), face, dot, c, &theme));
        }
        s
    };
    settle(&mut o, &words(0))?;
    let (wide, high) = (540, 360);
    for step in [1, 2] {
        let frames = 16;
        let mut film = vec![0u8; wide * 4 * high * frames / 4 * 4];
        for i in 0..frames {
            o.draw(&words(step), &theme, 1000.0 * step as f64 + i as f64 / 60.0 * (theme.liquid.flow_time as f64 * 60.0 / 15.0))?;
            let p = o.pixels();
            for y in 0..high {
                let to = ((i / 4 * high + y) * 4 + i % 4) * wide * 4;
                film[to..to + wide * 4].copy_from_slice(&p[y * px.0 as usize * 4..][..wide * 4]);
            }
        }
        let png = mship_liquid::offscreen::png((wide as u32 * 4, (high * frames / 4) as u32), &film)?;
        std::fs::write(format!("{folder}/flow{step}.png"), png).map_err(|e| e.to_string())?;
    }
    Ok(())
}
