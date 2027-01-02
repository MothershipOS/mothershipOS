//! The renderer: Skia (Ganesh) on the GPU, its GL context the backend's.
//!
//! A frame: what the scene asks for is placed in pixels (`collect`), what has to be made first is made in small
//! passes (text that changed, a page's blur), then everything is drawn in one pass over the screen. Nothing ever reads the
//! screen back: glass knows what lies behind it (`steps`).

mod fx;
mod gl;
mod grid;
mod picture;
mod steps;
mod text;

use std::ffi::c_void;

use skia_safe::gpu::gl::{FramebufferInfo, Interface};
use skia_safe::gpu::{self, Budgeted, DirectContext, SurfaceOrigin};
use skia_safe::runtime_effect::ChildPtr;
use skia_safe::{AlphaType, BlendMode, Canvas, Color4f, ColorType, Image, ImageInfo, Paint, Surface, TileMode};

use crate::font;
use crate::geom::{Color, Rect, Vec2, rect, vec2};
use crate::scene::{Glass, Grid, Item, MAX_SHAPES, Material, Scene};
use crate::theme::Theme;
use fx::{SHAPES, Shaders, Uniforms};
use gl::Gl;
use steps::{Steps, copy, linear};

/// A page below a sheet is kept at this part of the resolution: it is blurred anyway.
const PAGE_DIV: u32 = 2;
/// From this blur on (see [`Item::Backdrop`]) only the blurred page is drawn, below it fades in over the sharp one.
const PAGE_GONE: f32 = 0.25;

/// What the last frame cost.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stats {
    pub passes: Vec<Pass>,
    /// draw calls of the whole frame
    pub draws: u64,
    /// shader programs the driver had to make in it: none after [`Renderer::warm_up`]
    pub programs: u64,
    /// why [`Renderer::draw`] asked for another frame; empty: it didn't
    pub again: Vec<Again>,
}

/// Something that isn't finished with this frame. Each ends by itself as long as the scene and the theme stay the same.
#[derive(Debug, Clone, PartialEq)]
pub enum Again {
    /// This text flows (its key: [`crate::scene::Text::id`], or one made from it when two have the same): `flow_time` after it changed.
    Flows(u64),
    /// This text rests, but hasn't got its own texture yet: a few lines get theirs in each frame.
    Waits(u64),
    /// This picture is drawn from another size: the next frame has it in its own.
    Scaled(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Pass {
    pub name: &'static str,
    /// its target's pixels
    pub px: u64,
    /// its time on the GPU, when timing is on ([`Renderer::time_passes`])
    pub gpu_ms: Option<f32>,
}

/// The GPU as all parts of the renderer use it.
pub(crate) struct Gpu {
    skia: DirectContext,
    gl: Gl,
    plain: ColorType,
    /// for what would show bands in 8 bits
    fine: ColorType,
    /// for sums of drops
    field: ColorType,
    timing: bool,
    passes: Vec<Pass>,
}

impl Gpu {
    fn most(&self) -> i32 {
        self.skia.max_texture_size()
    }

    fn target(&mut self, size: (i32, i32), kind: ColorType) -> Result<Surface, String> {
        let info = ImageInfo::new((size.0.max(1), size.1.max(1)), kind, AlphaType::Premul, None);
        gpu::surfaces::render_target(&mut self.skia, Budgeted::Yes, &info, None, SurfaceOrigin::TopLeft, None, false, false)
            .ok_or_else(|| format!("no {kind:?} texture of {} x {} to draw into", size.0, size.1))
    }

    /// Draw into `s`, timed when that is on.
    fn timed<T>(&mut self, name: &'static str, s: &mut Surface, f: impl FnOnce(&Canvas) -> T) -> T {
        self.passes.push(Pass { name, px: s.width() as u64 * s.height() as u64, gpu_ms: None });
        if !self.timing {
            return f(s.canvas());
        }
        let _ = self.skia.flush_and_submit();
        self.gl.begin(name);
        let r = f(s.canvas());
        let _ = self.skia.flush_and_submit();
        self.gl.end();
        r
    }

    /// A new picture.
    fn pass(&mut self, name: &'static str, size: (i32, i32), kind: ColorType, f: impl FnOnce(&Canvas) -> Result<(), String>) -> Result<Image, String> {
        let mut s = self.target(size, kind)?;
        self.timed(name, &mut s, |c| {
            c.clear(Color4f::new(0.0, 0.0, 0.0, 0.0));
            f(c)
        })?;
        Ok(s.image_snapshot())
    }

    /// Draw into `s`, which is kept from frame to frame and grows when it has to. The picture is good until the next time.
    fn scratch(&mut self, name: &'static str, s: &mut Option<Surface>, size: (i32, i32), kind: ColorType, f: impl FnOnce(&Canvas)) -> Result<Image, String> {
        if s.as_ref().is_none_or(|s| s.width() < size.0 || s.height() < size.1) {
            let old = s.as_ref().map_or((0, 0), |s| (s.width(), s.height()));
            let up = |v: i32| (v + 127) / 128 * 128;
            *s = Some(self.target((up(size.0.max(old.0)), up(size.1.max(old.1))), kind)?);
        }
        let s = s.as_mut().ok_or("no surface")?;
        self.timed(name, s, |c| {
            c.clear(Color4f::new(0.0, 0.0, 0.0, 0.0));
            c.save();
            c.clip_rect(skia_safe::Rect::from_wh(size.0 as f32, size.1 as f32), None, false);
            f(c);
            c.restore();
        });
        s.make_temporary_image().ok_or_else(|| format!("{name}: no image"))
    }
}

/// An item in device pixels.
struct Placed<'a> {
    item: &'a Item,
    /// px = dp * scale + offset
    scale: f32,
    offset: Vec2,
    opacity: f32,
    clip: Rect,
    /// the clip's top and bottom, one over the feather's length (0: none)
    fade: [f32; 3],
    /// how many [`Item::Backdrop`]s lie before it
    depth: usize,
    /// the colour of the glass it lies on, alpha: how much of it
    under: Color,
    /// ... and how frosted that one is: nobody sees clearer through a second glass
    frost: f32,
    text: u64,
}

impl Placed<'_> {
    fn rect(&self, r: Rect) -> Rect {
        rect(r.x * self.scale + self.offset.x, r.y * self.scale + self.offset.y, r.w * self.scale, r.h * self.scale)
    }
    fn point(&self, p: Vec2) -> Vec2 {
        p * self.scale + self.offset
    }
}

