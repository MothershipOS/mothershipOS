//! Concept boards: how the full pages could look, drawn by the real renderer from invented values. Nothing here works.
//!
//! `concepts --out folder [--size 1080x2160] [--only hub]`

use std::path::Path;

use mship_home::icons;
use mship_home::model::{Model, Status};
use mship_home::ui::cards::{GAP, PAD, Row, Tail, Tile, calm, card, card_glass, choice, entry, graph, hair, heading, hero, para, rows, slider, switch, tile};
use mship_home::ui::field::Field;
use mship_home::ui::home::Home;
use mship_home::ui::kit::{Act, Cx, Out, Tone, button, round_button};
use mship_home::ui::layout::{Line, Metrics, height};
use mship_home::ui::{Screen, Wall};
use mship_liquid::geom::{Color, Rect, Vec2, rect, vec2};
use mship_liquid::offscreen::Offscreen;
use mship_liquid::scene::{Face, Ink, Item, Picture, Scene};
use mship_liquid::theme::Theme;

const SIDE: f32 = 16.0;

/// the title bar; where the content begins
fn head(cx: &Cx, out: &mut Out, title: &str, right: Option<&str>) -> Rect {
    let t = cx.theme;
    let y = cx.m.inset + 44.0;
    round_button(cx, out, rect(SIDE, y, 48.0, 48.0), "back", Act::Page("back"));
    let dot = t.text.title_dot * 0.72;
    let l = Line::new(&cx.m, title, Vec2::default(), Face::Bold, dot);
    out.line("title", "", &Line { pos: vec2(SIDE + 62.0, y + 24.0 - l.size.y / 2.0), ..l }, cx.ink(t.text.bright));
    if let Some(s) = right {
        round_button(cx, out, rect(cx.m.size.x - SIDE - 48.0, y, 48.0, 48.0), s, Act::Page("right"));
    }
    rect(SIDE, y + 48.0 + 18.0, cx.m.size.x - 2.0 * SIDE, 0.0)
}

fn act(s: &'static str) -> Act {
    Act::Page(s)
}

fn go<'a>(symbol: &'a str, title: &'a str, value: &'a str) -> Row<'a> {
    Row { symbol, title, tail: if value.is_empty() { Tail::Go } else { Tail::ValueGo(value) }, ..Row::default() }
}

/// A: everything in cards, a row each, its value at the end.
fn cards(cx: &Cx, out: &mut Out) {
    let mut at = head(cx, out, "Phone", None);
    at.y += rows(cx, out, at, "", &[("perf", go("performance", "Performance", "Balanced"))]);
    at.y += rows(cx, out, at, "Connections", &[("wifi", go("wifi-4", "Wi-Fi", "Birkenweg 7")), ("bt", go("bluetooth", "Bluetooth", "Headphones")), ("ssh", go("server", "SSH", "off"))]);
    at.y += rows(cx, out, at, "Device", &[("bat", go("battery", "Battery", "76 %")), ("disp", go("display", "Display", "60 %")), ("reg", go("globe", "Region & time", "Austria")), ("hw", go("hardware", "Hardware", ""))]);
    rows(cx, out, at, "", &[("check", go("check-up", "Self check", "all good")), ("term", go("terminal", "Terminal", "")), ("about", go("info", "About", "")), ("power", go("power", "Power", ""))]);
}

fn cards_wifi(cx: &Cx, out: &mut Out) {
    let mut at = head(cx, out, "Wi-Fi", Some("refresh"));
    let round = act("i");
    at.y += rows(cx, out, at, "", &[
        ("radio", Row { symbol: "wifi-4", title: "Wi-Fi", tail: Tail::Switch(1.0), ..Row::default() }),
        ("now", Row { symbol: "check", title: "Birkenweg 7", sub: "connected, 192.0.2.40, 5 GHz", tail: Tail::Round("unlink", &round), ..Row::default() }),
    ]);
    let n = |symbol, title, sub, tail| Row { symbol, title, sub, tail, calm: true, ..Row::default() };
    at.y += rows(cx, out, at, "Networks", &[
        ("a", n("wifi-4", "Nachbarhaus", "secured", Tail::Go)),
        ("b", n("wifi-3", "Cafe Linde", "open", Tail::Go)),
        ("c", n("wifi-3", "office-guest", "connecting", Tail::Busy)),
        ("d", n("wifi-2", "Garten 2.4", "secured", Tail::Go)),
        ("e", n("wifi-1", "printer-setup", "open, weak", Tail::Go)),
    ]);
    rows(cx, out, at, "Saved", &[("s1", n("key", "Grandma", "", Tail::Round("remove", &round))), ("s2", n("key", "Train", "", Tail::Round("remove", &round)))]);
}

