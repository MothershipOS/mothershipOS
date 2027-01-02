//! Made-up screens, close to the real ones, for the warm-up, the bench, pictures and tests. The real ones are mship-home's.

use std::sync::Arc;

use crate::font;
use crate::geom::{Color, Rect, Vec2, rect, vec2};
use crate::scene::{Cell, Cells, Cursor, CursorShape, Face, Fill, Glass, Graph, Grid, Image, Ink, Item, Layer, Material, Picture, Scene, Shape, Solid, Text, id};
use crate::theme::Theme;

/// A VM's state as far as it shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Look {
    On,
    Asleep,
    Off,
    Failed,
    /// starting: how full, the waves' phase
    Starts(f32, f32),
}

pub const LOOKS: [(&str, &str, Look); 8] = [
    ("PixelOS 17", "running", Look::On),
    ("Ubuntu 26.04", "starting", Look::Starts(0.55, 1.0)),
    ("Sailfish", "off", Look::Off),
    ("Work phone", "asleep", Look::Asleep),
    ("Banking", "didn't start", Look::Failed),
    ("Test", "off", Look::Off),
    ("Debian", "running", Look::On),
    ("Games", "off", Look::Off),
];

const ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 96 96"><defs><linearGradient id="g" x1="0" y1="0" x2="0.4" y2="1"><stop offset="0" stop-color="#8dffb8"/><stop offset="1" stop-color="#0b7a4a"/></linearGradient></defs><circle cx="48" cy="48" r="46" fill="url(#g)"/><path d="M26 34 L44 48 L26 62 M50 64 H72" fill="none" stroke="#04140c" stroke-width="7" stroke-linecap="round" stroke-linejoin="round"/></svg>"##;
const PLAY: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M8 5.2v13.6a1 1 0 0 0 1.5.86l11-6.8a1 1 0 0 0 0-1.72l-11-6.8A1 1 0 0 0 8 5.2z"/></svg>"#;
const PLUS: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M12 4.5v15M4.5 12h15" stroke="white" stroke-width="2.4" stroke-linecap="round"/></svg>"#;
const PEN: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M5 19l1-4L16 5l3 3L9 18z" fill="none" stroke="white" stroke-width="2" stroke-linejoin="round"/></svg>"#;

pub fn image(key: &str, svg: &str) -> Image {
    Image { key: key.into(), data: Arc::from(svg.as_bytes()) }
}

fn round(center: Vec2, d: f32, m: Material) -> Item {
    Item::Glass(Glass { shapes: vec![Shape { rect: Rect::round(center, d), radius: d / 2.0, tint: Color::hex(0) }], melt: 0.0, material: m, press: None, fill: None })
}

fn symbol(key: &str, svg: &str, center: Vec2, d: f32, color: Color) -> Item {
    Item::Picture(Picture { image: image(key, svg), rect: Rect::round(center, d), opacity: 1.0, saturation: 1.0, tint: Some(color) })
}

pub fn text(name: &[&str], s: &str, pos: Vec2, face: Face, dot: f32, color: Color, theme: &Theme) -> Item {
    Item::Text(Text { id: id(name), text: s.into(), pos, face, dot, ink: Ink { color, glow: theme.text.glow, wet: 1.0 } })
}