/// A page under a sheet: what it shows and its steps of blur.
struct Page {
    items: Vec<Item>,
    parallax: f32,
    tilt: Vec2,
    size: Vec2,
    px: (u32, u32),
    theme: Theme,
    steps: Steps,
    /// no text on it was on its way, and no picture drawn from another size
    finished: bool,
    used: u64,
}

pub struct Renderer {
    // Skia's objects first, its context last
    shaders: Shaders,
    lines: text::Lines,
    grids: grid::Grids,
    pictures: picture::Pictures,
    back: Option<(Theme, (u32, u32), Steps)>,
    pages: Vec<Page>,
    screen: Option<(u32, (u32, u32), Surface)>,
    frame: u64,
    stats: Stats,
    gpu: Gpu,
}

impl Renderer {
    /// With the GL context current, now and in every later call. Without a GPU this is an error: nothing is drawn by the CPU
    /// instead (only with MSHIP_SOFTWARE_GL=1, for tests where there is no GPU).
    pub fn new(mut gl: impl FnMut(&str) -> *const c_void) -> Result<Renderer, String> {
        let info = Gl::new(&mut gl)?;
        if info.is_software() && std::env::var_os("MSHIP_SOFTWARE_GL").is_none_or(|v| v != "1") {
            return Err(format!("{} draws with the CPU: no GPU, or no driver for it", info.renderer));
        }
        let interface = Interface::new_load_with(|name| gl::count(name, gl(name))).ok_or("Skia: this GL lacks functions")?;
        let mut options = gpu::ContextOptions::new();
        options.suppress_prints = true;
        options.internal_multisample_count = 0;
        options.avoid_stencil_buffers = true;
        let mut skia = gpu::direct_contexts::make_gl(interface, &options).ok_or_else(|| format!("Skia doesn't run on {} ({})", info.renderer, info.version))?;
        skia.set_resource_cache_limit(96 << 20);
        // Ganesh draws into few formats: two channels of half floats aren't among them on GLES everywhere, four are
        let first = |skia: &DirectContext, of: &[ColorType]| of.iter().copied().find(|c| skia.color_type_supported_as_surface(*c)).unwrap_or(ColorType::RGBA8888);
        let field = first(&skia, &[ColorType::R16G16Float, ColorType::RGBAF16]);
        if field == ColorType::RGBA8888 {
            log::warn!("{}: no half float targets, text and blur are less smooth", info.renderer);
        }
        let fine = first(&skia, &[ColorType::RGBAF16, ColorType::RGBA1010102]);
        log::info!("{} ({}): text in {field:?}, blur in {fine:?}", info.renderer, info.version);
        let gpu = Gpu {
            skia,
            gl: info,
            plain: ColorType::RGBA8888,
            fine,
            field,
            timing: false,
            passes: vec![],
        };
        let shaders = Shaders::new()?;
        Ok(Renderer {
            shaders,
            lines: Default::default(),
            grids: Default::default(),
            pictures: Default::default(),
            back: None,
            pages: vec![],
            screen: None,
            frame: 0,
            stats: Stats::default(),
            gpu,
        })
    }

    /// The GL's renderer and version.
    pub fn gl_name(&self) -> (&str, &str) {
        (&self.gpu.gl.renderer, &self.gpu.gl.version)
    }

