//! The renderer: Skia (Ganesh) on the GPU, its GL context the backend's.
//!
//! A frame: what the scene asks for is placed in pixels (`collect`), what has to be made first is made in small
//! passes (text that changed, a page below a sheet), then everything is drawn in one pass over the screen. Nothing ever reads the
//! screen back: glass knows what lies behind it (`steps`).

mod fx;
mod gl;
mod graph;
mod grid;
mod picture;
mod steps;
mod text;
mod top;

use std::ffi::c_void;
use std::time::Instant;

use skia_safe::gpu::gl::{FramebufferInfo, Interface};
use skia_safe::gpu::{self, Budgeted, DirectContext, SurfaceOrigin};
use skia_safe::mesh::Mode;
use skia_safe::runtime_effect::ChildPtr;
use skia_safe::{AlphaType, BlendMode, Canvas, Color4f, ColorType, FilterMode, Image, ImageInfo, Mesh, MipmapMode, Paint, SamplingOptions, Surface, TileMode};

use crate::font;
use crate::geom::{Color, Rect, Vec2, rect, vec2};
use crate::scene::{Glass, Grid, Item, MAX_SHAPES, Material, Scene, Text};
use crate::theme::Theme;
use fx::{INK_STRIDE, SHAPES, Shaders, Uniforms};
use gl::Gl;
use steps::{Steps, copy, linear};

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
    /// A graph moves on, or its scale does: until the last thing measured has left it.
    Glides,
    /// This picture is drawn from another size: the next frame has it in its own.
    Scaled(String),
    /// A page under a sheet that has only begun to come: the next frame has it blurred.
    Blurs,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Pass {
    pub name: &'static str,
    /// its target's pixels
    pub px: u64,
    /// its time on the GPU, when timing is on ([`Renderer::time_passes`])
    pub gpu_ms: Option<f32>,
}

/// So little of a page's blur can't be told from none.
const FAINT: f32 = 0.05;

/// What the pictures of about a second cost, for the log (`MSHIP_LOG=debug`). The GPU's part only with `MSHIP_GPU_TIME=1`.
#[derive(Default)]
struct Cost {
    /// of the first picture since the last line
    since: Option<Instant>,
    cpu: Vec<f32>,
    gpu: Vec<f32>,
    /// what the slowest one did
    worst: (f32, String),
}

impl Cost {
    fn add(&mut self, begun: Instant, gl: &mut Gl, did: impl Fn() -> String) {
        if let Some(since) = self.since.filter(|s| (begun - *s).as_secs_f32() >= 1.0) {
            let say = |v: &mut Vec<f32>| {
                v.sort_by(f32::total_cmp);
                if v.is_empty() { "-".into() } else { format!("{:.1} ms, worst {:.1}", v[v.len() / 2], v[v.len() - 1]) }
            };
            // the GPU's times come a few pictures later
            log::debug!("{} pictures in {:.1} s: CPU {}; GPU {}; slowest: {}", self.cpu.len(), (begun - since).as_secs_f32(), say(&mut self.cpu), say(&mut self.gpu), self.worst.1);
            *self = Cost::default();
        }
        self.since.get_or_insert(begun);
        let took = begun.elapsed().as_secs_f32() * 1e3;
        if took > self.worst.0 {
            self.worst = (took, did());
        }
        self.cpu.push(took);
        gl.frames(&mut self.gpu);
    }
}

/// Lines of text that are drawn together.
#[derive(Default)]
struct Inks {
    /// each picture with the corners of its lines, as ink_vs.sksl has them
    of: Vec<(Image, Vec<[f32; INK_STRIDE / 4]>)>,
    /// where they are
    boxes: Vec<Rect>,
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
    /// how many [`Split`]s lie before it
    depth: usize,
    /// the colour of the glass it lies on, alpha: how much of it
    under: Color,
    /// ... and how frosted that one is: nobody sees clearer through a second glass
    frost: f32,
    text: u64,
    graph: Option<graph::Drawn>,
}

impl Placed<'_> {
    fn rect(&self, r: Rect) -> Rect {
        rect(r.x * self.scale + self.offset.x, r.y * self.scale + self.offset.y, r.w * self.scale, r.h * self.scale)
    }
    fn point(&self, p: Vec2) -> Vec2 {
        p * self.scale + self.offset
    }
}

/// Where a page ends and what is over it begins: an [`Item::Backdrop`] or [`Item::Still`].
#[derive(Clone, Copy)]
struct Split {
    /// the item's number
    at: usize,
    blur: f32,
    dim: Color,
    /// glass over it sees it blurred, or it is blurred itself
    soft: bool,
}