/// A VM's pill, its top at `y`.
pub fn pill(theme: &Theme, n: usize, y: f32, out: &mut Vec<Item>) {
    let (l, g, t) = (&theme.layout, &theme.glass, &theme.text);
    let (name, state, look) = LOOKS[n % LOOKS.len()];
    let key = n.to_string();
    let (material, color, off) = match look {
        Look::On => (g.on, t.bright, false),
        Look::Starts(..) => (g.asleep.mix(g.on, 0.5), t.normal, false),
        Look::Asleep => (g.asleep, t.normal, false),
        Look::Failed => (g.failed, t.error, false),
        Look::Off => (g.off, t.off, true),
    };
    let r = rect(l.margin, y, l.width_dp - 2.0 * l.margin, l.pill_height);
    let fill = if let Look::Starts(level, phase) = look {
        Some(Fill { level, color: Color::hex(0x24c878c0), phase, wave: theme.motion.wave_height })
    } else {
        None
    };
    out.push(Item::Glass(Glass { shapes: vec![Shape { rect: r, radius: l.pill_radius, tint: Color::hex(0) }], melt: 0.0, material, press: None, fill }));
    let inset = (l.pill_height - l.icon_size) / 2.0;
    let (saturation, opacity) = match look {
        Look::Off => (theme.icon.off_saturation, theme.icon.off_opacity),
        Look::Asleep => (theme.icon.asleep_saturation, theme.icon.asleep_opacity),
        _ => (1.0, 1.0),
    };
    out.push(Item::Picture(Picture { image: image("sample:icon", ICON), rect: rect(r.x + inset, y + inset, l.icon_size, l.icon_size), opacity, saturation, tint: None }));
    let x = r.x + inset + l.icon_size + 14.0;
    let mut line = |part: &str, s: &str, dy: f32, face, dot, color| {
        let ink = Ink { color, glow: if off { 0.0 } else { t.glow }, wet: if off { 0.0 } else { 1.0 } };
        out.push(Item::Text(Text { id: id(&["pill", &key, part]), text: s.into(), pos: vec2(x, y + dy), face, dot, ink }));
    };
    line("name", name, 30.0, Face::Bold, t.name_dot, color);
    line("state", state, 64.0, Face::Small, t.small_dot, if off { t.off } else { t.dim });
    let launch = vec2(r.right() - inset - l.launch_size / 2.0 + 4.0, y + l.pill_height / 2.0);
    let sign = if off { theme.icon.symbol_off } else { theme.icon.symbol_on };
    out.push(round(launch, l.launch_size, if off { g.off } else { g.button }));
    out.push(symbol("sample:play", PLAY, launch, l.launch_size * 0.42, sign));
    let edit = vec2(x + 128.0, y + 78.0);
    out.push(round(edit, l.edit_size, if off { g.off } else { g.button }));
    out.push(symbol("sample:pen", PEN, edit, l.edit_size * 0.5, sign));
}

/// The home screen with `pills` VMs, its list moved up by `scroll` dp.
pub fn home(theme: &Theme, px: (u32, u32), pills: usize, scroll: f32, clock: &str) -> Scene {
    let (l, t) = (&theme.layout, &theme.text);
    let size = vec2(l.width_dp, l.width_dp * px.1 as f32 / px.0.max(1) as f32);
    let scale = px.0 as f32 / l.width_dp;
    let mut items = vec![];
    let (top, bottom) = (l.status_height + 70.0, size.y - 110.0);
    items.push(Item::Push(Layer { clip: Some(rect(0.0, top, size.x, size.y - top)), feather: 18.0, offset: vec2(0.0, -scroll), ..Default::default() }));
    (0..pills).for_each(|n| pill(theme, n, top + 18.0 + n as f32 * (l.pill_height + l.pill_gap), &mut items));
    items.push(Item::Pop);
    items.push(text(&["title"], "mothership", vec2(l.margin + 6.0, l.status_height + 18.0), Face::Regular, t.title_dot, t.bright, theme));
    let w = font::measure(clock, Face::Regular, t.small_dot, scale).x;
    items.push(text(&["clock"], clock, vec2(size.x - l.margin - 46.0 - w, 9.0), Face::Regular, t.small_dot, t.bright, theme));
    items.push(text(&["battery"], "87%", vec2(size.x - l.margin - 30.0, 9.0), Face::Regular, t.small_dot, t.normal, theme));
    let y = bottom + 52.0;
    for (x, key, svg) in [(l.margin + l.round_button / 2.0, "sample:pen", PEN), (size.x - l.margin - l.round_button / 2.0, "sample:plus", PLUS)] {
        items.push(round(vec2(x, y), l.round_button, theme.glass.button));
        items.push(symbol(key, svg, vec2(x, y), l.round_button * 0.42, theme.icon.symbol_on));
    }
    Scene { size, parallax: -scroll * theme.background.parallax, tilt: vec2(0.0, 0.0), items }
}