    /// The formats of its textures: for text, for blur. RGBA8888 only where the GPU has no better ones: less smooth.
    pub fn formats(&self) -> String {
        format!("text in {:?}, blur in {:?}", self.gpu.field, self.gpu.fine)
    }

    /// Make every shader now, before the first frame is shown: draws one of each kind where nobody sees it.
    pub fn warm_up(&mut self, theme: &Theme, px: (u32, u32)) -> Result<(), String> {
        let size = (px.0.clamp(1, 1080) as i32, px.1.clamp(1, 1080) as i32);
        let scene = crate::sample::every_kind(theme, (size.0 as u32, size.1 as u32));
        let mut target = self.gpu.target(size, ColorType::RGBA8888)?;
        let back = gpu::surfaces::get_backend_render_target(&mut target, skia_safe::surface::BackendHandleAccess::FlushWrite).ok_or("warm-up: no target")?;
        let fbo = gpu::backend_render_targets::get_gl_framebuffer_info(&back).ok_or("warm-up: no framebuffer")?.fboid;
        // text on its way, then at rest
        for now in [0.0, 0.1, 1e3, 1e3 + 0.1] {
            self.draw(&scene, theme, fbo, (size.0 as u32, size.1 as u32), now)?;
        }
        self.screen = None;
        self.back = None;
        self.pages.clear();
        self.lines = Default::default();
        self.grids = Default::default();
        self.pictures = Default::default();
        Ok(())
    }

    /// Draw into the framebuffer `fbo` (0: the window's), `px` wide and high. `now`: seconds, of any clock that only goes
    /// forward. True while something of its own still moves (text that flows): another frame is due although the scene stays
    /// the same.
    pub fn draw(&mut self, scene: &Scene, theme: &Theme, fbo: u32, px: (u32, u32), now: f64) -> Result<bool, String> {
        if px.0 == 0 || px.1 == 0 || scene.size.x <= 0.0 {
            return Ok(false);
        }
        self.frame += 1;
        let (programs, draws) = (gl::PROGRAMS.get(), gl::DRAWS.get());
        self.gpu.passes.clear();
        // the backend, or the last reader of pixels, may have used the same context
        self.gpu.skia.reset(None);
        let again = self.frame(scene, theme, fbo, px, now);
        let sent = self.gpu.skia.flush_and_submit().map(|_| ()).map_err(|e| format!("Skia: {e:?}"));
        self.lines.forget_shared();
        let again = again?;
        sent?;
        let mut passes = std::mem::take(&mut self.gpu.passes);
        if self.gpu.timing && let Some(times) = self.gpu.gl.times() {
            passes.iter_mut().zip(times).for_each(|(p, t)| p.gpu_ms = Some(t.1));
        }
        if again != self.stats.again {
            log::debug!("frame {}: another one is due for {again:?}", self.frame);
        }
        let more = !again.is_empty();
        self.stats = Stats { passes, draws: gl::DRAWS.get() - draws, programs: gl::PROGRAMS.get() - programs, again };
        Ok(more)
    }

    pub fn stats(&self) -> &Stats {
        &self.stats
    }

    /// Time each pass on the GPU from now on. Every pass then waits for the one before, and the program for all of them, so
    /// this is only for measuring. False: this GPU can't.
    pub fn time_passes(&mut self, on: bool) -> bool {
        self.gpu.timing = on && self.gpu.gl.can_time();
        self.gpu.timing
    }