/// A page under a sheet: a picture of it, made once and used as long as it stays the same. Nothing on it is drawn then.
struct Page {
    items: Vec<Item>,
    parallax: f32,
    tilt: Vec2,
    size: Vec2,
    px: (u32, u32),
    theme: Theme,
    /// the first as sharp as the screen
    steps: Steps,
    /// the others are blurred
    soft: bool,
    /// they will be, in the next frame
    later: bool,
    /// the keys of its texts
    texts: Vec<u64>,
    /// no text on it was on its way, and no picture drawn from another size
    finished: bool,
}

pub struct Renderer {
    // Skia's objects first, its context last
    shaders: Shaders,
    lines: text::Lines,
    grids: grid::Grids,
    graphs: graph::Graphs,
    pictures: picture::Pictures,
    back: Option<(Theme, (u32, u32), Steps)>,
    pages: Vec<Page>,
    top: top::Top,
    screen: Option<(u32, (u32, u32), Surface)>,
    frame: u64,
    stats: Stats,
    cost: Cost,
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
            graphs: Default::default(),
            pictures: Default::default(),
            back: None,
            pages: vec![],
            top: Default::default(),
            screen: None,
            frame: 0,
            stats: Stats::default(),
            cost: Cost::default(),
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
        // a page's pictures at their real size: their memory is there when the first sheet comes
        for _ in 0..2 {
            let sharp = self.gpu.pass("page", (px.0 as i32, px.1 as i32), self.gpu.plain, |_| Ok(()))?;
            Steps::blurred(&mut self.gpu, &self.shaders, sharp, px, TileMode::Clamp)?;
            self.gpu.skia.flush_and_submit().map_err(|e| format!("Skia: {e:?}"))?;
        }
        self.screen = None;
        self.back = None;
        self.pages.clear();
        self.top = Default::default();
        self.lines = Default::default();
        self.grids = Default::default();
        self.graphs = Default::default();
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
        let begun = Instant::now();
        self.gpu.gl.begin_frame(self.gpu.timing);
        let (programs, draws) = (gl::PROGRAMS.get(), gl::DRAWS.get());
        self.gpu.passes.clear();
        self.pictures.made_now = (0, 0.0);
        // the backend, or the last reader of pixels, may have used the same context
        self.gpu.skia.reset(None);
        let again = self.frame(scene, theme, fbo, px, now);
        let sent = self.gpu.skia.flush_and_submit().map(|_| ()).map_err(|e| format!("Skia: {e:?}"));
        self.gpu.gl.end_frame();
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
        if log::log_enabled!(log::Level::Debug) {
            self.cost.add(begun, &mut self.gpu.gl, || {
                let mut v: Vec<(&str, usize)> = vec![];
                for p in &passes {
                    match v.last_mut().filter(|l| l.0 == p.name) {
                        Some(l) => l.1 += 1,
                        None => v.push((p.name, 1)),
                    }
                }
                let passes: Vec<_> = v.iter().map(|(name, n)| if *n > 1 { format!("{n} x {name}") } else { name.to_string() }).collect();
                let (n, took) = self.pictures.made_now;
                format!("{}; {n} pictures made in {took:.1} ms", passes.join(", "))
            });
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
        // pages that lie under something, the lowest first; those that are kept needn't even be looked at
        let mut splits: Vec<Split> = vec![];
        for (at, x) in scene.items.iter().enumerate() {
            match x {
                Item::Backdrop { blur, dim } => splits.push(Split { at, blur: blur.clamp(0.0, 1.0), dim: *dim, soft: true }),
                Item::Still => splits.push(Split { at, blur: 0.0, dim: Color::hex(0), soft: false }),
                Item::Glass(_) => splits.iter_mut().last().into_iter().for_each(|s| s.soft = true),
                _ => {}
            }
        }
        let kept = splits.iter().enumerate().take_while(|(d, s)| self.keeps(scene, theme, *d, s, px)).count();
        let had = self.pages.len();
        self.pages.truncate(kept);
        // drawn in the last frame: one after the other, so that none takes long
        let mut blurs = false;
        for p in self.pages.iter_mut().filter(|p| p.later) {
            p.steps = Steps::blurred(&mut self.gpu, &self.shaders, p.steps.images[0].clone(), px, TileMode::Clamp)?;
            (p.later, blurs) = (false, true);
        }
        // what isn't looked at is still there, and seen again when the sheet goes
        self.pages.iter().for_each(|p| self.lines.keep(&p.texts, now, self.frame));
        let mut placed = self.collect(scene, px, scale, kept);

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

        for p in &mut placed {
            match p.item {
                Item::Grid(g) => self.grids.prepare(&mut self.gpu, g, self.frame)?,
                Item::Graph(g) => {
                    p.graph = self.graphs.prepare(&mut self.gpu, g, now, self.frame)?;
                    if p.depth == splits.len() && p.graph.as_ref().is_some_and(|g| g.glides) && !again.contains(&Again::Glides) {
                        again.push(Again::Glides);
                    }
                }
                _ => {}
            }
        }

        for d in kept..splits.len() {
            // nobody sees yet whether it is blurred. Only once: a page that changes in each frame would never be
            let later = d >= had && d + 1 == splits.len() && matches!(scene.items[splits[d].at], Item::Backdrop { .. }) && splits[d].blur < FAINT;
            self.page(scene, theme, &placed, &splits, (d, later), px, &mut again)?;
        }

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
        // pictures are uploaded before the pass begins
        let top = splits.len();
        let seen: Vec<&Placed> = placed.iter().filter(|p| p.depth == top).collect();
        let last = splits.last().copied().unwrap_or(Split { at: 0, blur: 0.0, dim: Color::hex(0), soft: false });
        let around = top::Around { theme: theme.clone(), px, size: scene.size, parallax: scene.parallax, tilt: scene.tilt, below: top, blur: last.blur, dim: last.dim };
        let plan = self.top.plan(around, kept == top && !blurs, &seen, |p| lines.flows(p.text) || p.graph.as_ref().is_some_and(|g| g.glides));
        let mut images: Vec<Option<Image>> = Vec::with_capacity(seen.len());
        for (i, p) in seen.iter().enumerate() {
            let n = again.len();
            images.push(picture(p, pictures, &mut self.gpu, frame, &mut again));
            self.top.unsettled(i, again.len() > n);
        }
        let look = Look { sh, theme, grids, scale, steps: &steps, parallax: scene.parallax * scale, tilt: scene.tilt, splits: &splits };
        let draw = |c: &Canvas, which: &dyn Fn(usize) -> bool| -> Result<(), String> {
            look.items(c, seen.iter().zip(&images).enumerate().filter(|(i, _)| which(*i)).map(|(_, (p, image))| (*p, image.as_ref())), lines)
        };
        let live = &self.top.live;
        if plan == top::Plan::Make {
            self.top.picture = Some(self.gpu.pass("rest", (px.0 as i32, px.1 as i32), self.gpu.plain, |c| {
                look.behind(c, top, px)?;
                draw(c, &|i| !live[i])
            })?);
        }
        let rests = self.top.picture.as_ref().filter(|_| plan != top::Plan::All);
        let done = self.gpu.timed("screen", &mut surface, |c| -> Result<(), String> {
            let Some(rests) = rests else {
                look.behind(c, top, px)?;
                return draw(c, &|_| true);
            };
            let shader = rests.to_shader(None, SamplingOptions::new(FilterMode::Nearest, MipmapMode::None), None).ok_or("no picture of what rests")?;
            c.draw_rect(skia_safe::Rect::from_wh(px.0 as f32, px.1 as f32), &copy(shader));
            draw(c, &|i| live[i])
        });
        self.screen = Some((fbo, px, surface));
        done?;
        Ok(again)
    }