/// B: the phone as a panel of tiles that are what they say: the battery's liquid stands at its charge.
fn hub(cx: &Cx, out: &mut Out) {
    let mut at = head(cx, out, "Phone", None);
    let (w, h) = ((at.w - 12.0) / 2.0, 118.0);
    let tiles = [
        Tile { symbol: "wifi-4", title: "Wi-Fi", value: "Birkenweg 7", level: None, lit: 1.0, act: act("w"), switch: Some((1.0, act("ws"))) },
        Tile { symbol: "bluetooth", title: "Bluetooth", value: "off", level: None, lit: 0.0, act: act("b"), switch: Some((0.0, act("bs"))) },
        Tile { symbol: "battery", title: "Battery", value: "76 %, 31 °C", level: Some(0.76), lit: 0.8, act: act("ba"), switch: None },
        Tile { symbol: "performance", title: "Performance", value: "Balanced, 31 °C", level: Some(0.22), lit: 0.6, act: act("p"), switch: None },
    ];
    for (i, x) in tiles.iter().enumerate() {
        tile(cx, out, rect(at.x + (w + 12.0) * (i % 2) as f32, at.y + (h + 12.0) * (i / 2) as f32, w, h), x);
    }
    at.y += 2.0 * (h + 12.0) + 2.0;
    at.y += card(cx, out, at, |out, at| {
        out.symbol("brightness", rect(at.x + 2.0, at.y + 17.0, 22.0, 22.0), cx.theme.text.bright, 1.0);
        slider(cx, out, rect(at.x + 40.0, at.y, at.w - 40.0, 56.0), 0.6, &act("br"));
        56.0
    }) + GAP;
    at.y += rows(cx, out, at, "", &[("disp", go("display", "Display", "off after 1 min")), ("hw", go("hardware", "Hardware", "PixelOS has 9")), ("ssh", go("server", "SSH", "off")), ("reg", go("globe", "Region & time", "Austria"))]);
    at.y += rows(cx, out, at, "", &[("check", go("check-up", "Self check", "all good")), ("about", go("info", "About", ""))]);
    button(cx, out, rect(at.x, at.y, w, 52.0), "terminal", "Terminal", Tone::Plain, act("t"));
    button(cx, out, rect(at.x + w + 12.0, at.y, w, 52.0), "power", "Power", Tone::Plain, act("o"));
}

fn hub_battery(cx: &Cx, out: &mut Out) {
    let t = cx.theme;
    let mut at = head(cx, out, "Battery", None);
    tile(cx, out, rect(at.x, at.y, at.w, 150.0), &Tile { symbol: "bolt", title: "", value: "", level: Some(0.48), lit: 1.0, act: act("n"), switch: None });
    hero(cx, out, rect(at.x + 20.0, at.y + 56.0, at.w - 40.0, 0.0), "level", "48 %", "charging with 7.4 W");
    at.y += 150.0 + GAP;
    at.y += heading(cx, out, at, "Stop charging at");
    choice(cx, out, rect(at.x, at.y, at.w, 48.0), &[("80 %", act("1")), ("90 %", act("2")), ("full", act("3"))], 0.0);
    at.y += 48.0 + 8.0;
    at.y += para(cx, out, rect(at.x + 6.0, at.y, at.w - 12.0, 0.0), "why", "A battery that is never quite full lives longer.", t.text.dim, 2) + GAP;
    at.y += heading(cx, out, at, "Now");
    let w = (at.w - 12.0) / 2.0;
    for (i, (s, a, b)) in [("charger", "Charger", "9.1 V, 1.9 A"), ("bolt", "Charging", "1.8 A"), ("temperature", "Temperature", "31 °C"), ("battery", "Cell", "4.02 V, good")].iter().enumerate() {
        let r = rect(at.x + (w + 12.0) * (i % 2) as f32, at.y + 104.0 * (i / 2) as f32, w, 92.0);
        tile(cx, out, r, &Tile { symbol: s, title: a, value: b, level: None, lit: 0.3, act: Act::Of("x", a.to_string()), switch: None });
    }
}