    fn frame(&mut self, scene: &Scene, theme: &Theme, fbo: u32, px: (u32, u32), now: f64) -> Result<Vec<Again>, String> {
        let scale = px.0 as f32 / scene.size.x;
        if self.back.as_ref().is_none_or(|(t, p, _)| *p != px || t.background != theme.background) {
            self.back = None;
            self.back = Some((theme.clone(), px, Steps::background(&mut self.gpu, &self.shaders, theme, px)?));
        }
        let mut placed = self.collect(scene, px, scale);

        // text and pictures first: pages below a sheet show them too
        let mut keys = vec![];
        for p in &mut placed {
            if let Item::Text(t) = p.item {
                let dot = font::dot_px(t.dot, scale) as i32;
                p.text = self.lines.update(t, dot, now, theme, self.frame);
                keys.push(p.text);
            }
        }
        let mut again = self.lines.prepare(&mut self.gpu, &self.shaders, theme, &keys, now, self.frame)?;

        for p in &placed {
            if let Item::Grid(g) = p.item {
                self.grids.prepare(&mut self.gpu, g, self.frame)?;
            }
        }

        // pages that lie under something, the lowest first
        let backdrops: Vec<(usize, f32, Color)> = (scene.items.iter().enumerate())
            .filter_map(|(i, x)| if let Item::Backdrop { blur, dim } = x { Some((i, blur.clamp(0.0, 1.0), *dim)) } else { None })
            .collect();
        for (d, &(end, blur, _)) in backdrops.iter().enumerate() {
            if blur <= 0.0 && !placed.iter().any(|p| p.depth > d && matches!(p.item, Item::Glass(_))) {
                continue;
            }
            self.page(scene, theme, &placed, &backdrops, d, end, px)?;
        }
        self.pages.retain(|p| p.used + 2 > self.frame);

        // the screen
        if !self.screen.as_ref().is_some_and(|(f, p, _)| (*f, *p) == (fbo, px)) {
            self.screen = None;
            let target = gpu::backend_render_targets::make_gl((px.0 as i32, px.1 as i32), 0, 0, FramebufferInfo { fboid: fbo, format: 0x8058, ..Default::default() });
            let s = gpu::surfaces::wrap_backend_render_target(&mut self.gpu.skia, &target, SurfaceOrigin::BottomLeft, ColorType::RGBA8888, None, None);
            self.screen = Some((fbo, px, s.ok_or("Skia: can't draw into this framebuffer")?));
        }
        let Some((_, _, mut surface)) = self.screen.take() else { return Err("no screen".into()) };
        let sh = &self.shaders;
        let (lines, grids, pictures, frame) = (&self.lines, &self.grids, &mut self.pictures, self.frame);
        let steps: Vec<&Steps> = self.back.iter().map(|b| &b.2).chain(self.pages.iter().map(|p| &p.steps)).collect();
        // what is under a page that hides it isn't drawn
        let first = backdrops.iter().rposition(|b| b.1 >= PAGE_GONE).map_or(0, |i| i + 1);
        // pictures are uploaded before the pass begins
        let images: Vec<Option<Image>> = placed.iter().map(|p| picture(p, pictures, &mut self.gpu, frame, &mut again)).collect();
        let parallax = scene.parallax * scale;
        let done = self.gpu.timed("screen", &mut surface, |c| -> Result<(), String> {
            let all = skia_safe::Rect::from_wh(px.0 as f32, px.1 as f32);
            c.clear(Color4f::new(0.0, 0.0, 0.0, 1.0));
            let look = Look { sh, theme, grids, scale, steps: &steps, parallax, tilt: scene.tilt, backdrops: &backdrops };
            for depth in first..=backdrops.len() {
                if depth == 0 {
                    look.sharp(c, 0, all, 1.0, Color::hex(0))?;
                } else {
                    let (_, blur, dim) = backdrops[depth - 1];
                    look.blurred(c, depth, blur, dim, px)?;
                }
                for (p, image) in placed.iter().zip(&images).filter(|(p, _)| p.depth == depth) {
                    look.item(c, p, image.as_ref(), lines)?;
                }
            }
            Ok(())
        });
        self.screen = Some((fbo, px, surface));
        done?;
        Ok(again)
    }

    /// The page before the backdrop `d`, made again only when it changed.
    #[allow(clippy::too_many_arguments)]
    fn page(&mut self, scene: &Scene, theme: &Theme, placed: &[Placed], backdrops: &[(usize, f32, Color)], d: usize, end: usize, px: (u32, u32)) -> Result<(), String> {
        let items = &scene.items[..end];
        let same = self.pages.get(d).is_some_and(|p| {
            p.items == items && p.parallax == scene.parallax && p.tilt == scene.tilt && p.px == px && p.size == scene.size && p.theme == *theme
        });
        // text that flows changes a page without changing its items; once more when it has arrived
        let flows = placed.iter().any(|p| p.depth <= d && self.lines.flows(p.text));
        let same = same && !flows && self.pages[d].finished;
        if same && self.pages[d].used + 1 >= self.frame {
            self.pages[d].used = self.frame;
            return Ok(());
        }
        let small = (px.0.div_ceil(PAGE_DIV), px.1.div_ceil(PAGE_DIV));
        let k = 1.0 / PAGE_DIV as f32;
        let mut later = vec![];
        let images: Vec<Option<Image>> = placed.iter().map(|p| if p.depth <= d { picture(p, &mut self.pictures, &mut self.gpu, self.frame, &mut later) } else { None }).collect();
        let (sh, lines, grids) = (&self.shaders, &self.lines, &self.grids);
        let steps: Vec<&Steps> = self.back.iter().map(|b| &b.2).chain(self.pages.iter().map(|p| &p.steps)).collect();
        let scale = px.0 as f32 / scene.size.x;
        let first = backdrops[..d].iter().rposition(|b| b.1 >= PAGE_GONE).map_or(0, |i| i + 1);
        let sharp = self.gpu.pass("page", (small.0 as i32, small.1 as i32), self.gpu.plain, |c| {
            c.scale((k, k));
            let all = skia_safe::Rect::from_wh(px.0 as f32, px.1 as f32);
            let look = Look { sh, theme, grids, scale, steps: &steps, parallax: scene.parallax * scale, tilt: scene.tilt, backdrops };
            for depth in first..=d {
                if depth == 0 {
                    look.sharp(c, 0, all, 1.0, Color::hex(0))?;
                } else {
                    look.blurred(c, depth, backdrops[depth - 1].1, backdrops[depth - 1].2, px)?;
                }
                for (p, image) in placed.iter().zip(&images).filter(|(p, _)| p.depth == depth) {
                    look.item(c, p, image.as_ref(), lines)?;
                }
            }
            Ok(())
        })?;
        let steps = Steps::blurred(&mut self.gpu, &self.shaders, sharp, px, TileMode::Clamp)?;
        self.pages.truncate(d);
        self.pages.push(Page {
            items: items.to_vec(),
            parallax: scene.parallax,
            tilt: scene.tilt,
            size: scene.size,
            px,
            theme: theme.clone(),
            steps,
            // the screen asks for the same pictures, so it is the one that asks for the next frame
            finished: !flows && later.is_empty(),
            used: self.frame,
        });
        Ok(())
    }

