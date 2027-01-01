//! Pictures of made-up screens: `cargo run -p mship-liquid --example gallery -- <folder> [theme.toml]`

use mship_liquid::geom::{Color, vec2};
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

    // a word on its way to another
    let word = |w: &str| {
        let mut s = Scene { size: home.size, ..Default::default() };
        s.items.push(sample::text(&["w"], w, vec2(20.0, 60.0), Face::Bold, 3.0, x.bright, &theme));
        s.items.push(sample::text(&["v"], w, vec2(20.0, 130.0), Face::Bold, 1.45, x.bright, &theme));
        s
    };
    settle(&mut o, &word("starting"))?;
    let (wide, high) = (px.0 as usize, 500usize);
    let mut film = vec![];
    for i in 0..8 {
        o.draw(&word("running"), &theme, 1000.0 + i as f64 * theme.liquid.flow_time as f64 / 7.0)?;
        film.extend_from_slice(&o.pixels()[wide * 4 * 120..wide * 4 * (120 + high)]);
    }
    let png = mship_liquid::offscreen::png((px.0, (high * 8) as u32), &film)?;
    std::fs::write(format!("{folder}/flow.png"), png).map_err(|e| e.to_string())?;
    let _ = Color::hex(0);
    Ok(())
}
