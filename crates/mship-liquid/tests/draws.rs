//! What the renderer draws, looked at pixel by pixel. Needs a GPU (or MSHIP_SOFTWARE_GL=1); without one each test says so and passes.

use std::sync::Arc;

use mship_liquid::font;
use mship_liquid::geom::{Color, Rect, Vec2, rect, vec2};
use mship_liquid::offscreen::Offscreen;
use mship_liquid::render::Again;
use mship_liquid::sample::{self, Look};
use mship_liquid::scene::{Cell, Cells, Cursor, CursorShape, Face, Fill, Glass, Graph, Grid, Ink, Item, Layer, Picture, Scene, Shape, Solid, Text};
use mship_liquid::series::Series;
use mship_liquid::theme::Theme;

const PX: (u32, u32) = (786, 800);
/// two px a dp
const SIZE: Vec2 = vec2(393.0, 400.0);

fn gpu(px: (u32, u32)) -> Option<Offscreen> {
    Offscreen::new(px)
        .map_err(|e| {
            assert!(!e.starts_with("shader"), "{e}");
            println!("skipped: {e}")
        })
        .ok()
}

fn scene(items: Vec<Item>) -> Scene {
    Scene { size: SIZE, items, ..Default::default() }
}

/// The scene once all its text rests.
fn rest(o: &mut Offscreen, s: &Scene, t: &Theme, now: &mut f64) -> Vec<u8> {
    for _ in 0..200 {
        *now += 0.1;
        if !o.draw(s, t, *now).unwrap() {
            return o.pixels();
        }
    }
    panic!("the text never rests");
}

fn at(v: &[u8], x: f32, y: f32) -> [i32; 3] {
    let i = ((y * 2.0) as usize * PX.0 as usize + (x * 2.0) as usize) * 4;
    [v[i] as i32, v[i + 1] as i32, v[i + 2] as i32]
}

/// how many pixels in `r` (dp) differ by more than `by`
fn differ(a: &[u8], b: &[u8], r: Rect, by: i32) -> usize {
    let mut n = 0;
    for y in 0..(r.h * 2.0) as usize {
        for x in 0..(r.w * 2.0) as usize {
            let (x, y) = (r.x + x as f32 / 2.0, r.y + y as f32 / 2.0);
            let (p, q) = (at(a, x, y), at(b, x, y));
            n += (0..3).any(|i| (p[i] - q[i]).abs() > by) as usize;
        }
    }
    n
}

fn glass(theme: &Theme, r: Rect) -> Glass {
    Glass { shapes: vec![Shape { rect: r, radius: 20.0, tint: Color::hex(0) }], melt: 0.0, material: theme.glass.on, press: None, fill: None }
}

fn word(text: &str, dot: f32, face: Face) -> Text {
    Text { id: 7, text: text.into(), pos: vec2(30.0, 60.0), face, dot, ink: Ink { color: Color::hex(0x7dffb0ff), glow: 0.5, wet: 1.0 } }
}

#[test]
fn every_item_is_seen_where_it_should_be_and_nowhere_else() {
    let Some(mut o) = gpu(PX) else { return };
    let t = Theme::default();
    let mut now = 0.0;
    let empty = rest(&mut o, &scene(vec![]), &t, &mut now);
    assert!(empty.chunks(4).any(|p| p[1] > 20), "no background");
    let r = rect(100.0, 100.0, 120.0, 60.0);
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 2 1"><rect width="2" height="1" fill="white"/></svg>"#;
    let picture = Picture { image: sample::image("test", svg), rect: r, opacity: 1.0, saturation: 1.0, tint: Some(Color::hex(0xff0000ff)) };
    let items = [
        Item::Glass(glass(&t, r)),
        Item::Solid(Solid { rect: r, radius: 4.0, color: Color::hex(0x2040ffff) }),
        Item::Picture(picture),
        Item::Text(Text { pos: vec2(100.0, 100.0), ..word("MMMM", 2.5, Face::Bold) }),
    ];
    for i in items {
        let v = rest(&mut o, &scene(vec![i.clone()]), &t, &mut now);
        assert!(differ(&v, &empty, r, 24) > 200, "nothing of {i:?}");
        assert_eq!(differ(&v, &empty, rect(0.0, 250.0, 390.0, 140.0), 2), 0, "{i:?} far from its place");
        // the layers: moved, clipped away, faded out
        let moved = Layer { offset: vec2(0.0, 200.0), ..Default::default() };
        let v = rest(&mut o, &scene(vec![Item::Push(moved), i.clone(), Item::Pop]), &t, &mut now);
        assert!(differ(&v, &empty, r.moved(vec2(0.0, 200.0)), 24) > 200 && differ(&v, &empty, rect(0.0, 0.0, 390.0, 200.0), 2) == 0, "{i:?} not moved");
        for gone in [Layer { clip: Some(rect(0.0, 0.0, 393.0, 50.0)), ..Default::default() }, Layer { opacity: 0.0, ..Default::default() }] {
            let v = rest(&mut o, &scene(vec![Item::Push(gone), i.clone(), Item::Pop]), &t, &mut now);
            assert_eq!(differ(&v, &empty, rect(0.0, 0.0, 390.0, 390.0), 0), 0, "{i:?} seen in {gone:?}");
        }
    }
}