    /// The items that are seen, in pixels, with what their layers do to them.
    fn collect<'a>(&self, scene: &'a Scene, px: (u32, u32), scale: f32) -> Vec<Placed<'a>> {
        #[derive(Clone, Copy)]
        struct State {
            scale: f32,
            offset: Vec2,
            opacity: f32,
            clip: Rect,
            fade: [f32; 3],
        }
        let screen = rect(0.0, 0.0, px.0 as f32, px.1 as f32);
        let mut now = State { scale, offset: vec2(0.0, 0.0), opacity: 1.0, clip: screen, fade: [0.0; 3] };
        let (mut stack, mut depth, mut out) = (vec![], 0, Vec::<Placed>::new());
        for item in &scene.items {
            match item {
                Item::Push(l) => {
                    stack.push(now);
                    let outer = |r: Rect| rect(r.x * now.scale + now.offset.x, r.y * now.scale + now.offset.y, r.w * now.scale, r.h * now.scale);
                    let clip = l.clip.map(outer);
                    let center = clip.unwrap_or_else(|| outer(rect(0.0, 0.0, scene.size.x, scene.size.y))).center();
                    if let Some(c) = clip {
                        let feather = l.feather * now.scale;
                        now.fade = if feather > 0.0 { [c.y, c.bottom(), 1.0 / feather] } else { now.fade };
                        let (x, y) = (c.x.max(now.clip.x), c.y.max(now.clip.y));
                        now.clip = rect(x, y, (c.right().min(now.clip.right()) - x).max(0.0), (c.bottom().min(now.clip.bottom()) - y).max(0.0));
                    }
                    // around the centre, then moved
                    now.offset = center + (now.offset - center) * l.scale + l.offset * now.scale;
                    now.scale *= l.scale;
                    now.opacity *= l.opacity.clamp(0.0, 1.0);
                }
                Item::Pop => now = stack.pop().unwrap_or(now),
                Item::Backdrop { .. } => depth += 1,
                _ if now.opacity <= 0.002 || now.scale <= 0.0 || now.clip.w <= 0.0 || now.clip.h <= 0.0 => {}
                _ => {
                    let mut p = Placed { item, scale: now.scale, offset: now.offset, opacity: now.opacity, clip: now.clip, fade: now.fade, depth, under: Color::hex(0), frost: 0.0, text: 0 };
                    let Some(r) = bounds(&p).filter(|r| r.overlaps(now.clip)) else { continue };
                    if let Item::Glass(_) = item {
                        // glass on glass: what it sees is the one below
                        let c = r.center();
                        let on = out.iter().rev().filter(|o| o.depth == depth).find_map(|o| match o.item {
                            Item::Glass(g) => g.shapes.iter().find(|s| o.rect(s.rect).contains(c)).map(|s| (g, *s, o.under, o.frost, o.rect(g.shapes[0].rect))),
                            _ => None,
                        });
                        if let Some((g, s, under, frost, whole)) = on {
                            p.frost = frost.max(g.material.frost);
                            p.under = over(under, over(g.material.tint, s.tint));
                            if let Some(f) = g.fill.filter(|f| f.level > 0.0) {
                                // it stands in the other one's liquid as far as that has come
                                let wet = ((whole.x + f.level * whole.w - r.x) / r.w).clamp(0.0, 1.0);
                                let c = f.color;
                                p.under = over(p.under, Color { r: c.r * 0.45, g: c.g * 0.45, b: c.b * 0.45, a: c.a * 0.85 * wet });
                            }
                        }
                    }
                    out.push(p);
                }
            }
        }
        out
    }
}

/// `b` over `a`, alpha not multiplied in.
fn over(a: Color, b: Color) -> Color {
    let alpha = b.a + a.a * (1.0 - b.a);
    if alpha <= 0.0 {
        return Color::hex(0);
    }
    let m = |x: f32, y: f32| (y * b.a + x * a.a * (1.0 - b.a)) / alpha;
    Color { r: m(a.r, b.r), g: m(a.g, b.g), b: m(a.b, b.b), a: alpha }
}