fn hub_performance(cx: &Cx, out: &mut Out) {
    let t = cx.theme;
    let mut at = head(cx, out, "Performance", None);
    choice(cx, out, rect(at.x, at.y, at.w, 48.0), &[("Cool", act("1")), ("Balanced", act("2")), ("Fast", act("3"))], 1.0);
    at.y += 48.0 + GAP;
    for (symbol, name, value, sub, seed) in [("cpu", "CPU", "34 %", "2 of 8 cores busy, 1.8 GHz", 1.3f32), ("memory", "Memory", "4.1 GB", "of 7.6 GB, 1.2 GB compressed", 0.4), ("gpu", "GPU", "12 %", "257 MHz", 2.1)] {
        at.y += card(cx, out, at, |out, at| {
            out.symbol(symbol, rect(at.x + 2.0, at.y + 14.0, 22.0, 22.0), t.text.normal, 1.0);
            let l = Line::new(&cx.m, name, vec2(at.x + 36.0, at.y + 16.0), Face::Bold, t.text.body_dot);
            out.line("n", name, &l, cx.ink(t.text.normal));
            let v = Line::new(&cx.m, value, Vec2::default(), Face::Bold, t.text.name_dot);
            out.line("v", name, &Line { pos: vec2(at.right() - v.size.x, at.y + 12.0), ..v }, cx.ink(t.text.bright));
            let level = |i: usize| (0.3 + 0.18 * (i as f32 * 0.31 * seed).sin() + 0.12 * (i as f32 * 0.9 + seed).sin()).clamp(0.03, 1.0);
            graph(cx, out, rect(at.x, at.y + 46.0, at.w, 46.0), (0..60).map(level), 60, t.text.normal);
            para(cx, out, rect(at.x, at.y + 100.0, at.w, 0.0), name, sub, t.text.dim, 1);
            118.0
        }) + GAP;
    }
    let v = |symbol, title, value| Row { symbol, title, tail: Tail::Value(value), ..Row::default() };
    rows(cx, out, at, "", &[("t", v("temperature", "Warmest", "41 °C")), ("p", v("bolt", "Uses", "1.9 W"))]);
}

fn picture(out: &mut Out, id: &str, r: Rect) {
    out.items.push(Item::Picture(Picture { image: icons::vm(id, None, None, None), rect: r, opacity: 1.0, saturation: 1.0, tint: None }));
}