#[test]
fn a_feathered_clip_fades_its_edge() {
    let Some(mut o) = gpu(PX) else { return };
    let t = Theme::default();
    let layer = Layer { clip: Some(rect(0.0, 100.0, 393.0, 200.0)), feather: 40.0, ..Default::default() };
    let s = scene(vec![Item::Push(layer), Item::Solid(Solid { rect: rect(0.0, 0.0, 393.0, 400.0), radius: 0.0, color: Color::hex(0xffffffff) }), Item::Pop]);
    let v = rest(&mut o, &s, &t, &mut 0.0);
    let column: Vec<i32> = [99.0, 102.0, 120.0, 139.0, 200.0, 261.0, 280.0, 298.0, 301.0].map(|y| at(&v, 200.0, y)[0]).into();
    assert!(column[..5].is_sorted() && column[4..].iter().rev().is_sorted() && column[4] == 255 && column[1] < 40 && (100..160).contains(&column[2]), "{column:?}");
}

#[test]
fn a_vm_that_is_off_is_grey() {
    let Some(mut o) = gpu(PX) else { return };
    let mut t = Theme::default();
    // the signs of what can be done with it keep their green
    t.icon.symbol_off = Color::hex(0x9a9a9aff);
    let n = sample::LOOKS.iter().position(|l| l.2 == Look::Off).unwrap();
    let mut items = vec![];
    sample::pill(&t, n, 100.0, &mut items);
    let v = rest(&mut o, &scene(items), &t, &mut 0.0);
    for y in (110..200).step_by(3) {
        for x in (80..310).step_by(3) {
            let p = at(&v, x as f32, y as f32);
            assert!(p.iter().max().unwrap() - p.iter().min().unwrap() < 20, "{x} {y} {p:?}");
        }
    }
}

#[test]
fn a_scene_that_rests_asks_for_no_frame_and_is_the_same_again() {
    let Some(mut o) = gpu(PX) else { return };
    let t = Theme::default();
    let mut now = 0.0;
    let home = sample::home(&t, PX, 3, 0.0, "21:07");
    for s in [home.clone(), sample::sheet(&t, home, 1.0)] {
        o.draw(&s, &t, now).unwrap();
        // a picture in two sizes needs another frame, text never
        assert!(o.renderer.stats().again.iter().all(|a| matches!(a, Again::Scaled(_))), "new text isn't there at once");
        let a = rest(&mut o, &s, &t, &mut now);
        now += 7.0;
        assert!(!o.draw(&s, &t, now).unwrap());
        assert!(a == o.pixels(), "the second picture differs");
        let passes = &o.renderer.stats().passes;
        assert!(passes.len() == 1 && passes[0].name == "screen", "{passes:?}");
    }
}