fn picture(p: &Placed, pictures: &mut picture::Pictures, gpu: &mut Gpu, frame: u64, again: &mut Vec<Again>) -> Option<Image> {
    let Item::Picture(i) = p.item else { return None };
    let r = p.rect(i.rect);
    let most = 1024.0;
    let mut later = false;
    let image = pictures.get(gpu, &i.image, r.w.round().clamp(1.0, most) as u32, r.h.round().clamp(1.0, most) as u32, frame, &mut later);
    if later {
        again.push(Again::Scaled(i.image.key.clone()));
    }
    image
}

/// how far a glass's shadow and light reach (px)
fn around(m: &Material, scale: f32) -> (f32, f32) {
    (if m.shadow > 0.0 { (m.thickness * 1.6 + 6.0) * scale } else { 0.0 }, if m.glow.a > 0.0 { m.glow_size * 2.0 * scale } else { 0.0 })
}

/// Everything an item can touch, px. None: nothing.
fn bounds(p: &Placed) -> Option<Rect> {
    match p.item {
        Item::Glass(g) => {
            let r = g.shapes.iter().take(MAX_SHAPES).filter(|s| s.rect.w > 0.0 && s.rect.h > 0.0).map(|s| p.rect(s.rect)).reduce(union)?;
            let (shadow, glow) = around(&g.material, p.scale);
            // where two shapes meet the surface swells by a quarter of the melt
            let melt = if g.shapes.len() > 1 { g.melt.max(0.0) * p.scale * 0.5 } else { 0.0 };
            Some(r.grown(shadow.max(glow).max(1.5) + melt))
        }
        Item::Text(t) => {
            let size = font::measure(&t.text, t.face, t.dot, p.scale);
            (!t.text.is_empty()).then(|| p.rect(rect(t.pos.x, t.pos.y, size.x, size.y)).grown(t.dot * p.scale * 8.0))
        }
        Item::Picture(i) => (i.rect.w > 0.0 && i.rect.h > 0.0 && i.opacity > 0.0).then(|| p.rect(i.rect)),
        Item::Grid(g) => {
            let (w, h) = grid_cell(g, p.scale);
            (!g.cells.cells.is_empty()).then(|| p.rect(rect(g.pos.x, g.pos.y, g.cells.cols as f32 * w, g.cells.rows() as f32 * h)))
        }
        Item::Solid(s) => (s.rect.w > 0.0 && s.rect.h > 0.0 && s.color.a > 0.0).then(|| p.rect(s.rect)),
        _ => None,
    }
}

/// A cell's size in dp at `scale` px a dp.
fn grid_cell(g: &Grid, scale: f32) -> (f32, f32) {
    let (w, h) = font::cell(g.face);
    let d = font::dot_px(g.dot, scale) / scale;
    (w as f32 * d, h as f32 * d)
}

fn union(a: Rect, b: Rect) -> Rect {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    rect(x, y, a.right().max(b.right()) - x, a.bottom().max(b.bottom()) - y)
}

/// Everything that is the same for all items of a frame.
struct Look<'a> {
    sh: &'a Shaders,
    theme: &'a Theme,
    grids: &'a grid::Grids,
    scale: f32,
    /// the background's, then the pages'
    steps: &'a [&'a Steps],
    parallax: f32,
    tilt: Vec2,
    backdrops: &'a [(usize, f32, Color)],
}