fn store(cx: &Cx, out: &mut Out) {
    let t = cx.theme;
    let mut at = head(cx, out, "VM store", Some("refresh"));
    at.y += entry(cx, out, at, "search", &Field::new("", 40), "s", "search", false, act("s")) + GAP;
    // the one at work, with its liquid
    let big = rect(at.x, at.y, at.w, 104.0);
    tile(cx, out, big, &Tile { symbol: "", title: "", value: "", level: Some(0.62), lit: 1.0, act: act("n"), switch: None });
    picture(out, "terminal", rect(big.x + PAD, big.y + 20.0, 64.0, 64.0));
    out.line("n", "d", &Line::new(&cx.m, "Debian", vec2(big.x + 94.0, big.y + 26.0), Face::Bold, t.text.name_dot), cx.ink(t.text.bright));
    out.line("s", "d", &Line::new(&cx.m, "62 %, 430 of 700 MB", vec2(big.x + 94.0, big.y + 56.0), Face::Regular, t.text.body_dot), Ink { glow: 0.2, ..cx.ink(t.text.bright) });
    at.y += big.h + GAP;
    let item = |out: &mut Out, at: Rect, id: &str, name: &str, sub: &str, word: &str, last: bool| {
        picture(out, id, rect(at.x, at.y + 12.0, 52.0, 52.0));
        let bw = Line::new(&cx.m, word, Vec2::default(), Face::Bold, t.text.body_dot).size.x + 32.0;
        out.line("n", id, &Line::new(&cx.m, name, vec2(at.x + 66.0, at.y + 12.0), Face::Bold, t.text.body_dot), cx.ink(t.text.bright));
        para(cx, out, rect(at.x + 66.0, at.y + 32.0, at.w - 66.0 - bw - 10.0, 0.0), id, sub, t.text.dim, 2);
        button(cx, out, rect(at.right() - bw, at.y + 18.0, bw, 40.0), "", word, Tone::Main, Act::Of("i", id.into()));
        if !last {
            hair(cx, out, rect(at.x + 66.0, at.y + 76.0, at.w - 66.0, 0.0));
        }
        76.0
    };
    at.y += heading(cx, out, at, "Updates");
    at.y += card(cx, out, at, |out, at| item(out, at, "pixelos", "PixelOS", "17.2 to 17.3, 1.9 GB", "Update", true)) + GAP;
    at.y += heading(cx, out, at, "New");
    card(cx, out, at, |out, mut at| {
        let all = [("ubuntu", "Ubuntu Desktop", "The full desktop, touch ready. 2.4 GB"), ("sailfish", "Sailfish OS", "Swipe driven, runs Android apps. 1.1 GB"), ("rescue", "Rescue", "Tools to look at a broken disk. 300 MB")];
        for (i, (id, n, s)) in all.iter().enumerate() {
            at.y += item(out, at, id, n, s, "Install", i == all.len() - 1);
        }
        76.0 * all.len() as f32
    });
}