/// A sheet over `scene`, `open`: how much of it has come up from below (0..1).
pub fn sheet(theme: &Theme, mut scene: Scene, open: f32) -> Scene {
    let (l, t) = (&theme.layout, &theme.text);
    let size = scene.size;
    scene.items.push(Item::Backdrop { blur: open, dim: Color::hex(0x02080566).alpha(open) });
    let r = rect(l.margin, size.y * 0.5 - l.margin, size.x - 2.0 * l.margin, size.y * 0.5);
    scene.items.push(Item::Push(Layer { offset: vec2(0.0, (1.0 - open) * (size.y - r.y + 20.0)), ..Default::default() }));
    scene.items.push(Item::Glass(Glass { shapes: vec![Shape { rect: r, radius: l.sheet_radius, tint: Color::hex(0) }], melt: 0.0, material: theme.glass.sheet, press: None, fill: None }));
    scene.items.push(text(&["sheet", "title"], "Remove Ubuntu?", vec2(r.x + 26.0, r.y + 26.0), Face::Bold, 1.8, t.bright, theme));
    for (i, line) in ["Its apps and files are deleted.", "This can't be taken back.", "Memory 4.0 GB   Disk 21 GB"].iter().enumerate() {
        scene.items.push(text(&["sheet", line], line, vec2(r.x + 26.0, r.y + 76.0 + i as f32 * 20.0), Face::Small, t.body_dot, t.normal, theme));
    }
    scene.items.push(Item::Solid(Solid { rect: rect(r.x + 26.0, r.y + 148.0, r.w - 52.0, 1.0), radius: 0.5, color: t.dim.alpha(0.4) }));
    // two buttons, close enough to flow together
    let b = |x: f32, w: f32, tint: u32| Shape { rect: rect(x, r.bottom() - 86.0, w, 56.0), radius: 28.0, tint: Color::hex(tint) };
    let w = (r.w - 52.0 - 10.0) / 2.0;
    scene.items.push(Item::Glass(Glass {
        shapes: vec![b(r.x + 26.0, w, 0), b(r.x + 36.0 + w, w, 0x8a2a2066)],
        melt: 14.0,
        material: theme.glass.button,
        press: Some((vec2(r.x + 26.0 + w * 0.6, r.bottom() - 60.0), 0.8)),
        fill: None,
    }));
    scene.items.push(text(&["sheet", "no"], "Cancel", vec2(r.x + 62.0, r.bottom() - 68.0), Face::Regular, t.body_dot * 1.2, t.bright, theme));
    scene.items.push(text(&["sheet", "yes"], "Remove", vec2(r.x + 72.0 + w, r.bottom() - 68.0), Face::Regular, t.body_dot * 1.2, t.error, theme));
    scene.items.push(Item::Pop);
    scene
}

/// A terminal full of text, another one for each `n`.
pub fn terminal(theme: &Theme, px: (u32, u32), n: usize) -> Scene {
    let (l, t) = (&theme.layout, &theme.terminal);
    let size = vec2(l.width_dp, l.width_dp * px.1 as f32 / px.0.max(1) as f32);
    let scale = px.0 as f32 / l.width_dp;
    let colors = t.sixteen().map(Color::rgba);
    let (w, h) = font::cell(Face::Small);
    let dot = font::dot_px(t.line / h as f32, scale);
    let (cols, rows) = (px.0 as usize / (w as usize * dot as usize), px.1 as usize / (h as usize * dot as usize));
    let cells = (0..cols * rows).map(|i| {
        let k = i.wrapping_mul(7).wrapping_add(n * 13) ^ (i / cols);
        let flags = [0, 0, 0, Cell::BOLD, Cell::UNDERLINE, 0, Cell::STRIKE, 0][k / 9 % 8];
        Cell { c: char::from(b'!' + (k % 94) as u8), fg: colors[1 + k / 5 % 15], bg: if k / 11 % 9 == 0 { colors[0] } else { 0 }, flags }
    });
    let cells = Arc::new(Cells { cols, cells: cells.collect() });
    let cursor = Some(Cursor { col: n % cols.max(1), row: rows / 2, wide: false, shape: CursorShape::Block, color: t.cursor, ink: t.background });
    let back = Item::Solid(Solid { rect: rect(0.0, 0.0, size.x, size.y), radius: 0.0, color: t.background });
    let grid = Item::Grid(Grid { pos: vec2(0.0, 0.0), face: Face::Small, dot: dot / scale, cells, cursor });
    Scene { size, parallax: 0.0, tilt: vec2(0.0, 0.0), items: vec![back, grid] }
}