    /// Whether the page before the split `d` is still the one that was made.
    fn keeps(&self, scene: &Scene, theme: &Theme, d: usize, split: &Split, px: (u32, u32)) -> bool {
        self.pages.get(d).is_some_and(|p| {
            // text that flows changes a page without changing its items
            p.finished && (p.soft || !split.soft) && p.items == scene.items[..split.at] && p.parallax == scene.parallax && p.tilt == scene.tilt && p.px == px && p.size == scene.size && p.theme == *theme
        })
    }

    /// Make the page before the split `d`.
    #[allow(clippy::too_many_arguments)]
    fn page(&mut self, scene: &Scene, theme: &Theme, placed: &[Placed], splits: &[Split], (d, blurs): (usize, bool), px: (u32, u32), again: &mut Vec<Again>) -> Result<(), String> {
        let flows = placed.iter().any(|p| p.depth == d && self.lines.flows(p.text));
        let mut later = vec![];
        let images: Vec<Option<Image>> = placed.iter().map(|p| if p.depth == d { picture(p, &mut self.pictures, &mut self.gpu, self.frame, &mut later) } else { None }).collect();
        let (sh, lines, grids) = (&self.shaders, &self.lines, &self.grids);
        let steps: Vec<&Steps> = self.back.iter().map(|b| &b.2).chain(self.pages.iter().map(|p| &p.steps)).collect();
        let scale = px.0 as f32 / scene.size.x;
        let sharp = self.gpu.pass("page", (px.0 as i32, px.1 as i32), self.gpu.plain, |c| {
            let look = Look { sh, theme, grids, scale, steps: &steps, parallax: scene.parallax * scale, tilt: scene.tilt, splits };
            look.behind(c, d, px)?;
            look.items(c, placed.iter().zip(&images).filter(|(p, _)| p.depth == d).map(|(p, image)| (p, image.as_ref())), lines)
        })?;
        let soft = splits[d].soft;
        let steps = if soft && !blurs { Steps::blurred(&mut self.gpu, &self.shaders, sharp, px, TileMode::Clamp)? } else { Steps::sharp(sharp, px) };
        self.pages.push(Page {
            items: scene.items[..splits[d].at].to_vec(),
            parallax: scene.parallax,
            tilt: scene.tilt,
            size: scene.size,
            px,
            theme: theme.clone(),
            steps,
            soft,
            later: soft && blurs,
            texts: placed.iter().filter(|p| p.depth == d && matches!(p.item, Item::Text(_))).map(|p| p.text).collect(),
            finished: !flows && later.is_empty(),
        });
        again.append(&mut later);
        again.extend((soft && blurs).then_some(Again::Blurs));
        Ok(())
    }