type Group = (&'static str, &'static str, f32, &'static str);

fn hardware(cx: &Cx, out: &mut Out) {
    let t = cx.theme;
    let mut at = head(cx, out, "PixelOS", None);
    at.y += card(cx, out, at, |out, at| {
        picture(out, "pixelos", rect(at.x, at.y + 12.0, 52.0, 52.0));
        out.line("n", "", &Line::new(&cx.m, "Is the phone", vec2(at.x + 66.0, at.y + 14.0), Face::Bold, t.text.name_dot), cx.ink(t.text.bright));
        para(cx, out, rect(at.x + 66.0, at.y + 42.0, at.w - 130.0, 0.0), "s", "it gets all the hardware", t.text.dim, 1);
        switch(cx, out, vec2(at.right() - 54.0, at.y + 22.0), 1.0, false);
        76.0
    }) + GAP;
    let all: [(&str, &[Group]); 4] = [
        ("Screen & buttons", &[("display", "Screen", 1.0, ""), ("buttons", "Buttons", 1.0, "")]),
        ("Sound", &[("speaker", "Speaker", 1.0, ""), ("earpiece", "Earpiece", 1.0, ""), ("headset", "Headset", 0.0, "Ubuntu"), ("mic", "Microphone", 1.0, "")]),
        ("Network", &[("wifi-4", "Wi-Fi 5 GHz", 1.0, ""), ("cellular", "Mobile", 1.0, ""), ("bluetooth", "Bluetooth", 0.0, "mothershipOS"), ("nfc", "NFC", 1.0, "")]),
        ("Camera & location", &[("camera", "Cameras", 1.0, ""), ("pin", "Location", 0.6, "waits for it")]),
    ];
    for (name, groups) in all {
        at.y += heading(cx, out, at, name);
        let w = (at.w - 12.0) / 2.0;
        for (i, (s, n, on, who)) in groups.iter().enumerate() {
            let r = rect(at.x + (w + 12.0) * (i % 2) as f32, at.y + 74.0 * (i / 2) as f32, w, 64.0);
            out.glass(r, 24.0, Color::hex(0), t.glass.off.mix(t.glass.on, *on), None);
            let ink = t.text.off.mix(t.text.bright, *on);
            out.symbol(s, rect(r.x + 14.0, r.center().y - 12.0, 24.0, 24.0), ink, 1.0);
            let l = Line::new(&cx.m, n, vec2(r.x + 48.0, 0.0), Face::Bold, t.text.body_dot);
            let y = r.center().y - if who.is_empty() { l.size.y / 2.0 } else { l.size.y };
            out.line("g", n, &Line { pos: vec2(l.pos.x, y), ..l }, if *on > 0.0 { cx.ink(ink) } else { calm(ink) });
            if !who.is_empty() {
                para(cx, out, rect(r.x + 48.0, r.center().y + 1.0, r.w - 56.0, 0.0), n, who, if *on > 0.0 { t.text.warn } else { t.text.off }, 1);
            }
        }
        at.y += 74.0 * groups.len().div_ceil(2) as f32 + 4.0;
    }
}

fn terminal(cx: &Cx, out: &mut Out) {
    let t = cx.theme;
    let at = head(cx, out, "Terminal", Some("plus"));
    let (row, low) = (52.0, cx.m.size.y - 290.0);
    let r = rect(8.0, at.y - 6.0, cx.m.size.x - 16.0, low - row - 4.0 - at.y);
    out.solid(r, 18.0, Color::hex(0x020604e8));
    let (g, d, b, y, m, w) = (t.text.bright, t.text.dim, Color::hex(0x6fc3ffff), t.text.warn, Color::hex(0xd79bffff), Color::hex(0xe4fff0ff));
    let text: &[&[(&str, Color)]] = &[
        &[("mship@phone", g), (":", d), ("~", b), ("$ ", d), ("mship vm list", w)],
        &[("pixelos    running   4.0 GB", d)],
        &[("sailfish   off", d)],
        &[("ubuntu     asleep    1.2 GB", d)],
        &[("mship@phone", g), (":", d), ("~", b), ("$ ", d), ("ls -l /var/log", w)],
        &[("-rw-r-----  18K ", d), ("boot.log", w)],
        &[("-rw-r-----  92K ", d), ("kern.log", w)],
        &[("drwxr-xr-x   4K ", d), ("journal", b)],
        &[("lrwxrwxrwx   12 ", d), ("last -> ", m), ("boot.log", w)],
        &[("mship@phone", g), (":", d), ("~", b), ("$ ", d), ("dmesg | tail -3", w)],
        &[("[  12.41] ", d), ("wlan: link becomes ready", w)],
        &[("[  14.02] ", d), ("usb: charger 9 V", w)],
        &[("[ 201.77] ", d), ("thermal: 41 C, fine", y)],
        &[("mship@phone", g), (":", d), ("~", b), ("$ ", d)],
    ];
    let (dot, step) = (1.1, height(&cx.m, Face::Small, 1.1) + 3.0);
    let cell = 6.0 * mship_liquid::font::dot_px(dot, cx.m.scale) / cx.m.scale;
    let mut pos = vec2(r.x + 12.0, r.y + 12.0);
    for (i, line) in text.iter().enumerate() {
        pos.x = r.x + 12.0;
        for (j, c) in line.iter().flat_map(|(s, color)| s.chars().map(move |c| (c, *color))).enumerate() {
            if c.0 != ' ' {
                out.line("t", &format!("{i}/{j}"), &Line::new(&cx.m, &c.0.to_string(), pos, Face::Small, dot), calm(c.1));
            }
            pos.x += cell;
        }
        pos.y += step;
    }
    out.solid(rect(pos.x, pos.y - step, cell, step - 2.0), 1.5, g);
    let ks = ["Esc", "Tab", "Ctrl", "Alt", "|", "/", "-", "~"];
    let wide = (cx.m.size.x - 16.0 - 5.0 * 7.0) / 8.0;
    for (i, k) in ks.iter().enumerate() {
        button(cx, out, rect(8.0 + (wide + 5.0) * i as f32, low - row, wide, 44.0), "", k, if i == 2 { Tone::Main } else { Tone::Plain }, Act::Of("k", k.to_string()));
    }
    // our own keyboard
    let lines = ["qwertyuiop", "asdfghjkl", "zxcvbnm"];
    let key = (cx.m.size.x - 12.0 - 9.0 * 5.0) / 10.0;
    for (i, l) in lines.iter().enumerate() {
        let n = l.chars().count() as f32;
        let x = (cx.m.size.x - n * key - (n - 1.0) * 5.0) / 2.0;
        for (j, c) in l.chars().enumerate() {
            let r = rect(x + j as f32 * (key + 5.0), low + 6.0 + i as f32 * 58.0, key, 50.0);
            out.glass(r, 13.0, Color::hex(0), card_glass(cx), None);
            let l = Line::new(&cx.m, &c.to_string(), Vec2::default(), Face::Regular, 1.45);
            out.line("key", &c.to_string(), &Line { pos: r.center() - l.size * 0.5, ..l }, Ink { glow: 0.15, ..cx.ink(t.text.bright) });
        }
    }
    let y = low + 6.0 + 3.0 * 58.0;
    let side = |out: &mut Out, x: f32, y: f32, w: f32, word: &str| button(cx, out, rect(x, y, w, 50.0), "", word, Tone::Plain, Act::Of("k", word.into()));
    side(out, 6.0, y, 74.0, "?123");
    out.glass(rect(86.0, y, cx.m.size.x - 172.0, 50.0), 25.0, Color::hex(0), card_glass(cx), None);
    para(cx, out, rect(168.0, y + 18.0, 100.0, 0.0), "space", "English", t.text.dim, 1);
    side(out, cx.m.size.x - 80.0, y, 74.0, "Enter");
}

type Board = (&'static str, fn(&Cx, &mut Out));
const BOARDS: &[Board] = &[
    ("settings-a-cards", cards),
    ("settings-a-cards-wifi", cards_wifi),
    ("settings-b-hub", hub),
    ("settings-b-hub-battery", hub_battery),
    ("settings-b-hub-performance", hub_performance),
    ("store", store),
    ("hardware", hardware),
    ("terminal", terminal),
];

fn main() -> Result<(), String> {
    let (mut folder, mut px, mut only) = (String::from("."), (1080, 2160), None);
    let mut it = std::env::args().skip(1);
    while let (Some(k), Some(v)) = (it.next(), it.next()) {
        match k.as_str() {
            "--out" => folder = v,
            "--size" => px = v.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))).ok_or("--size WxH")?,
            "--only" => only = Some(v),
            _ => return Err(format!("{k}: unknown")),
        }
    }
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let theme = Theme::default();
    let model = Model { connected: true, known: true, seen: true, status: Status { battery: Some(76), wifi: Some(4), clock24: true, ..Status::default() }, ..Model::default() };
    let (mut gpu, mut now) = (Offscreen::new(px)?, 1.0);
    for (name, draw) in BOARDS.iter().filter(|b| only.as_ref().is_none_or(|o| b.0.contains(o.as_str()))) {
        let cx = Cx { model: &model, theme: &theme, m: Metrics::new(Screen { px, top_inset_px: 0 }, &theme), now, dt: 0.0, presses: &[], touch: Default::default() };
        let mut out = Out::default();
        draw(&cx, &mut out);
        Home::default().status(&cx, &mut out, Wall { hour: 9, minute: 41, day: mship_home::model::Day { weekday: 6, day: 2, month: 1 }, left_s: 30.0 }, false);
        let scene = Scene { size: cx.m.size, parallax: 0.0, tilt: Vec2::default(), items: out.items };
        for _ in 0..180 {
            now += 1.0 / 60.0;
            if !gpu.draw(&scene, &theme, now)? {
                break;
            }
        }
        gpu.save(Path::new(&folder).join(format!("{name}.png")))?;
    }
    Ok(())
}