/// A page of cards, each with a curve that glides: `time` in seconds, 30 values in each, the last 10 s seen.
pub fn graphs(theme: &Theme, px: (u32, u32), cards: usize, time: f32) -> Scene {
    let (l, t) = (&theme.layout, &theme.text);
    let size = vec2(l.width_dp, l.width_dp * px.1 as f32 / px.0.max(1) as f32);
    let (hz, room) = (30.0, 300.0);
    let (mut items, mut live) = (vec![], vec![Item::Still]);
    let newest = (time * hz).floor();
    for n in 0..cards {
        let r = rect(l.margin, 90.0 + n as f32 * 150.0, size.x - 2.0 * l.margin, 136.0);
        items.push(Item::Glass(Glass { shapes: vec![Shape { rect: r, radius: 26.0, tint: Color::hex(0) }], melt: 0.0, material: theme.glass.asleep, press: None, fill: None }));
        items.push(text(&["graphs", &n.to_string()], LOOKS[n % LOOKS.len()].0, vec2(r.x + 20.0, r.y + 14.0), Face::Bold, t.body_dot, t.normal, theme));
        let value = |i: f32| {
            let s = (newest - room - 1.0 + i) / hz + n as f32;
            0.45 + 0.25 * (s * 1.7).sin() + 0.12 * (s * 5.3).sin() + 0.1 * (s * 23.0).sin() * (s * 0.9).sin().max(0.0)
        };
        let values = Arc::new((0..room as usize + 2).map(|i| if n == 2 && i % 90 < 8 { f32::NAN } else { value(i as f32) }).collect());
        live.push(Item::Graph(Graph { rect: rect(r.x + 20.0, r.y + 46.0, r.w - 40.0, 64.0), values, room, shift: time * hz - newest - 1.0, color: t.normal, line: 1.6 }));
        let shown = format!("{} %", (value(room / 4.0).clamp(0.0, 1.0) * 100.0) as u32);
        live.push(text(&["graphs", "value", &n.to_string()], &shown, vec2(r.right() - 70.0, r.y + 14.0), Face::Bold, t.body_dot, t.bright, theme));
    }
    items.append(&mut live);
    Scene { size, parallax: 0.0, tilt: vec2(0.0, 0.0), items }
}

/// One of each thing the renderer can draw.
pub fn every_kind(theme: &Theme, px: (u32, u32)) -> Scene {
    let mut s = home(theme, px, 5, 10.0, "12:34");
    let m = theme.glass.button;
    for n in [2, 4, 8] {
        let shapes = (0..n).map(|i| Shape { rect: rect(20.0 + i as f32 * 30.0, 40.0 + n as f32 * 9.0, 28.0, 28.0), radius: 10.0, tint: Color::hex(0xff000020) }).collect();
        s.items.insert(0, Item::Glass(Glass { shapes, melt: 10.0, material: m, press: None, fill: None }));
    }
    s.items.push(Item::Solid(Solid { rect: rect(20.0, 20.0, 40.0, 10.0), radius: 5.0, color: m.tint }));
    s.items.extend(terminal(theme, px, 0).items.pop());
    s.items.extend(graphs(theme, px, 1, 1.0).items.into_iter().filter(|i| matches!(i, Item::Still | Item::Graph(_))));
    sheet(theme, s, 0.5)
}
