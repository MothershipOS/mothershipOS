//! Icons and symbols: an SVG becomes a texture once per size.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Instant;

use resvg::{tiny_skia, usvg};
use skia_safe::{AlphaType, ColorType, Data, Image, ImageInfo};

use super::Gpu;
use crate::scene;

/// bytes of textures kept
const MOST: usize = 48 << 20;

#[derive(Default)]
pub struct Pictures {
    kept: HashMap<Id, Kept>,
    /// sizes that were asked for and not there, with the frame: only those of this frame and the last one
    asked: HashMap<Id, u64>,
    /// photos that are being made smaller beside the drawing: that takes longer than a frame
    made: HashMap<Id, Receiver<Result<Vec<u8>, String>>>,
    /// how many were made since somebody set it to nothing, and the time that took (ms)
    pub made_now: (usize, f32),
}

/// key and size (px)
type Id = (String, u32, u32);

struct Kept {
    /// None: it can't be drawn (said once in the log)
    image: Option<Image>,
    used: u64,
}

impl Pictures {
    /// The picture at `w` x `h` px. A new size is made when two frames in a row ask for it: one that moves would be another picture
    /// in each frame. Until then it is the nearest one there is, and `later` becomes true.
    pub fn get(&mut self, gpu: &mut Gpu, p: &scene::Image, w: u32, h: u32, frame: u64, later: &mut bool) -> Option<Image> {
        let id = (p.key.clone(), w, h);
        if !self.kept.contains_key(&id) {
            let steady = self.asked.get(&id).is_some_and(|f| f + 1 == frame);
            self.asked.retain(|_, f| *f + 1 >= frame);
            if !steady && let Some(image) = self.near(&p.key, w, frame) {
                *later = true;
                self.asked.insert(id, frame);
                return Some(image);
            }
            let begun = Instant::now();
            // pixels take long to decode, and there is another size to show until then; a drawing is quick
            let pixels = if p.data.starts_with(PNG) && self.kept.keys().any(|k| k.0 == p.key) {
                let made = self.made.entry(id.clone()).or_insert_with(|| {
                    let (to, from) = channel();
                    let data = p.data.clone();
                    std::thread::spawn(move || to.send(draw(&data, w, h)));
                    from
                });
                match made.try_recv() {
                    Ok(r) => r,
                    Err(TryRecvError::Disconnected) => Err("it can't be made".into()),
                    Err(TryRecvError::Empty) => {
                        *later = true;
                        self.asked.insert(id, frame);
                        return self.near(&p.key, w, frame);
                    }
                }
            } else {
                draw(&p.data, w, h)
            };
            self.made.remove(&id);
            let image = pixels.and_then(|v| raster(&v, w, h)).and_then(|i| {
                skia_safe::gpu::images::texture_from_image(&mut gpu.skia, &i, skia_safe::gpu::Mipmapped::No, skia_safe::gpu::Budgeted::No)
                    .ok_or_else(|| "no texture".into())
            });
            let image = image.map_err(|e| log::warn!("picture {}: {e}", p.key)).ok();
            self.made_now = (self.made_now.0 + 1, self.made_now.1 + begun.elapsed().as_secs_f32() * 1e3);
            self.make_room((w * h * 4) as usize, frame);
            self.kept.insert(id.clone(), Kept { image, used: frame });
        }
        let k = self.kept.get_mut(&id)?;
        k.used = frame;
        k.image.clone()
    }

    /// The same picture in the size that is nearest to `w`.
    fn near(&mut self, key: &str, w: u32, frame: u64) -> Option<Image> {
        let (_, near) = self.kept.iter_mut().filter(|(k, v)| k.0 == key && v.image.is_some()).min_by_key(|(k, _)| k.1.abs_diff(w))?;
        near.used = frame;
        near.image.clone()
    }

    /// What the last frame showed stays, even if that is too much: this one is about to ask for it.
    fn make_room(&mut self, more: usize, frame: u64) {
        let size = |k: &Id| (k.1 * k.2 * 4) as usize;
        let mut sum = more + self.kept.keys().map(size).sum::<usize>();
        while sum > MOST {
            let Some((old, _)) = self.kept.iter().filter(|k| k.1.used + 1 < frame).min_by_key(|k| k.1.used) else { return };
            let old = old.clone();
            sum -= size(&old);
            self.kept.remove(&old);
        }
    }
}

const PNG: &[u8] = b"\x89PNG";

/// Fitted into `w` x `h`, in its middle: its pixels, alpha multiplied in.
fn draw(data: &[u8], w: u32, h: u32) -> Result<Vec<u8>, String> {
    let mut map = tiny_skia::Pixmap::new(w, h).ok_or("no size")?;
    if data.starts_with(PNG) {
        let src = tiny_skia::Pixmap::decode_png(data).map_err(|e| e.to_string())?;
        let k = (w as f32 / src.width() as f32).min(h as f32 / src.height() as f32);
        // halves first: a large step would leave pixels out
        let mut src = src;
        while src.width() as f32 * k < src.width() as f32 / 2.0 && src.width() > 2 * w && src.height() > 1 {
            let mut less = tiny_skia::Pixmap::new(src.width() / 2, src.height() / 2).ok_or("no size")?;
            let t = tiny_skia::Transform::from_scale(less.width() as f32 / src.width() as f32, less.height() as f32 / src.height() as f32);
            put(&mut less, &src, t);
            src = less;
        }
        let k = (w as f32 / src.width() as f32).min(h as f32 / src.height() as f32);
        let (x, y) = ((w as f32 - src.width() as f32 * k) / 2.0, (h as f32 - src.height() as f32 * k) / 2.0);
        put(&mut map, &src, tiny_skia::Transform::from_row(k, 0.0, 0.0, k, x, y));
    } else {
        // a picture from a package must not read other files
        let image_href = usvg::ImageHrefResolver { resolve_string: Box::new(|_, _, _| None), ..Default::default() };
        let tree = usvg::Tree::from_data(data, &usvg::Options::default(), &usvg::Resolvers { image_href, ..Default::default() }).map_err(|e| e.to_string())?;
        let s = tree.size();
        let k = (w as f32 / s.width()).min(h as f32 / s.height());
        let (x, y) = ((w as f32 - s.width() * k) / 2.0, (h as f32 - s.height() * k) / 2.0);
        resvg::render(&tree, tiny_skia::Transform::from_row(k, 0.0, 0.0, k, x, y), &mut map.as_mut());
    }
    Ok(map.take())
}

fn raster(pixels: &[u8], w: u32, h: u32) -> Result<Image, String> {
    let info = ImageInfo::new((w as i32, h as i32), ColorType::RGBA8888, AlphaType::Premul, None);
    skia_safe::images::raster_from_data(&info, Data::new_copy(pixels), w as usize * 4).ok_or_else(|| "no image".into())
}

fn put(to: &mut tiny_skia::Pixmap, from: &tiny_skia::Pixmap, t: tiny_skia::Transform) {
    let paint = tiny_skia::PixmapPaint { quality: tiny_skia::FilterQuality::Bilinear, ..Default::default() };
    to.draw_pixmap(0, 0, from.as_ref(), &paint, t, None);
}