impl Look<'_> {
    fn behind(&self, depth: usize) -> Result<[ChildPtr; 4], String> {
        let s = self.steps.get(depth).ok_or("a page is missing")?;
        s.shaders(if depth == 0 { self.parallax.round() } else { 0.0 })
    }

    /// One of the pictures that fill the screen, as it is.
    fn sharp(&self, c: &Canvas, depth: usize, all: skia_safe::Rect, opacity: f32, dim: Color) -> Result<(), String> {
        let [ChildPtr::Shader(s), ..] = self.behind(depth)? else { return Err("no background".into()) };
        let mut p = if opacity < 1.0 { Paint::default() } else { copy(s.clone()) };
        p.set_shader(s).set_alpha_f(opacity).set_anti_alias(false);
        c.draw_rect(all, &p);
        if dim.a > 0.0 {
            let mut p = Paint::default();
            p.set_color4f(Color4f::new(dim.r, dim.g, dim.b, dim.a), None).set_anti_alias(false);
            c.draw_rect(all, &p);
        }
        Ok(())
    }

    /// A page, blurred and darkened, over the sharp one.
    fn blurred(&self, c: &Canvas, depth: usize, blur: f32, dim: Color, px: (u32, u32)) -> Result<(), String> {
        let all = rect(0.0, 0.0, px.0 as f32, px.1 as f32);
        let t = (blur / PAGE_GONE).clamp(0.0, 1.0);
        let opacity = t * t * (3.0 - 2.0 * t);
        if opacity > 0.0 {
            // the glass's shader, as a pane without thickness
            let flat = Material {
                tint: Color::hex(0),
                frost: blur,
                thickness: 0.0,
                bevel: 1.0,
                dispersion: 0.0,
                rim: 0.0,
                gloss: 0.0,
                saturation: 1.0,
                glow: Color::hex(0),
                glow_size: 0.0,
                shadow: 0.0,
            };
            let g = Glass { shapes: vec![crate::scene::Shape { rect: all.grown(64.0), radius: 0.0, tint: Color::hex(0) }], melt: 0.0, material: flat, press: None, fill: None };
            let p = Placed { item: &Item::Pop, scale: 1.0, offset: vec2(0.0, 0.0), opacity, clip: all, fade: [0.0; 3], depth, under: Color::hex(0), frost: 0.0, text: 0 };
            self.glass(c, &p, &g, all, dim)?;
        }
        if opacity < 1.0 && dim.a > 0.0 {
            let mut p = Paint::default();
            p.set_color4f(Color4f::new(dim.r, dim.g, dim.b, dim.a * (1.0 - opacity)), None).set_anti_alias(false);
            c.draw_rect(sk(all), &p);
        }
        Ok(())
    }

    fn item(&self, c: &Canvas, p: &Placed, image: Option<&Image>, lines: &text::Lines) -> Result<(), String> {
        let Some(all) = bounds(p) else { return Ok(()) };
        match p.item {
            Item::Glass(g) => {
                let dim = if p.depth > 0 { self.backdrops[p.depth - 1].2 } else { Color::hex(0) };
                self.glass(c, p, g, all, dim)
            }
            Item::Solid(s) => {
                let r = p.rect(s.rect);
                let mut u = Uniforms::default();
                u.put(&[r.center().x, r.center().y, r.w / 2.0, r.h / 2.0, (s.radius * p.scale).min(r.w / 2.0).min(r.h / 2.0)]);
                u.premul(s.color.alpha(p.opacity)).put(&p.fade);
                fill(c, r.grown(1.0), p.clip, self.sh.solid.shader(&u, &[])?);
                Ok(())
            }
            Item::Picture(i) => {
                let (Some(image), r) = (image, p.rect(i.rect)) else { return Ok(()) };
                let mut u = Uniforms::default();
                // on whole pixels while it isn't scaled, or it would be softer than it is
                let (x, y) = if (p.scale - self.scale).abs() < 1e-3 { (r.x.round(), r.y.round()) } else { (r.x, r.y) };
                u.put(&[x, y, image.width() as f32 / r.w, p.opacity * i.opacity.clamp(0.0, 1.0), i.saturation]);
                u.premul(i.tint.unwrap_or(Color::hex(0))).put(&[i.tint.is_some() as u8 as f32]).put(&p.fade);
                let tex = image.to_shader((TileMode::Decal, TileMode::Decal), linear(), None).ok_or("picture: no shader")?;
                fill(c, r.grown(1.0), p.clip, self.sh.picture.shader(&u, &[tex.into()])?);
                Ok(())
            }
            Item::Grid(g) => {
                let k = p.scale / self.scale;
                let at = p.point(g.pos);
                let at = if (k - 1.0).abs() < 1e-3 { vec2(at.x.round(), at.y.round()) } else { at };
                let dot = font::dot_px(g.dot, self.scale);
                let (w, h) = font::cell(g.face);
                let r = rect(at.x, at.y, g.cells.cols as f32 * w as f32 * dot * k, g.cells.rows() as f32 * h as f32 * dot * k);
                if let Some(s) = self.grids.shader(&self.sh.grid, g, at, k, dot, p.opacity, &p.fade)? {
                    fill(c, r, p.clip, s);
                }
                Ok(())
            }
            Item::Text(t) => {
                let Some(d) = lines.get(p.text) else { return Ok(()) };
                // px of its texture to px here: 1 unless a layer scales it
                let k = p.scale / self.scale;
                let plain = (k - 1.0).abs() < 1e-3;
                let at = p.point(t.pos);
                let at = if plain { vec2(at.x.round(), at.y.round()) } else { at };
                let m = d.margin as f32 * k;
                let r = rect(at.x - m, at.y - m, d.size.0 as f32 * k + 2.0 * m, d.size.1 as f32 * k + 2.0 * m);
                let l = self.light();
                let (liquid, ink) = (&self.theme.liquid, &t.ink);
                let mut u = Uniforms::default();
                u.put(&[r.x - d.at.0 as f32 * k, r.y - d.at.1 as f32 * k, 1.0 / k]).rgb(ink.color);
                // in small letters highlights are specks that make them hard to read
                let large = ((font::dot_px(t.dot, self.scale) - 2.0) / 5.0).clamp(0.0, 1.0);
                u.put(&[p.opacity * ink.color.a, ink.glow, ink.wet, liquid.highlight * (0.2 + 0.8 * large), liquid.depth * (0.3 + 0.7 * large)]).put(&l).rgb(self.light_color()).put(&p.fade);
                let tex = d.image.to_shader(None, linear(), None).ok_or("text: no shader")?;
                fill(c, r, p.clip, self.sh.ink.shader(&u, &[tex.into()])?);
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn light(&self) -> [f32; 3] {
        let l = &self.theme.light;
        let (x, y, z) = (l.x + self.tilt.x, l.y + self.tilt.y, l.height.max(0.05));
        let n = (x * x + y * y + z * z).sqrt();
        [x / n, y / n, z / n]
    }

    fn light_color(&self) -> Color {
        let (c, s) = (self.theme.light.color, self.theme.light.strength);
        Color { r: c.r * s, g: c.g * s, b: c.b * s, a: 1.0 }
    }

    fn glass(&self, c: &Canvas, p: &Placed, g: &Glass, all: Rect, dim: Color) -> Result<(), String> {
        let m = &g.material;
        let s = p.scale;
        let shapes = || g.shapes.iter().take(MAX_SHAPES).filter(|s| s.rect.w > 0.0 && s.rect.h > 0.0);
        let n = shapes().count();
        let kind = SHAPES.iter().position(|&k| k >= n).unwrap_or(SHAPES.len() - 1);
        let spare = SHAPES[kind] - n;
        let mut u = Uniforms::default();
        let mut thin = f32::MAX;
        for sh in shapes() {
            let r = p.rect(sh.rect);
            thin = thin.min(r.w.min(r.h) / 2.0);
            u.put(&[r.center().x, r.center().y, r.w / 2.0, r.h / 2.0]);
        }
        (0..spare).for_each(|_| _ = u.put(&[1e5, 1e5, 1.0, 1.0]));
        shapes().for_each(|sh| _ = u.premul(sh.tint));
        (0..spare).for_each(|_| _ = u.put(&[0.0; 4]));
        for sh in shapes() {
            let r = p.rect(sh.rect);
            u.put(&[(sh.radius * s).clamp(0.0, r.w.min(r.h) / 2.0)]);
        }
        (0..spare).for_each(|_| _ = u.put(&[0.0]));
        let bevel = (m.bevel * s).min(thin).max(1.0);
        let (shadow, glow) = around(m, s);
        // over a page: never sharper than that page is
        let page = if p.depth > 0 { self.backdrops[p.depth - 1].1 } else { 0.0 };
        u.put(&[(g.melt * 2.0 * s).max(0.01)]).rgba(m.tint).rgba(p.under);
        u.put(&[m.thickness * s, bevel, (bevel * 3.5).min(thin).max(1.0), 0.08 + 0.5 * (bevel / thin).powi(2), (m.frost.max(p.frost).max(page) * 3.0).clamp(0.0, 3.0), m.dispersion, m.rim, m.gloss, m.saturation]);
        u.rgba(m.glow).put(&[glow, m.shadow, shadow.max(1.0)]).put(&self.light()).rgb(self.light_color()).rgba(dim).put(&[p.opacity]).put(&p.fade);
        match g.press {
            Some((at, k)) => u.put(&[p.point(at).x, p.point(at).y, k, 30.0 * s]),
            None => u.put(&[0.0, 0.0, 0.0, 1.0]),
        };
        match (g.fill, shapes().next()) {
            (Some(f), Some(sh)) if f.color.a > 0.0 => {
                let r = p.rect(sh.rect);
                // the waves reach past both ends, so that empty is empty and full is full
                let over = f.wave * s * 2.0 + 4.0 * s;
                u.put(&[r.x - over + f.level.clamp(0.0, 1.0) * (r.w + 2.0 * over), f.wave * s, f.phase, 1.0]).rgba(f.color)
            }
            _ => u.put(&[0.0; 8]),
        };
        u.put(&[s]);
        fill(c, all, p.clip, self.sh.glass[kind].shader(&u, &self.behind(p.depth)?)?);
        Ok(())
    }
}

fn sk(r: Rect) -> skia_safe::Rect {
    skia_safe::Rect::from_xywh(r.x, r.y, r.w, r.h)
}

/// `r`, as far as the clip lets it, on whole pixels: shaders do the edges.
fn fill(c: &Canvas, r: Rect, clip: Rect, shader: skia_safe::Shader) {
    let (x, y) = (r.x.max(clip.x).floor(), r.y.max(clip.y).floor());
    let (right, bottom) = (r.right().min(clip.right()).ceil(), r.bottom().min(clip.bottom()).ceil());
    if right <= x || bottom <= y {
        return;
    }
    let mut p = Paint::default();
    p.set_shader(shader).set_blend_mode(BlendMode::SrcOver).set_anti_alias(false);
    c.draw_rect(skia_safe::Rect::new(x, y, right, bottom), &p);
}