    /// The items that are seen, in pixels, with what their layers do to them; without those before the `known`th split.
    fn collect<'a>(&self, scene: &'a Scene, px: (u32, u32), scale: f32, known: usize) -> Vec<Placed<'a>> {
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
                Item::Backdrop { .. } | Item::Still => depth += 1,
                _ if depth < known || now.opacity <= 0.002 || now.scale <= 0.0 || now.clip.w <= 0.0 || now.clip.h <= 0.0 => {}
                _ => {
                    let mut p = Placed { item, scale: now.scale, offset: now.offset, opacity: now.opacity, clip: now.clip, fade: now.fade, depth, under: Color::hex(0), frost: 0.0, text: 0, graph: None };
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
        Item::Graph(g) => (g.rect.w > 0.0 && g.rect.h > 0.0).then(|| graph::bounds(g, p.rect(g.rect), p.scale)),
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
    splits: &'a [Split],
}

impl Look<'_> {
    /// What glass over this page sees.
    fn through(&self, depth: usize) -> Result<[ChildPtr; 4], String> {
        let s = self.steps.get(depth).ok_or("a page is missing")?;
        s.shaders(if depth == 0 { self.parallax.round() } else { 0.0 })
    }

    /// What lies behind the page `depth`, all over the screen: the background, or the page before, blurred and darkened.
    fn behind(&self, c: &Canvas, depth: usize, px: (u32, u32)) -> Result<(), String> {
        let [sharp, .., soft] = self.through(depth)?;
        let split = depth.checked_sub(1).map(|d| self.splits[d]).filter(|s| s.blur > 0.0 || s.dim.a > 0.0);
        let shader = if let Some(Split { blur, dim, .. }) = split {
            let mut u = Uniforms::default();
            u.put(&[blur]).rgba(dim);
            self.sh.veil.shader(&u, &[sharp, soft])?
        } else {
            let ChildPtr::Shader(s) = sharp else { return Err("no background".into()) };
            s
        };
        c.draw_rect(skia_safe::Rect::from_wh(px.0 as f32, px.1 as f32), &copy(shader));
        Ok(())
    }

    /// All of `items`, one over the other. Lines of text wait for each other as long as nothing comes over them: one draw for many.
    fn items<'a>(&self, c: &Canvas, items: impl Iterator<Item = (&'a Placed<'a>, Option<&'a Image>)>, lines: &text::Lines) -> Result<(), String> {
        let mut inks = Inks::default();
        for (p, image) in items {
            if let Item::Text(t) = p.item {
                self.text(p, t, lines, &mut inks);
            } else {
                if bounds(p).is_some_and(|b| inks.boxes.iter().any(|i| i.overlaps(b))) {
                    self.write(c, std::mem::take(&mut inks))?;
                }
                self.item(c, p, image)?;
            }
        }
        self.write(c, inks)
    }

    fn text(&self, p: &Placed, t: &Text, lines: &text::Lines, inks: &mut Inks) {
        let Some(d) = lines.get(p.text) else { return };
        // px of its texture to px here: 1 unless a layer scales it
        let k = p.scale / self.scale;
        let at = p.point(t.pos);
        let at = if (k - 1.0).abs() < 1e-3 { vec2(at.x.round(), at.y.round()) } else { at };
        let m = d.margin as f32 * k;
        let r = rect(at.x - m, at.y - m, d.size.0 as f32 * k + 2.0 * m, d.size.1 as f32 * k + 2.0 * m);
        let Some(on) = pixels(r, p.clip) else { return };
        let (liquid, ink) = (&self.theme.liquid, &t.ink);
        // in small letters highlights are specks that make them hard to read
        let large = ((font::dot_px(t.dot, self.scale) - 2.0) / 5.0).clamp(0.0, 1.0);
        let (c, l, f) = (ink.color, [ink.glow, ink.wet, liquid.highlight * (0.2 + 0.8 * large), liquid.depth * (0.3 + 0.7 * large)], p.fade);
        let corner = |x: f32, y: f32| {
            let (u, v) = ((x - r.x) / k + d.at.0 as f32, (y - r.y) / k + d.at.1 as f32);
            [x, y, u, v, c.r, c.g, c.b, c.a * p.opacity, l[0], l[1], l[2], l[3], f[0], f[1], f[2]]
        };
        let (a, b, e, g) = (corner(on.x, on.y), corner(on.right(), on.y), corner(on.x, on.bottom()), corner(on.right(), on.bottom()));
        let i = inks.of.iter().position(|(i, _)| i.unique_id() == d.image.unique_id()).unwrap_or(inks.of.len());
        if i == inks.of.len() {
            inks.of.push((d.image, vec![]));
        }
        inks.of[i].1.extend([a, b, e, e, b, g]);
        inks.boxes.push(on);
    }

    fn write(&self, c: &Canvas, inks: Inks) -> Result<(), String> {
        let Some(all) = inks.boxes.into_iter().reduce(union) else { return Ok(()) };
        let mut u = Uniforms::default();
        u.put(&self.light()).rgb(self.light_color());
        for (image, v) in inks.of {
            let tex = image.to_shader(None, linear(), None).ok_or("text: no shader")?;
            // floats as bytes. Skia puts them into a buffer it has for what changes in each frame
            let bytes = unsafe { std::slice::from_raw_parts(v.as_ptr().cast::<u8>(), std::mem::size_of_val(v.as_slice())) };
            let buffer = skia_safe::meshes::make_vertex_buffer(bytes).ok_or("text: no vertices")?;
            let around = skia_safe::Rect::new(all.x, all.y, all.right(), all.bottom());
            let mesh = Mesh::make(&self.sh.ink, Mode::Triangles, buffer, v.len(), 0, u.data(), &[tex.into()], around).map_err(|e| format!("text: {e}"))?;
            let mut p = Paint::default();
            p.set_blend_mode(BlendMode::SrcOver).set_anti_alias(false);
            text::draw(c, &mesh, &p);
        }
        Ok(())
    }

    fn item(&self, c: &Canvas, p: &Placed, image: Option<&Image>) -> Result<(), String> {
        let Some(all) = bounds(p) else { return Ok(()) };
        match p.item {
            Item::Glass(g) => {
                let dim = if p.depth > 0 { self.splits[p.depth - 1].dim } else { Color::hex(0) };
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
            Item::Graph(g) => {
                let r = p.rect(g.rect);
                if let Some(d) = &p.graph {
                    fill(c, all, p.clip, graph::shader(&self.sh.graph, g, d, r, p.scale, p.opacity, &p.fade)?);
                }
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
        let page = if p.depth > 0 { self.splits[p.depth - 1].blur } else { 0.0 };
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
        fill(c, all, p.clip, self.sh.glass[kind].shader(&u, &self.through(p.depth)?)?);
        Ok(())
    }
}

/// `r`, as far as the clip lets it, on whole pixels: shaders do the edges.
fn pixels(r: Rect, clip: Rect) -> Option<Rect> {
    let (x, y) = (r.x.max(clip.x).floor(), r.y.max(clip.y).floor());
    let (right, bottom) = (r.right().min(clip.right()).ceil(), r.bottom().min(clip.bottom()).ceil());
    (right > x && bottom > y).then(|| rect(x, y, right - x, bottom - y))
}

fn fill(c: &Canvas, r: Rect, clip: Rect, shader: skia_safe::Shader) {
    let Some(r) = pixels(r, clip) else { return };
    let mut p = Paint::default();
    p.set_shader(shader).set_blend_mode(BlendMode::SrcOver).set_anti_alias(false);
    c.draw_rect(skia_safe::Rect::new(r.x, r.y, r.right(), r.bottom()), &p);
}