#[test]
fn letters_keep_their_holes_and_their_strokes() {
    let Some(mut o) = gpu(PX) else { return };
    let t = Theme::default();
    let mut now = 0.0;
    let empty = rest(&mut o, &scene(vec![]), &t, &mut now);
    for face in [Face::Small, Face::Regular, Face::Bold] {
        for dot in [1.5, 4.0] {
            for c in ['e', 'a', '8', 'o', 'B', 'g'] {
                let mut w = word(&c.to_string(), dot, face);
                w.ink.glow = 0.0;
                let v = rest(&mut o, &scene(vec![Item::Text(w.clone())]), &t, &mut now);
                let g = mship_liquid::font::glyph(face, c);
                let left = mship_liquid::font::place(&c.to_string(), face).0[0].1;
                let light = |x: i32, y: i32| {
                    let p = vec2(w.pos.x + ((left + x) as f32 + 0.5) * dot, w.pos.y + (y as f32 + 0.5) * dot);
                    at(&v, p.x, p.y)[1] - at(&empty, p.x, p.y)[1]
                };
                let on = |x: i32, y: i32| x >= 0 && y >= 0 && g.on(x as u32, y as u32);
                for y in 0..g.h as i32 {
                    for x in 0..g.w as i32 {
                        if on(x, y) {
                            assert!(light(x, y) > 60, "{face:?} {c} at {dot}: the stroke is broken at {x} {y}");
                        } else if (-1..=1).all(|d| !on(x + d, y)) && [-1, 1].iter().all(|d| !on(x, y + d)) {
                            assert!(light(x, y) < 40, "{face:?} {c} at {dot}: closed at {x} {y}");
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn a_changed_text_ends_like_a_new_one() {
    let t = Theme::default();
    for (a, b) in [("09:59", "10:00"), ("off", "starting\u{2026}"), ("PixelOS 17", "Work"), ("", "x"), ("x", "")] {
        let (Some(mut o), Some(mut p)) = (gpu(PX), gpu(PX)) else { return };
        let mut now = 0.0;
        let [sa, sb] = [a, b].map(|w| scene(vec![Item::Text(word(w, 2.5, Face::Bold))]));
        rest(&mut o, &sa, &t, &mut now);
        // changed back and again on the way
        now += 0.1;
        assert!(o.draw(&sb, &t, now).unwrap() || a.is_empty() || b.is_empty(), "{a} -> {b} doesn't flow");
        for s in [&sa, &sb] {
            now += 0.1;
            o.draw(s, &t, now).unwrap();
        }
        let changed = rest(&mut o, &sb, &t, &mut now);
        let new = rest(&mut p, &sb, &t, &mut 0.0);
        assert_eq!(differ(&changed, &new, rect(0.0, 0.0, 393.0, 400.0), 2), 0, "{a} -> {b}");
    }
}

#[test]
fn a_page_below_a_sheet_follows_what_happens_on_it() {
    let Some(mut o) = gpu(PX) else { return };
    let t = Theme::default();
    let mut now = 0.0;
    let sheet = |c: u32| {
        let below = Item::Solid(Solid { rect: rect(40.0, 40.0, 300.0, 300.0), radius: 0.0, color: Color::hex(c) });
        let over = Item::Glass(glass(&t, rect(100.0, 100.0, 180.0, 180.0)));
        scene(vec![below, Item::Backdrop { blur: 1.0, dim: Color::hex(0) }, over])
    };
    let red = rest(&mut o, &sheet(0xff0000ff), &t, &mut now);
    let blue = rest(&mut o, &sheet(0x0000ffff), &t, &mut now);
    for (x, y) in [(190.0, 190.0), (60.0, 190.0)] {
        let (r, b) = (at(&red, x, y), at(&blue, x, y));
        assert!(r[0] > r[2] + 40 && b[2] > b[0] + 40, "{x} {y}: {r:?} {b:?}");
    }
}

#[test]
fn a_page_below_a_sheet_is_drawn_once() {
    let px = (1080, 2160);
    let Some(mut o) = gpu(px) else { return };
    let t = Theme::default();
    o.renderer.warm_up(&t, px).unwrap();
    let home = || sample::home(&t, px, 3, 0.0, "09:59");
    o.draw(&home(), &t, 0.0).unwrap();
    let without = o.renderer.stats().draws;
    for i in 1..30 {
        // its blur comes in the second frame
        assert_eq!(o.draw(&sample::sheet(&t, home(), i as f32 / 30.0), &t, i as f64).unwrap(), i == 1, "is the sheet finished in frame {i}?");
        let s = o.renderer.stats();
        assert_eq!(s.passes.iter().filter(|p| p.name == "page").count(), (i == 1) as usize, "{i}");
        assert!(i <= 2 || s.draws < without, "{i}: {} draws, {without} without a sheet", s.draws);
    }
}

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };

/// One value a second from 0 s on.
fn series(values: &[f32]) -> Arc<Series> {
    let s = Arc::new(Series::new(0.0, 1.0, 40));
    values.iter().enumerate().for_each(|(i, v)| s.push(i as f64, *v));
    s
}

/// 10 s wide, 30 dp each.
fn curve(series: &Arc<Series>) -> Graph {
    Graph { rect: rect(40.0, 40.0, 300.0, 100.0), series: series.clone(), span: 10.0, delay: 0.0, top: 1.0, seen: 0, color: RED, line: 2.0 }
}

/// How much red there is that `bare` doesn't have.
fn red(p: &[u8], bare: &[u8], x: f32, y: f32) -> i32 {
    at(p, x, y)[0] - at(bare, x, y)[0]
}

#[test]
fn a_curve_goes_through_its_values_and_leaves_holes() {
    let Some(mut o) = gpu(PX) else { return };
    let t = Theme::default();
    let bare = rest(&mut o, &scene(vec![]), &t, &mut 0.0);
    let mut v = [0.5; 11];
    (v[3], v[8]) = (f32::NAN, 1.0);
    let s = scene(vec![Item::Graph(curve(&series(&v)))]);
    o.draw(&s, &t, 10.0).unwrap();
    let a = o.pixels();
    let r = |x, y| red(&a, &bare, x, y);
    // the line in the middle, more on the right; below it liquid, above it nothing
    assert!(r(310.0, 90.0) > 120 && r(190.0, 90.0) > 60, "{} {}", r(310.0, 90.0), r(190.0, 90.0));
    assert!(r(190.0, 110.0) > 5 && r(190.0, 60.0).abs() < 4);
    assert!(r(280.0, 42.0) > 80, "the peak is where it was measured");
    for y in [60.0, 90.0, 130.0] {
        assert!(r(130.0, y).abs() < 3 && r(115.0, y).abs() < 3, "there is something in the hole");
    }
    // the same scene a second later
    o.draw(&s, &t, 11.0).unwrap();
    let b = o.pixels();
    assert!(red(&b, &bare, 250.0, 42.0) > 60 && red(&b, &bare, 325.0, 90.0).abs() < 3);
}

#[test]
fn a_jagged_curve_has_no_light_far_above_it() {
    let Some(mut o) = gpu(PX) else { return };
    let t = Theme::default();
    let bare = rest(&mut o, &scene(vec![]), &t, &mut 0.0);
    // 1 dp from one to the next, between the lower edge and the middle
    let s = Arc::new(Series::new(0.0, 1.0, 400));
    (0..301).for_each(|i| s.push(i as f64, if i % 2 == 0 { 0.0 } else { 0.5 }));
    o.draw(&scene(vec![Item::Graph(Graph { span: 300.0, ..curve(&s) })]), &t, 300.0).unwrap();
    let a = o.pixels();
    let (mut light, mut on) = (0, 0);
    for x in 0..580 {
        let x = 45.0 + x as f32 / 2.0;
        light = (42..76).map(|y| red(&a, &bare, x, y as f32)).max().unwrap().max(light);
        on += (red(&a, &bare, x, 95.0) > 30) as usize;
    }
    assert!(light < 3, "{light}");
    assert!(on > 500, "{on}");
}

#[test]
fn a_graph_glides_without_a_new_scene_until_all_has_left_it() {
    let Some(mut o) = gpu(PX) else { return };
    let t = Theme::default();
    let bare = rest(&mut o, &scene(vec![]), &t, &mut 0.0);
    let all = rect(0.0, 0.0, 393.0, 400.0);
    for none in [&[][..], &[f32::NAN; 5]] {
        assert!(!o.draw(&scene(vec![Item::Graph(curve(&series(none)))]), &t, 4.0).unwrap(), "nothing was measured");
        assert_eq!(differ(&o.pixels(), &bare, all, 0), 0);
    }
    let v = series(&[0.5; 6]);
    let s = scene(vec![Item::Still, Item::Graph(curve(&v))]);
    assert!(o.draw(&s, &t, 5.0).unwrap());
    assert_eq!(o.renderer.stats().again, [Again::Glides]);
    assert!(red(&o.pixels(), &bare, 335.0, 90.0) > 100);
    // what comes is there in the next frame
    v.push(6.0, 0.5);
    v.push(7.0, 1.0);
    assert!(o.draw(&s, &t, 7.0).unwrap());
    assert!(red(&o.pixels(), &bare, 338.0, 45.0) > 100);
    assert!(o.draw(&s, &t, 16.9).unwrap());
    assert!(!o.draw(&s, &t, 17.1).unwrap(), "its last value has left");
    assert_eq!(differ(&o.pixels(), &bare, all, 0), 0);
    assert_eq!(o.renderer.stats().passes.len(), 1);
    // a later value starts it again, with a scene that says so
    v.push(18.0, 0.5);
    let later = scene(vec![Item::Still, Item::Graph(Graph { seen: v.newest().0, ..curve(&v) })]);
    assert!(later != s && o.draw(&later, &t, 18.0).unwrap());
}

#[test]
fn a_graph_below_a_sheet_stands_still() {
    let Some(mut o) = gpu(PX) else { return };
    let t = Theme::default();
    let s = scene(vec![Item::Still, Item::Graph(curve(&series(&[0.5; 6]))), Item::Backdrop { blur: 0.3, dim: Color::hex(0) }]);
    assert!(!o.draw(&s, &t, 5.0).unwrap());
    let a = o.pixels();
    assert!(!o.draw(&s, &t, 8.0).unwrap());
    assert!(a == o.pixels());
}

#[test]
fn a_graph_glides_on_a_sheet_that_rests_over_a_page() {
    let Some(mut o) = gpu(PX) else { return };
    let t = Theme::default();
    let v = series(&[0.5; 11]);
    let below = Item::Solid(Solid { rect: rect(30.0, 200.0, 300.0, 100.0), radius: 9.0, color: Color::hex(0x40a0ffff) });
    let all = |still: bool| {
        let mut items = vec![below.clone(), Item::Backdrop { blur: 0.8, dim: Color::hex(0x00000060) }, Item::Glass(glass(&t, rect(20.0, 20.0, 350.0, 250.0)))];
        items.extend(still.then_some(Item::Still));
        items.push(Item::Graph(curve(&v)));
        scene(items)
    };
    for i in 0..5 {
        assert!(o.draw(&all(true), &t, 10.0 + i as f64 * 0.1).unwrap());
        let passes: Vec<_> = o.renderer.stats().passes.iter().map(|p| p.name).filter(|n| *n != "background").collect();
        assert!(i == 0 && passes.iter().filter(|n| **n == "page").count() == 2 || passes == ["screen"], "{i}: {passes:?}");
    }
    // the same picture as without: whoever adds it when the sheet has arrived changes nothing
    let with = o.pixels();
    o.draw(&all(false), &t, 10.4).unwrap();
    assert_eq!(differ(&with, &o.pixels(), rect(0.0, 0.0, 393.0, 400.0), 2), 0);
}

#[test]
fn a_graph_takes_what_its_layer_does() {
    let Some(mut o) = gpu(PX) else { return };
    let t = Theme::default();
    let bare = rest(&mut o, &scene(vec![]), &t, &mut 0.0);
    // the same layer twice: what rests in it, and what moves
    let layer = Layer { offset: vec2(0.0, 50.0), clip: Some(rect(0.0, 100.0, 393.0, 60.0)), ..Default::default() };
    let g = Item::Graph(curve(&series(&[0.5; 11])));
    let all = |l: Layer| scene(vec![Item::Push(l.clone()), Item::Solid(Solid { rect: rect(0.0, 60.0, 20.0, 20.0), radius: 0.0, color: RED }), Item::Pop, Item::Still, Item::Push(l), g.clone(), Item::Pop]);
    o.draw(&all(layer.clone()), &t, 10.0).unwrap();
    o.draw(&all(layer.clone()), &t, 10.0).unwrap();
    assert!(o.renderer.stats().passes.len() == 1, "{:?}", o.renderer.stats().passes);
    let a = o.pixels();
    assert!(red(&a, &bare, 330.0, 140.0) > 100 && red(&a, &bare, 330.0, 155.0) > 5, "moved");
    assert!(red(&a, &bare, 330.0, 90.0).abs() < 3 && red(&a, &bare, 330.0, 165.0).abs() < 3, "clipped");
    o.draw(&all(Layer { opacity: 0.5, ..layer }), &t, 10.0).unwrap();
    let (half, full) = (red(&o.pixels(), &bare, 330.0, 140.0), red(&a, &bare, 330.0, 140.0));
    assert!((half * 2 - full).abs() < 12, "{half} {full}");
}

#[test]
fn a_graph_glides_to_another_scale() {
    let Some(mut o) = gpu(PX) else { return };
    let t = Theme::default();
    let bare = rest(&mut o, &scene(vec![]), &t, &mut 0.0);
    let v = series(&[1.0; 11]);
    let to = |top| scene(vec![Item::Graph(Graph { top, ..curve(&v) })]);
    // where the line is at the right
    let mut y = |top: f32, now: f64| {
        o.draw(&to(top), &t, now).unwrap();
        let a = o.pixels();
        (80..278).map(|y| y as f32 / 2.0).max_by_key(|y| red(&a, &bare, 300.0, *y)).unwrap()
    };
    let way = [y(1.0, 10.0), y(2.0, 10.0), y(2.0, 10.05), y(2.0, 10.15), y(2.0, 11.0)];
    assert!(way.is_sorted() && way[0] < 45.0 && way[1] == way[0] && way[2] > way[1] + 5.0 && way[3] > way[2] + 5.0 && (way[4] - 90.0).abs() < 2.0, "{way:?}");
}

#[test]
fn what_rests_below_graphs_is_drawn_once() {
    let px = (1080, 2160);
    let Some(mut o) = gpu(px) else { return };
    let t = Theme::default();
    o.renderer.warm_up(&t, px).unwrap();
    let curves = sample::series(4, 0.0);
    for i in 0..40 {
        let now = 20.0 + i as f64 / 60.0;
        sample::measure(&curves, now);
        assert!(o.draw(&sample::graphs(&t, px, &curves, now), &t, now).unwrap());
        let s = o.renderer.stats();
        let n = |w: &str| s.passes.iter().filter(|p| p.name == w).count();
        // the first frame also has the background, blurred for the cards
        assert_eq!((n("page"), n("blur"), s.programs), if i == 0 { (1, 4, 0) } else { (0, 0, 0) }, "{i}");
        assert!(s.again == [Again::Glides], "{i}: {:?}", s.again);
    }
}

#[test]
fn numbers_that_change_over_a_picture_of_the_rest_look_as_if_all_was_drawn() {
    let (Some(mut a), Some(mut b)) = (gpu(PX), gpu(PX)) else { return };
    let t = Theme::default();
    let (mut made, mut used) = (0, 0);
    for i in 0..90 {
        let now = 5.0 + i as f64 / 30.0;
        let s = sample::numbers(&t, PX, i / 30);
        a.draw(&s, &t, now).unwrap();
        made += a.renderer.stats().passes.iter().filter(|p| p.name == "rest").count();
        let draws = a.renderer.stats().draws;
        // nobody sees this, but all of it is drawn
        b.draw(&Scene { parallax: if i % 2 == 0 { 1e-6 } else { 0.0 }, ..s }, &t, now).unwrap();
        assert!(b.renderer.stats().passes.iter().all(|p| p.name != "rest"));
        used += (draws < b.renderer.stats().draws) as usize;
        if i % 7 == 0 || i == 89 {
            let n = differ(&a.pixels(), &b.pixels(), rect(0.0, 0.0, 393.0, 400.0), 2);
            assert_eq!(n, 0, "picture {i}");
        }
    }
    assert_eq!(made, 1, "what rests is drawn once, not with each change");
    assert!(used > 50, "{used}");
}

#[test]
fn a_sheet_that_begins_to_come_has_its_blur_a_frame_later() {
    let (Some(mut a), Some(mut b)) = (gpu(PX), gpu(PX)) else { return };
    let t = Theme::default();
    let home = sample::home(&t, PX, 3, 0.0, "21:07");
    let blurs = |o: &Offscreen| o.renderer.stats().passes.iter().filter(|p| p.name == "blur").count();
    a.draw(&home, &t, 1.0).unwrap();
    assert!(a.draw(&sample::sheet(&t, home.clone(), 0.0), &t, 1.1).unwrap());
    assert_eq!((blurs(&a), a.renderer.stats().again.as_slice()), (0, [Again::Blurs].as_slice()));
    // and then it is as if it had been there from the start
    assert!(!a.draw(&sample::sheet(&t, home.clone(), 0.6), &t, 1.2).unwrap());
    assert!(blurs(&a) > 0 && a.renderer.stats().passes.iter().all(|p| p.name != "page"));
    b.draw(&sample::sheet(&t, home.clone(), 0.6), &t, 1.2).unwrap();
    let (p, q) = (a.pixels(), b.pixels());
    let far: Vec<_> = (0..6).map(|by| differ(&p, &q, rect(0.0, 0.0, 393.0, 400.0), by)).collect();
    assert_eq!(far[1], 0, "pixels that differ by more than 0, 1, 2 ..: {far:?}");
    // one that stays there gets it too
    b.draw(&home, &t, 1.3).unwrap();
    assert!(b.draw(&sample::sheet(&t, home.clone(), 0.01), &t, 1.4).unwrap());
    assert!(!b.draw(&sample::sheet(&t, home, 0.01), &t, 1.5).unwrap() && blurs(&b) > 0);
}

#[test]
fn a_page_has_its_text_when_the_sheet_goes() {
    let Some(mut o) = gpu(PX) else { return };
    let t = Theme::default();
    let mut now = 0.0;
    let home = sample::home(&t, PX, 3, 0.0, "21:07");
    let before = rest(&mut o, &home, &t, &mut now);
    for _ in 0..40 {
        // longer than a line is remembered that nobody needs
        now += 0.5;
        o.draw(&sample::sheet(&t, home.clone(), 1.0), &t, now).unwrap();
    }
    o.draw(&home, &t, now + 0.1).unwrap();
    let passes: Vec<_> = o.renderer.stats().passes.iter().map(|p| p.name).collect();
    assert_eq!(passes, ["screen"], "text is made again");
    assert_eq!(differ(&before, &o.pixels(), rect(0.0, 0.0, 393.0, 400.0), 1), 0);
}

#[test]
fn no_shader_is_made_after_the_warm_up() {
    let px = (1080, 2160);
    let Some(mut o) = gpu(px) else { return };
    let t = Theme::default();
    o.renderer.warm_up(&t, px).unwrap();
    for i in 0..80 {
        let open = (i as f32 / 20.0 - 1.0).clamp(0.0, 1.0);
        let mut s = sample::home(&t, px, 8, i as f32, if i % 40 < 20 { "09:59" } else { "10:00" });
        if open > 0.0 {
            s = sample::sheet(&t, s, open);
        }
        o.draw(&s, &t, i as f64 / 60.0).unwrap();
        assert_eq!(o.renderer.stats().programs, 0, "frame {i}");
    }
}

#[test]
fn odd_sizes_and_values_dont_matter() {
    let Some(mut o) = gpu(PX) else { return };
    let t = Theme::default();
    let (zero, nan) = (rect(50.0, 50.0, 0.0, 0.0), f32::NAN);
    let mut thin = glass(&t, rect(20.0, 20.0, 200.0, 0.5));
    thin.fill = Some(Fill { level: 2.0, color: Color::hex(!0), phase: 1e9, wave: 0.0 });
    let mut many = glass(&t, rect(20.0, 20.0, 50.0, 50.0));
    many.shapes = vec![many.shapes[0]; 30];
    many.press = Some((vec2(0.0, 0.0), 5.0));
    let bare = Glass { shapes: vec![], ..many.clone() };
    let broken = Picture { image: sample::image("broken", "<svg"), rect: rect(0.0, 0.0, 30.0, 30.0), opacity: 1.0, saturation: 1.0, tint: None };
    let items = vec![
        Item::Pop,
        Item::Glass(glass(&t, zero)),
        Item::Glass(thin),
        Item::Glass(many),
        Item::Glass(bare),
        Item::Glass(glass(&t, rect(nan, 0.0, nan, 10.0))),
        Item::Solid(Solid { rect: zero, radius: 3.0, color: Color::hex(!0) }),
        Item::Solid(Solid { rect: rect(0.0, 0.0, 1e9, 1e9), radius: 1e9, color: Color::hex(0xffffff10) }),
        Item::Picture(broken),
        Item::Text(word(&"long ".repeat(3000), 1.0, Face::Small)),
        Item::Text(word("\u{1F600}\n\t", 0.0, Face::Small)),
        Item::Push(Layer { scale: 0.0, ..Default::default() }),
        Item::Text(word("none", 1.0, Face::Small)),
        Item::Backdrop { blur: 7.0, dim: Color::hex(!0) },
    ];
    for now in [0.0, 1.0, 2.0] {
        o.draw(&scene(items.clone()), &t, now).unwrap();
    }
    o.draw(&Scene::default(), &t, 3.0).unwrap();
    o.renderer.draw(&scene(items), &t, 0, (0, 0), 4.0).unwrap();
}

const SIGN: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M3 3L21 12L3 21Z M14 2h8v3h-8z" fill="white"/></svg>"#;

/// A symbol, `d` dp wide.
fn sign(key: &str, x: f32, y: f32, d: f32) -> Item {
    Item::Picture(Picture { image: sample::image(key, SIGN), rect: rect(x, y, d, d), opacity: 1.0, saturation: 1.0, tint: None })
}

/// It rests within `most` frames, and then looks as if nothing had been drawn before.
fn soon_like_new(o: &mut Offscreen, s: &Scene, t: &Theme, now: &mut f64, most: usize) {
    let mut n = 1;
    while o.draw(s, t, *now).unwrap() {
        n += 1;
        *now += 0.01;
        assert!(n <= most, "no rest after {most} frames");
    }
    let Some(mut new) = gpu(PX) else { return };
    let new = rest(&mut new, s, t, &mut 0.0);
    assert_eq!(differ(&o.pixels(), &new, rect(0.0, 0.0, 393.0, 400.0), 2), 0, "not as a new one");
}

#[test]
fn a_symbol_at_several_new_sizes_gets_sharp_at_each() {
    let Some(mut o) = gpu(PX) else { return };
    let t = Theme::default();
    let mut now = 0.0;
    rest(&mut o, &scene(vec![sign("a", 20.0, 20.0, 22.0)]), &t, &mut now);
    let both = |a: f32, b: f32| scene(vec![sign("a", 20.0, 20.0, a), sign("a", 150.0, 20.0, b)]);
    soon_like_new(&mut o, &both(32.0, 20.0), &t, &mut now, 3);
    // sizes that move, each its own way
    for i in 0..40 {
        now += 0.01;
        o.draw(&both(32.0 + i as f32, 90.0 - i as f32), &t, now).unwrap();
    }
    soon_like_new(&mut o, &both(72.0, 50.0), &t, &mut now, 3);
}

#[test]
fn symbols_on_a_page_below_a_sheet_get_sharp_too() {
    let Some(mut o) = gpu(PX) else { return };
    let t = Theme::default();
    let mut now = 0.0;
    // hardly blurred, so that it shows
    let below = |d: f32| scene(vec![sign("a", 50.0, 50.0, d), Item::Backdrop { blur: 0.3, dim: Color::hex(0) }, sign("a", 300.0, 300.0, 30.0)]);
    rest(&mut o, &below(10.0), &t, &mut now);
    soon_like_new(&mut o, &below(250.0), &t, &mut now, 3);
}

#[test]
fn more_pictures_than_are_kept_come_to_rest() {
    let Some(mut o) = gpu(PX) else { return };
    let t = Theme::default();
    let mut now = 0.0;
    let all = |d: f32| scene((0..14).map(|i| sign(&format!("p{i}"), 0.0, 0.0, d)).collect());
    rest(&mut o, &all(10.0), &t, &mut now);
    soon_like_new(&mut o, &all(512.0), &t, &mut now, 3);
}

#[test]
fn a_page_below_a_sheet_follows_the_theme_and_the_size() {
    let Some(mut o) = gpu(PX) else { return };
    let mut t = Theme::default();
    let mut now = 0.0;
    let mut s = scene(vec![Item::Glass(glass(&t, rect(40.0, 40.0, 300.0, 300.0))), Item::Backdrop { blur: 0.5, dim: Color::hex(0) }]);
    rest(&mut o, &s, &t, &mut now);
    (t.background.top, t.background.bottom) = (Color::hex(0xc02020ff), Color::hex(0x2020c0ff));
    soon_like_new(&mut o, &s, &t, &mut now, 1);
    t.light.strength = 0.0;
    soon_like_new(&mut o, &s, &t, &mut now, 1);
    s.size = vec2(600.0, 610.0);
    soon_like_new(&mut o, &s, &t, &mut now, 1);
}

#[test]
fn every_reason_for_another_frame_is_named_and_ends() {
    let Some(mut o) = gpu(PX) else { return };
    let t = Theme::default();
    let lines = |w: &str| scene((0..30).map(|i| Item::Text(Text { id: i, pos: vec2(10.0, i as f32 * 12.0), ..word(w, 1.0, Face::Small) })).collect());
    let time = t.liquid.flow_time as f64;
    // new text is there at once, all of it
    assert!(!o.draw(&lines("one"), &t, 10.0).unwrap());
    for at in [0.0, 0.5, 0.99] {
        assert!(o.draw(&lines("two"), &t, 20.0 + at * time).unwrap());
        let again = &o.renderer.stats().again;
        assert!(again.len() == 30 && again.iter().all(|a| matches!(a, Again::Flows(_))), "{again:?}");
    }
    assert!(!o.draw(&lines("two"), &t, 20.0 + time).unwrap());
    let mut now = 30.0;
    rest(&mut o, &scene(vec![sign("a", 20.0, 20.0, 22.0)]), &t, &mut now);
    assert!(o.draw(&scene(vec![sign("a", 20.0, 20.0, 40.0)]), &t, now).unwrap());
    assert_eq!(o.renderer.stats().again, [Again::Scaled("a".into())]);
}

/// Small letters at two px a font pixel, a cell is 12 x 24 px: 6 x 12 dp here.
fn grid(text: &str, cols: usize, change: impl Fn(usize, &mut Cell)) -> Grid {
    let cell = |(i, c)| {
        let mut x = Cell { c, fg: 0xffffffff, bg: 0x000000ff, flags: 0 };
        change(i, &mut x);
        x
    };
    Grid { pos: vec2(60.0, 60.0), face: Face::Small, dot: 1.0, cells: Arc::new(Cells { cols, cells: text.chars().enumerate().map(cell).collect() }), cursor: None }
}

/// The cell's picture: '#' bright, '.' dark, '+' anything else, a character a font pixel.
fn look(v: &[u8], col: usize, row: usize) -> Vec<String> {
    let p = |x, y| at(v, 60.0 + col as f32 * 6.0 + x as f32 + 0.25, 60.0 + row as f32 * 12.0 + y as f32 + 0.25);
    let sign = |p: [i32; 3]| if p == [255; 3] { '#' } else if p == [0; 3] { '.' } else { '+' };
    (0..12).map(|y| (0..6).map(|x| sign(p(x, y))).collect()).collect()
}

/// A letter that stands half a font pixel further right is seen from its second px on.
fn letter(c: char) -> Vec<String> {
    let g = font::glyph(Face::Small, c);
    let half = font::slot(Face::Small, c, false, None).half;
    (0..12).map(|y| (0..6u32).map(|x| if if half { x > 0 && g.on(x - 1, y) } else { g.on(x, y) } { '#' } else { '.' }).collect()).collect()
}

#[test]
fn a_terminals_cells_are_the_fonts_pixels() {
    let Some(mut o) = gpu(PX) else { return };
    let t = Theme::default();
    let text = "Ag#~ é│█%j";
    let g = grid(text, 5, |_, _| ());
    assert!(!o.draw(&scene(vec![Item::Grid(g.clone())]), &t, 0.0).unwrap(), "a grid asks for another frame");
    let v = o.pixels();
    for (i, c) in text.chars().enumerate() {
        assert_eq!(look(&v, i % 5, i / 5), letter(c), "{c}");
    }
    // the same again, moved by a layer and cut by its clip
    let layer = Layer { clip: Some(rect(0.0, 0.0, 393.0, 66.0)), offset: vec2(6.0, 0.0), ..Default::default() };
    o.draw(&scene(vec![Item::Push(layer), Item::Grid(g), Item::Pop]), &t, 0.0).unwrap();
    let v = o.pixels();
    assert_eq!(look(&v, 1, 0)[..6], letter('A')[..6]);
    assert!(look(&v, 1, 0)[6..].iter().all(|l| l == "++++++"));
}

#[test]
fn colours_lines_and_the_cursor_are_where_they_belong() {
    let Some(mut o) = gpu(PX) else { return };
    let t = Theme::default();
    let cursor = |col, shape| Some(Cursor { col, row: 0, wide: false, shape, color: Color::hex(0xffffffff), ink: Color::hex(0x000000ff) });
    let g = grid("    A", 5, |i, c| match i {
        0 => c.bg = 0xff0000ff,
        1 => c.flags = Cell::UNDERLINE,
        2 => c.flags = Cell::STRIKE,
        3 => c.bg = 0,
        _ => {}
    });
    let mut draw = |cursor| {
        o.draw(&scene(vec![Item::Grid(Grid { cursor, ..g.clone() })]), &t, 0.0).unwrap();
        o.pixels()
    };
    let v = draw(None);
    assert_eq!(at(&v, 63.0, 66.0), [255, 0, 0]);
    let lines = |v: &[u8], col| look(v, col, 0).iter().enumerate().filter(|l| l.1 == "######").map(|l| l.0).collect::<Vec<_>>();
    assert_eq!((lines(&v, 1), lines(&v, 2)), (vec![10], vec![6]));
    assert!(look(&v, 3, 0).iter().all(|l| l == "++++++"), "the background isn't seen");
    // the letter under a block is cut out of it
    let inverse: Vec<String> = letter('A').iter().map(|l| l.chars().map(|c| if c == '#' { '.' } else { '#' }).collect()).collect();
    assert_eq!(look(&draw(cursor(4, CursorShape::Block)), 4, 0), inverse);
    // the edge is one px, half a font pixel: seen at the cell's first px, not in its middle
    let v = draw(cursor(1, CursorShape::Hollow));
    assert_eq!([at(&v, 66.0, 65.0), at(&v, 71.9, 65.0), at(&v, 69.0, 60.0), at(&v, 69.0, 71.9), at(&v, 69.0, 65.0)], [[255; 3], [255; 3], [255; 3], [255; 3], [0; 3]]);
    let v = draw(cursor(1, CursorShape::Beam));
    assert_eq!([at(&v, 66.0, 65.0), at(&v, 71.9, 65.0)], [[255; 3], [0; 3]]);
    let v = draw(cursor(0, CursorShape::Underline));
    assert_eq!([at(&v, 63.0, 71.9), at(&v, 63.0, 60.0)], [[255; 3], [255, 0, 0]]);
}

#[test]
fn a_full_terminal_is_one_draw_and_no_new_shader() {
    let Some(mut o) = gpu((1080, 2160)) else { return };
    let t = Theme::default();
    o.renderer.warm_up(&t, (1080, 2160)).unwrap();
    o.draw(&scene(vec![]), &t, 0.0).unwrap();
    for n in 0..5 {
        let mut s = Scene { size: SIZE, ..sample::terminal(&t, (1080, 2160), n) };
        assert!(!o.draw(&s, &t, n as f64).unwrap());
        let with = o.renderer.stats().clone();
        s.items.pop();
        o.draw(&s, &t, n as f64).unwrap();
        assert_eq!((with.draws - o.renderer.stats().draws, with.programs), (1, 0), "{with:?}");
    }
}
